# The journal's anchor and named URL exist only after `logkeeper journal init`
# runs against the booted keepers, because each keeper mints its identity and
# history key on first boot. deploy/init-journal.sh runs it once and writes
# both values here; the module then publishes them as outputs.

locals {
  # Unnamed entries: `journal init` learns each keeper's ID from its TLS
  # certificate. Consumers need the named journal_url instead.
  keeper_endpoints = "logkeeper+tls://${join(",", [for slot in keys(local.bootstrap_slots) : "${local.slots[slot].host}:${local.port}"])}"
  uninitialized    = "uninitialized"
  bootstrap_published = (
    aws_ssm_parameter.journal_url.insecure_value != local.uninitialized &&
    aws_ssm_parameter.anchor.insecure_value != local.uninitialized
  )
}

resource "aws_ssm_parameter" "journal_url" {
  name           = "/logkeeper/${var.name}/journal-url"
  description    = "Named journal URL written by deploy/init-journal.sh"
  type           = "String"
  insecure_value = local.uninitialized

  lifecycle {
    ignore_changes = [insecure_value]
  }
}

resource "aws_ssm_parameter" "anchor" {
  name           = "/logkeeper/${var.name}/anchor"
  description    = "Base64 journal trust anchor written by deploy/init-journal.sh"
  type           = "String"
  insecure_value = local.uninitialized

  lifecycle {
    ignore_changes = [insecure_value]
  }
}

resource "aws_iam_policy" "journal_initializer" {
  name = "${var.name}-journal-initializer"
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = ["ssm:GetParameter", "ssm:PutParameter"]
      Resource = [aws_ssm_parameter.journal_url.arn, aws_ssm_parameter.anchor.arn]
    }]
  })
}
