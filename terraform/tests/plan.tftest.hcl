# AWS に触らずに、組み立てられるかを確かめる（task check）。
mock_provider "aws" {
  mock_data "aws_caller_identity" {
    defaults = { account_id = "123456789012" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::123456789012:role/test" }
  }
  mock_resource "aws_iam_instance_profile" {
    defaults = { arn = "arn:aws:iam::123456789012:instance-profile/test" }
  }
  mock_resource "aws_lambda_function" {
    defaults = { arn = "arn:aws:lambda:ap-northeast-1:123456789012:function:test", invoke_arn = "arn:aws:apigateway:ap-northeast-1:lambda:path/2015-03-31/functions/test/invocations" }
  }
  mock_resource "aws_dynamodb_table" {
    defaults = { arn = "arn:aws:dynamodb:ap-northeast-1:123456789012:table/test", stream_arn = "arn:aws:dynamodb:ap-northeast-1:123456789012:table/test/stream/x" }
  }
  mock_resource "aws_cloudwatch_event_rule" {
    defaults = { arn = "arn:aws:events:ap-northeast-1:123456789012:rule/test" }
  }
  mock_resource "aws_cloudwatch_log_group" {
    defaults = { arn = "arn:aws:logs:ap-northeast-1:123456789012:log-group:test" }
  }
  mock_resource "aws_api_gateway_rest_api" {
    defaults = { execution_arn = "arn:aws:execute-api:ap-northeast-1:123456789012:test" }
  }
  mock_resource "aws_cloudfront_distribution" {
    defaults = { arn = "arn:aws:cloudfront::123456789012:distribution/test", domain_name = "test.cloudfront.net" }
  }
}
mock_provider "random" {}

override_resource {
  target = aws_s3_bucket.this
  values = { arn = "arn:aws:s3:::test", id = "test", bucket_regional_domain_name = "test.s3.amazonaws.com" }
}

run "apply" {
  command = apply
  assert {
    condition     = alltrue([for g in aws_autoscaling_group.worker : g.min_size == 0 && g.max_size == 10])
    error_message = "ワーカーは、0 台から上限まで"
  }
  assert {
    condition     = length(aws_subnet.private) == 3
    error_message = "サブネットは 3 つ"
  }
}
