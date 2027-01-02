# 端末が使う API。POST /frames は API Gateway が直接 S3 に置き、GET /cameras は直接 DynamoDB を読む（Lambda を通さない）。

locals {
  stage  = "v1"
  origin = "'${local.web_origin}'"

  paths = {
    frames  = { method = "POST", allow_headers = "content-type,x-device-token,x-camera-id,x-batch-id" }
    cameras = { method = "GET", allow_headers = "x-device-token" }
  }
  # POST /frames の応答。selection が null のものが既定。
  frame_responses = {
    "200" = { selection = null, body = "{\"ok\": true}" }
    "400" = { selection = "4\\d{2}", body = "{\"ok\": false}" }
    "500" = { selection = "5\\d{2}", body = "{\"ok\": false}" }
  }
  cameras_response = <<-VTL
    #set($items = $input.path('$.Items'))
    {"cameras":[#foreach($i in $items){"id":"$util.escapeJavaScript($i.sk.S).replaceAll("\\'","'")","name":"$util.escapeJavaScript($i.name.S).replaceAll("\\'","'")","floor":$i.floor.N}#if($foreach.hasNext),#end#end]}
  VTL
}

resource "aws_api_gateway_rest_api" "main" {
  name = "${var.name}-ingest-rest"
  endpoint_configuration {
    types = ["REGIONAL"]
  }
}

resource "aws_iam_role" "apigw" {
  name = "${var.name}-apigw"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "apigateway.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_iam_role_policy" "apigw" {
  name = "app"
  role = aws_iam_role.apigw.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      { Effect = "Allow", Action = "s3:PutObject", Resource = "${aws_s3_bucket.this["frames"].arn}/q/*" },
      { Effect = "Allow", Action = "dynamodb:Query", Resource = aws_dynamodb_table.main.arn },
    ]
  })
}

resource "aws_api_gateway_authorizer" "device" {
  name                             = "device-token"
  rest_api_id                      = aws_api_gateway_rest_api.main.id
  type                             = "TOKEN"
  identity_source                  = "method.request.header.x-device-token"
  authorizer_uri                   = aws_lambda_function.this["auth"].invoke_arn
  authorizer_result_ttl_in_seconds = 300
}

resource "aws_lambda_permission" "authorizer" {
  statement_id  = "rest"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.this["auth"].function_name
  principal     = "apigateway.amazonaws.com"
  source_arn    = "${aws_api_gateway_rest_api.main.execution_arn}/authorizers/${aws_api_gateway_authorizer.device.id}"
}

resource "aws_api_gateway_resource" "path" {
  for_each    = local.paths
  rest_api_id = aws_api_gateway_rest_api.main.id
  parent_id   = aws_api_gateway_rest_api.main.root_resource_id
  path_part   = each.key
}

resource "aws_api_gateway_method" "main" {
  for_each      = local.paths
  rest_api_id   = aws_api_gateway_rest_api.main.id
  resource_id   = aws_api_gateway_resource.path[each.key].id
  http_method   = each.value.method
  authorization = "CUSTOM"
  authorizer_id = aws_api_gateway_authorizer.device.id
  request_parameters = each.key == "frames" ? {
    "method.request.header.x-batch-id"  = true
    "method.request.header.x-camera-id" = true
  } : {}
}

resource "aws_api_gateway_integration" "frames" {
  rest_api_id             = aws_api_gateway_rest_api.main.id
  resource_id             = aws_api_gateway_resource.path["frames"].id
  http_method             = aws_api_gateway_method.main["frames"].http_method
  type                    = "AWS"
  integration_http_method = "PUT"
  uri                     = "arn:aws:apigateway:${var.region}:s3:path/${aws_s3_bucket.this["frames"].bucket}/q/{cam}/{batch}"
  credentials             = aws_iam_role.apigw.arn
  passthrough_behavior    = "WHEN_NO_MATCH"
  request_parameters = {
    "integration.request.path.batch" = "method.request.header.x-batch-id"
    "integration.request.path.cam"   = "method.request.header.x-camera-id"
  }
}

resource "aws_api_gateway_method_response" "frames" {
  for_each            = local.frame_responses
  rest_api_id         = aws_api_gateway_rest_api.main.id
  resource_id         = aws_api_gateway_resource.path["frames"].id
  http_method         = aws_api_gateway_method.main["frames"].http_method
  status_code         = each.key
  response_parameters = { "method.response.header.Access-Control-Allow-Origin" = true }
}

resource "aws_api_gateway_integration_response" "frames" {
  for_each            = local.frame_responses
  rest_api_id         = aws_api_gateway_rest_api.main.id
  resource_id         = aws_api_gateway_resource.path["frames"].id
  http_method         = aws_api_gateway_method.main["frames"].http_method
  status_code         = aws_api_gateway_method_response.frames[each.key].status_code
  selection_pattern   = each.value.selection
  response_parameters = { "method.response.header.Access-Control-Allow-Origin" = local.origin }
  response_templates  = { "application/json" = each.value.body }
  depends_on          = [aws_api_gateway_integration.frames]
}

