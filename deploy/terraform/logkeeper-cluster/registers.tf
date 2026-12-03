# The cell's registers bucket (SPEC r4 §5.1, §5.2), created here only when
# this module runs standalone (`create_registers`). When RTDB's rtdb-cluster
# module owns it (`multi_registers.tf`), pass `registers_bucket_name`.
# Everything below mirrors RTDB's resources and grants:
#   head/<pool>/<hh>/<db>           Hot | Cold | End; `seal`'s CAS      that pool's nodes; create-only or if-match
#   name/<pool>/<name>              Bound | Dropped | Moved             that pool's nodes; create-only or if-match
#   member/<pool>/<ring>/<node>     self-written node hints (T9)        that pool's nodes; create or if-match
#   due/<pool>/<hh>/<due_at>/...    create-only timer markers           that pool's nodes; create-only, then delete
#   route/<cell>/<name>             name → pool                         the control role only; create-only or if-match
#   named/<cell>/, retry/<cell>/    RTDB's control records              the control role only
#   keeper/<cell>/<zone>/...        self-written keeper hints (T9)      the keeper role (identity.tf)
# Registers carry no user data and no keys, so they are encrypted with
# SSE-S3. The bucket policy denies every PutObject under head/, name/,
# route/, due/, named/ and retry/ that is neither a create nor a
# compare-and-set, for every principal.

locals {
  registers_bucket_name = var.create_registers ? aws_s3_bucket.registers[0].bucket : var.registers_bucket_name
  registers_arn         = "arn:${local.partition}:s3:::${local.registers_bucket_name}"

  route_prefix = "route/${var.cell}/"
}

resource "aws_s3_bucket" "registers" {
  count  = var.create_registers ? 1 : 0
  bucket = "${var.name}-reg-${local.account}-${local.region}"
}

resource "aws_s3_bucket_public_access_block" "registers" {
  count                   = var.create_registers ? 1 : 0
  bucket                  = aws_s3_bucket.registers[0].id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_ownership_controls" "registers" {
  count  = var.create_registers ? 1 : 0
  bucket = aws_s3_bucket.registers[0].id
  rule {
    object_ownership = "BucketOwnerEnforced"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "registers" {
  count  = var.create_registers ? 1 : 0
  bucket = aws_s3_bucket.registers[0].id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm = "AES256"
    }
  }
}

resource "aws_s3_bucket_policy" "registers" {
  count  = var.create_registers ? 1 : 0
  bucket = aws_s3_bucket.registers[0].id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Sid       = "DenyInsecureTransport"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:*"
        Resource  = [local.registers_arn, "${local.registers_arn}/*"]
        Condition = { Bool = { "aws:SecureTransport" = "false" } }
      },
      # Both keys absent: a blind overwrite. Every authority register and
      # timer write is a create or a compare-and-set. Member and keeper hints
      # are left to IAM and the code: they are inert (T9).
      {
        Sid       = "DenyUnconditionalWrites"
        Effect    = "Deny"
        Principal = "*"
        Action    = "s3:PutObject"
        Resource  = [for kind in ["head", "name", "route", "due", "named", "retry"] : "${local.registers_arn}/${kind}/*"]
        Condition = { Null = { "s3:if-none-match" = "true", "s3:if-match" = "true" } }
      },
    ]
  })
  depends_on = [aws_s3_bucket_public_access_block.registers]
}
