resource "aws_s3_bucket" "this" {
  for_each      = toset(["frames", "web", "artifacts"])
  bucket        = "${var.name}-${each.key}-${local.account}"
  force_destroy = true # terraform destroy で、中身ごと消す
}

resource "aws_s3_bucket_public_access_block" "this" {
  for_each                = aws_s3_bucket.this
  bucket                  = each.value.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

# 映像は、処理し終えたら消える。残ったものは 1 日で消す。
resource "aws_s3_bucket_lifecycle_configuration" "frames" {
  bucket = aws_s3_bucket.this["frames"].id
  rule {
    id     = "1day"
    status = "Enabled"
    filter {}
    expiration {
      days = 1
    }
    abort_incomplete_multipart_upload {
      days_after_initiation = 1
    }
  }
}

resource "aws_dynamodb_table" "main" {
  name             = var.name
  billing_mode     = "PAY_PER_REQUEST"
  hash_key         = "pk"
  range_key        = "sk"
  stream_enabled   = true
  stream_view_type = "KEYS_ONLY"
  attribute {
    name = "pk"
    type = "S"
  }
  attribute {
    name = "sk"
    type = "S"
  }
}