resource "aws_api_gateway_integration" "cameras" {
  rest_api_id             = aws_api_gateway_rest_api.main.id
  resource_id             = aws_api_gateway_resource.path["cameras"].id
  http_method             = aws_api_gateway_method.main["cameras"].http_method
  type                    = "AWS"
  integration_http_method = "POST"
  uri                     = "arn:aws:apigateway:${var.region}:dynamodb:action/Query"
  credentials             = aws_iam_role.apigw.arn
  passthrough_behavior    = "WHEN_NO_TEMPLATES"
  request_templates = {
    "application/json" = jsonencode({
      TableName                 = aws_dynamodb_table.main.name
      KeyConditionExpression    = "pk = :p"
      ExpressionAttributeValues = { ":p" = { S = "_devices" } }
    })
  }
}

resource "aws_api_gateway_method_response" "cameras" {
  rest_api_id         = aws_api_gateway_rest_api.main.id
  resource_id         = aws_api_gateway_resource.path["cameras"].id
  http_method         = aws_api_gateway_method.main["cameras"].http_method
  status_code         = "200"
  response_parameters = { "method.response.header.Access-Control-Allow-Origin" = true }
}

resource "aws_api_gateway_integration_response" "cameras" {
  rest_api_id         = aws_api_gateway_rest_api.main.id
  resource_id         = aws_api_gateway_resource.path["cameras"].id
  http_method         = aws_api_gateway_method.main["cameras"].http_method
  status_code         = aws_api_gateway_method_response.cameras.status_code
  selection_pattern   = "200"
  response_parameters = { "method.response.header.Access-Control-Allow-Origin" = local.origin }
  response_templates  = { "application/json" = local.cameras_response }
  depends_on          = [aws_api_gateway_integration.cameras]
}

# CORS の事前確認（OPTIONS）。
resource "aws_api_gateway_method" "options" {
  for_each      = local.paths
  rest_api_id   = aws_api_gateway_rest_api.main.id
  resource_id   = aws_api_gateway_resource.path[each.key].id
  http_method   = "OPTIONS"
  authorization = "NONE"
}

resource "aws_api_gateway_integration" "options" {
  for_each          = local.paths
  rest_api_id       = aws_api_gateway_rest_api.main.id
  resource_id       = aws_api_gateway_resource.path[each.key].id
  http_method       = aws_api_gateway_method.options[each.key].http_method
  type              = "MOCK"
  request_templates = { "application/json" = "{\"statusCode\": 200}" }
}

resource "aws_api_gateway_method_response" "options" {
  for_each    = local.paths
  rest_api_id = aws_api_gateway_rest_api.main.id
  resource_id = aws_api_gateway_resource.path[each.key].id
  http_method = aws_api_gateway_method.options[each.key].http_method
  status_code = "200"
  response_parameters = {
    "method.response.header.Access-Control-Allow-Headers" = true
    "method.response.header.Access-Control-Allow-Methods" = true
    "method.response.header.Access-Control-Allow-Origin"  = true
    "method.response.header.Access-Control-Max-Age"       = true
  }
}

resource "aws_api_gateway_integration_response" "options" {
  for_each    = local.paths
  rest_api_id = aws_api_gateway_rest_api.main.id
  resource_id = aws_api_gateway_resource.path[each.key].id
  http_method = aws_api_gateway_method.options[each.key].http_method
  status_code = aws_api_gateway_method_response.options[each.key].status_code
  response_parameters = {
    "method.response.header.Access-Control-Allow-Headers" = "'${each.value.allow_headers}'"
    "method.response.header.Access-Control-Allow-Methods" = "'${each.value.method},OPTIONS'"
    "method.response.header.Access-Control-Allow-Origin"  = local.origin
    "method.response.header.Access-Control-Max-Age"       = "'7200'" # 送る前の確認（OPTIONS）の結果を 2 時間覚えさせる。ないと映像のたびに確認が来て、料金が 2 倍になる
  }
  depends_on = [aws_api_gateway_integration.options]
}

resource "aws_api_gateway_gateway_response" "cors" {
  for_each            = toset(["DEFAULT_4XX", "DEFAULT_5XX"])
  rest_api_id         = aws_api_gateway_rest_api.main.id
  response_type       = each.key
  response_parameters = { "gatewayresponse.header.Access-Control-Allow-Origin" = local.origin }
}

resource "aws_api_gateway_deployment" "main" {
  rest_api_id = aws_api_gateway_rest_api.main.id
  triggers    = { api = sha1(join("", [filesha1("${path.module}/api.tf"), local.web_origin, aws_lambda_function.this["auth"].invoke_arn])) }
  lifecycle {
    create_before_destroy = true
  }
  depends_on = [
    aws_api_gateway_integration_response.frames,
    aws_api_gateway_integration_response.cameras,
    aws_api_gateway_integration_response.options,
    aws_api_gateway_gateway_response.cors,
  ]
}

resource "aws_api_gateway_stage" "main" {
  rest_api_id   = aws_api_gateway_rest_api.main.id
  deployment_id = aws_api_gateway_deployment.main.id
  stage_name    = local.stage
}

# 受け付けの上限。POST /frames の値は、台数の Lambda が受け付けを止める・戻すときに書き換える。
resource "aws_api_gateway_method_settings" "throttle" {
  for_each    = toset(["*/*", "frames/POST"])
  rest_api_id = aws_api_gateway_rest_api.main.id
  stage_name  = aws_api_gateway_stage.main.stage_name
  method_path = each.key
  settings {
    throttling_rate_limit  = 100
    throttling_burst_limit = 50
  }
  lifecycle {
    ignore_changes = [settings]
  }
}
