# ワーカー一式（実行ファイル・OpenVINO・モデル・設定）は scripts/build-bundle.sh で作り、S3 に置く。
# EC2 は、標準の Amazon Linux 2023 から起動して、一式を S3 から取る（専用の AMI は作らない）。

locals {
  asg    = { spot = "${var.name}-worker-spot", ondemand = "${var.name}-worker-ondemand" }
  bundle = "${local.build}/worker.tgz"
}

resource "aws_s3_object" "bundle" {
  bucket      = aws_s3_bucket.this["artifacts"].id
  key         = "worker/${filesha256(local.bundle)}.tgz"
  source      = local.bundle
  source_hash = filemd5(local.bundle)
}

data "aws_ssm_parameter" "al2023" {
  name = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-x86_64"
}

resource "aws_iam_role" "worker" {
  name = "${var.name}-worker"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = "ec2.amazonaws.com" }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_iam_role_policy" "worker" {
  name = "app"
  role = aws_iam_role.worker.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      { Effect = "Allow", Action = "s3:GetObject", Resource = "${aws_s3_bucket.this["artifacts"].arn}/worker/*" },
      { Effect = "Allow", Action = "s3:ListBucket", Resource = aws_s3_bucket.this["frames"].arn },
      { Effect = "Allow", Action = ["s3:GetObject", "s3:DeleteObject"], Resource = "${aws_s3_bucket.this["frames"].arn}/q/*" },
      { Effect = "Allow", Action = ["dynamodb:GetItem", "dynamodb:PutItem", "dynamodb:Query"], Resource = aws_dynamodb_table.main.arn },
      { Effect = "Allow", Action = "dynamodb:UpdateItem", Resource = aws_dynamodb_table.main.arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["_leases"] } } },
    ]
  })
}

resource "aws_iam_instance_profile" "worker" {
  name = "${var.name}-worker"
  role = aws_iam_role.worker.name
}

resource "aws_launch_template" "worker" {
  name                   = "${var.name}-worker"
  image_id               = data.aws_ssm_parameter.al2023.insecure_value
  update_default_version = true
  vpc_security_group_ids = [aws_security_group.worker.id]
  user_data = base64encode(templatefile("${path.module}/user_data.sh.tftpl", {
    region = var.region
    source = "s3://${aws_s3_object.bundle.bucket}/${aws_s3_object.bundle.key}"
    frames = aws_s3_bucket.this["frames"].bucket
    table  = aws_dynamodb_table.main.name
  }))
  iam_instance_profile {
    arn = aws_iam_instance_profile.worker.arn
  }
  metadata_options {
    http_tokens = "required"
  }
  tag_specifications {
    resource_type = "instance"
    tags          = { Name = "${var.name}-worker", Project = var.name }
  }
}

# スポットと、スポットが取れないときのオンデマンド。台数は Lambda が決める。
resource "aws_autoscaling_group" "worker" {
  for_each                  = local.asg
  name                      = each.value
  min_size                  = 0
  max_size                  = var.max_workers
  health_check_grace_period = 0
  default_instance_warmup   = 0
  vpc_zone_identifier       = [for s in aws_subnet.private : s.id]

  mixed_instances_policy {
    instances_distribution {
      on_demand_percentage_above_base_capacity = each.key == "spot" ? 0 : 100
      spot_allocation_strategy                 = "price-capacity-optimized"
      on_demand_allocation_strategy            = "prioritized"
    }
    launch_template {
      launch_template_specification {
        launch_template_id = aws_launch_template.worker.id
        version            = "$Latest"
      }
      dynamic "override" {
        for_each = var.instance_types
        content {
          instance_type = override.value
        }
      }
    }
  }

  lifecycle {
    ignore_changes = [desired_capacity, vpc_zone_identifier] # 台数と、使う AZ は、Lambda が変える
  }
  depends_on = [aws_vpc_endpoint.gateway, aws_route_table_association.private, aws_iam_role_policy.worker]
}
