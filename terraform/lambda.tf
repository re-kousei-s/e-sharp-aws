# zip は lambda/build.sh で作る（task build:lambda）。

resource "random_password" "token" {
  for_each = toset(["admin", "device"])
  length   = 32
  special  = false
}

locals {
  functions = {
    scaler = {
      memory  = 256
      timeout = 60
      env = {
        TABLE             = aws_dynamodb_table.main.name
        FRAMES_BUCKET     = aws_s3_bucket.this["frames"].bucket
        API_ID            = aws_api_gateway_rest_api.main.id
        STAGE             = local.stage
        ASG_SPOT          = local.asg.spot
        ASG_ONDEMAND      = local.asg.ondemand
        MAX_WORKERS       = tostring(var.max_workers)
        PHONES_PER_WORKER = tostring(var.phones_per_worker)
        SHRINK_SEC        = tostring(var.shrink_seconds)
        GRACE_SEC         = tostring(var.grace_seconds)
        STOP_COUNT        = tostring(var.stop_count)
        STOP_MB           = tostring(var.stop_mb)
        DOWN_SEC          = tostring(var.down_seconds)
        SUBNETS           = join(",", [for s in aws_subnet.private : "${s.availability_zone}=${s.id}"])
      }
    }
    admin = {
      memory  = 512
      timeout = 20
      env = {
        TABLE        = aws_dynamodb_table.main.name
        ADMIN_TOKEN  = random_password.token["admin"].result
        DEVICE_TOKEN = random_password.token["device"].result
      }
    }
    auth = {
      memory  = 256
      timeout = 5
      env     = { DEVICE_TOKEN = random_password.token["device"].result }
    }
  }
  zips = { scaler = "scaler", admin = "admin", auth = "authorize" }

  policies = {
    scaler = [
      { Effect = "Allow", Action = "s3:ListBucket", Resource = aws_s3_bucket.this["frames"].arn },
      { Effect = "Allow", Action = "apigateway:PATCH", Resource = "arn:aws:apigateway:${var.region}::/restapis/${aws_api_gateway_rest_api.main.id}/stages/${local.stage}" },
      { Effect = "Allow", Action = ["autoscaling:SetDesiredCapacity", "autoscaling:SetInstanceHealth", "autoscaling:UpdateAutoScalingGroup"], Resource = "arn:aws:autoscaling:${var.region}:${local.account}:autoScalingGroup:*:autoScalingGroupName/${var.name}-worker-*" },
      { Effect = "Allow", Action = "autoscaling:DescribeAutoScalingGroups", Resource = "*" },
      { Effect = "Allow", Action = ["dynamodb:GetItem", "dynamodb:PutItem", "dynamodb:Query"], Resource = aws_dynamodb_table.main.arn },
      { Effect = "Allow", Action = "dynamodb:DeleteItem", Resource = aws_dynamodb_table.main.arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["_workers", "_scaler"] } } },
      { Effect = "Allow", Action = ["dynamodb:GetRecords", "dynamodb:GetShardIterator", "dynamodb:DescribeStream"], Resource = "${aws_dynamodb_table.main.arn}/stream/*" },
      { Effect = "Allow", Action = "dynamodb:ListStreams", Resource = "*" },
    ]
    admin = [
      { Effect = "Allow", Action = ["dynamodb:GetItem", "dynamodb:PutItem", "dynamodb:UpdateItem", "dynamodb:DeleteItem", "dynamodb:Query"], Resource = aws_dynamodb_table.main.arn },
    ]
    auth = []
  }
}

resource "aws_cloudwatch_log_group" "lambda" {
  for_each          = local.zips
  name              = "/aws/lambda/${var.name}-${each.key}"
  retention_in_days = 14
}

