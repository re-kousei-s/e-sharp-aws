# 監視ツール用の、見るだけの IAM ユーザー。アクセスキーは task monitor:key で作る（Terraform の状態には残さない）。

resource "aws_iam_user" "monitor" {
  name          = "${var.name}-monitor"
  force_destroy = true # 作ったアクセスキーごと消す
}

resource "aws_iam_user_policy" "monitor" {
  name = "read-only"
  user = aws_iam_user.monitor.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      { Effect = "Allow", Action = ["ec2:DescribeInstances", "autoscaling:DescribeScalingActivities", "lambda:ListFunctions", "cloudwatch:GetMetricData"], Resource = "*", Condition = { StringEquals = { "aws:RequestedRegion" = var.region } } },
      { Effect = "Allow", Action = "logs:FilterLogEvents", Resource = [for g in aws_cloudwatch_log_group.lambda : "${g.arn}:*"] },
      { Effect = "Allow", Action = ["dynamodb:PartiQLSelect", "dynamodb:BatchGetItem"], Resource = aws_dynamodb_table.main.arn },
      { Effect = "Allow", Action = "s3:ListBucket", Resource = aws_s3_bucket.this["frames"].arn },
    ]
  })
}
