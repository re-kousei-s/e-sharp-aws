output "sender_url" {
  value = local.web_origin
}
output "admin_url" {
  value = aws_lambda_function_url.admin.function_url
}
output "frames_url" {
  value = "${local.api_base}/frames"
}
output "admin_token" {
  value     = random_password.token["admin"].result
  sensitive = true
}
output "device_token" {
  value     = random_password.token["device"].result
  sensitive = true
}
output "region" {
  value = var.region
}
output "name" {
  value = var.name
}
output "table" {
  value = aws_dynamodb_table.main.name
}
output "frames_bucket" {
  value = aws_s3_bucket.this["frames"].bucket
}
output "monitor_user" {
  value = aws_iam_user.monitor.name
}