resource "aws_iam_role" "lambda" {
  for_each = local.zips
  name     = "${var.name}-${each.key}"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "lambda.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_iam_role_policy" "lambda" {
  for_each = local.zips
  name     = "app"
  role     = aws_iam_role.lambda[each.key].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat(
      [{ Effect = "Allow", Action = ["logs:CreateLogStream", "logs:PutLogEvents"], Resource = "${aws_cloudwatch_log_group.lambda[each.key].arn}:*" }],
      local.policies[each.key],
    )
  })
}

resource "aws_lambda_function" "this" {
  for_each         = local.zips
  function_name    = "${var.name}-${each.key}"
  role             = aws_iam_role.lambda[each.key].arn
  runtime          = "provided.al2023"
  handler          = "bootstrap"
  architectures    = ["x86_64"]
  filename         = "${local.build}/lambda/${each.value}.zip"
  source_code_hash = filebase64sha256("${local.build}/lambda/${each.value}.zip")
  memory_size      = local.functions[each.key].memory
  timeout          = local.functions[each.key].timeout
  environment {
    variables = local.functions[each.key].env
  }
  depends_on = [aws_iam_role_policy.lambda, aws_cloudwatch_log_group.lambda]
}

# 管理画面と、その API。
resource "aws_lambda_function_url" "admin" {
  function_name      = aws_lambda_function.this["admin"].function_name
  authorization_type = "NONE"
  cors {
    allow_origins = [local.web_origin]
    allow_headers = ["x-device-token", "content-type"]
    allow_methods = ["GET", "POST"]
    max_age       = 600
  }
}

resource "aws_lambda_permission" "admin_url" {
  statement_id           = "url"
  action                 = "lambda:InvokeFunctionUrl"
  function_name          = aws_lambda_function.this["admin"].function_name
  principal              = "*"
  function_url_auth_type = "NONE"
}

resource "aws_lambda_permission" "admin_url_invoke" {
  statement_id             = "url-invoke"
  action                   = "lambda:InvokeFunction"
  function_name            = aws_lambda_function.this["admin"].function_name
  principal                = "*"
  invoked_via_function_url = true
}

# 台数の Lambda を呼ぶもの：端末の設定の変化、1 分ごと、EC2 の停止と中断の知らせ。
resource "aws_lambda_event_source_mapping" "scaler" {
  event_source_arn                   = aws_dynamodb_table.main.stream_arn
  function_name                      = aws_lambda_function.this["scaler"].arn
  starting_position                  = "LATEST"
  batch_size                         = 100
  maximum_batching_window_in_seconds = 5
  filter_criteria {
    filter {
      pattern = jsonencode({ dynamodb = { Keys = { sk = { S = ["config"] } } } })
    }
    filter {
      pattern = jsonencode({ dynamodb = { Keys = { pk = { S = ["_devices"] } } } })
    }
  }
  depends_on = [aws_iam_role_policy.lambda]
}

locals {
  rules = {
    scaler = { schedule = "rate(1 minute)", pattern = null }
    ec2-gone = { schedule = null, pattern = jsonencode({
      source = ["aws.ec2"], "detail-type" = ["EC2 Instance State-change Notification"],
    detail = { state = ["shutting-down", "stopping", "stopped", "terminated"] } }) }
    spot-notice = { schedule = null, pattern = jsonencode({ source = ["aws.ec2"], "detail-type" = ["EC2 Spot Instance Interruption Warning"] }) }
  }
}

resource "aws_cloudwatch_event_rule" "scaler" {
  for_each            = local.rules
  name                = "${var.name}-${each.key}"
  schedule_expression = each.value.schedule
  event_pattern       = each.value.pattern
}

resource "aws_cloudwatch_event_target" "scaler" {
  for_each = local.rules
  rule     = aws_cloudwatch_event_rule.scaler[each.key].name
  arn      = aws_lambda_function.this["scaler"].arn
}

resource "aws_lambda_permission" "events" {
  for_each      = local.rules
  statement_id  = each.key
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.this["scaler"].function_name
  principal     = "events.amazonaws.com"
  source_arn    = aws_cloudwatch_event_rule.scaler[each.key].arn
}
