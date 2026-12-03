# The region's log archive (SPEC §5.5, IMPLEMENTATION §2.6): every object is
# create-only under archive/<log:032x>/ and content-named, so a writer can
# only add objects. Hints are create-only per segment. Only records slices
# are ever deleted (by keepers, once wholly below the log floor); leaves,
# terminals, hints and roots live as long as the log.

locals {
  archive_arn = "arn:${local.partition}:s3:::${var.archive_bucket.name}"
}

resource "aws_s3_bucket" "archive" {
  count  = var.archive_bucket.create ? 1 : 0
  bucket = var.archive_bucket.name
}

resource "aws_s3_bucket_versioning" "archive" {
  count  = var.archive_bucket.create ? 1 : 0
  bucket = aws_s3_bucket.archive[0].id

  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "archive" {
  count  = var.archive_bucket.create ? 1 : 0
  bucket = aws_s3_bucket.archive[0].id

  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm = "aws:kms"
    }
    bucket_key_enabled = true
  }
}

resource "aws_s3_bucket_public_access_block" "archive" {
  count                   = var.archive_bucket.create ? 1 : 0
  bucket                  = aws_s3_bucket.archive[0].id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_policy" "archive" {
  count  = var.archive_bucket.create ? 1 : 0
  bucket = aws_s3_bucket.archive[0].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "CreateOnly"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:PutObject"
        Resource  = "${local.archive_arn}/archive/*"
        Condition = { "Null" = { "s3:if-none-match" = "true" } }
      },
      {
        Sid       = "CreateOnlyStar"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:PutObject"
        Resource  = "${local.archive_arn}/archive/*"
        Condition = { StringNotEquals = { "s3:if-none-match" = "*" } }
      },
      {
        Sid         = "KeepHistory"
        Effect      = "Deny"
        Principal   = "*"
        Action      = ["s3:DeleteObject", "s3:DeleteObjectVersion"]
        NotResource = "${local.archive_arn}/archive/*/*/records/*"
      },
      {
        Sid       = "TlsOnly"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:*"
        Resource  = [local.archive_arn, "${local.archive_arn}/*"]
        Condition = { Bool = { "aws:SecureTransport" = "false" } }
      },
    ]
  })
}
