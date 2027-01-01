# 試験用の送信ページ。接続先は、Terraform が config.js に書き込む。

locals {
  web_origin = "https://${aws_cloudfront_distribution.web.domain_name}"
  api_base   = "https://${aws_api_gateway_rest_api.main.id}.execute-api.${var.region}.amazonaws.com/${local.stage}"
}

resource "aws_cloudfront_origin_access_control" "web" {
  name                              = "${var.name}-web"
  origin_access_control_origin_type = "s3"
  signing_behavior                  = "always"
  signing_protocol                  = "sigv4"
}

data "aws_cloudfront_cache_policy" "disabled" {
  name = "Managed-CachingDisabled"
}

resource "aws_cloudfront_distribution" "web" {
  enabled             = true
  comment             = "${var.name} sender page"
  default_root_object = "sender.html"
  price_class         = "PriceClass_200"
  origin {
    origin_id                = "web"
    domain_name              = aws_s3_bucket.this["web"].bucket_regional_domain_name
    origin_access_control_id = aws_cloudfront_origin_access_control.web.id
  }
  default_cache_behavior {
    target_origin_id       = "web"
    viewer_protocol_policy = "redirect-to-https"
    allowed_methods        = ["GET", "HEAD"]
    cached_methods         = ["GET", "HEAD"]
    cache_policy_id        = data.aws_cloudfront_cache_policy.disabled.id
  }
  restrictions {
    geo_restriction {
      restriction_type = "none"
    }
  }
  viewer_certificate {
    cloudfront_default_certificate = true
  }
}

resource "aws_s3_bucket_policy" "web" {
  bucket = aws_s3_bucket.this["web"].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Principal = { Service = "cloudfront.amazonaws.com" }
      Action    = "s3:GetObject"
      Resource  = "${aws_s3_bucket.this["web"].arn}/*"
      Condition = { StringEquals = { "AWS:SourceArn" = aws_cloudfront_distribution.web.arn } }
    }]
  })
}

resource "aws_s3_object" "sender" {
  bucket       = aws_s3_bucket.this["web"].id
  key          = "sender.html"
  source       = "${path.module}/../web/sender.html"
  source_hash  = filemd5("${path.module}/../web/sender.html")
  content_type = "text/html; charset=utf-8"
}

resource "aws_s3_object" "config" {
  bucket       = aws_s3_bucket.this["web"].id
  key          = "config.js"
  content_type = "text/javascript; charset=utf-8"
  content = "window.HDT = ${jsonencode({
    api     = "${local.api_base}/frames"
    cameras = "${local.api_base}/cameras"
    admin   = aws_lambda_function_url.admin.function_url
  })};\n"
}
