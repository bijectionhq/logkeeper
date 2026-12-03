# The journal's anchor (its initial roster and parameters) exists only after
# deploy/init-journal.sh bootstraps it on the first keepers, because each
# keeper mints its identity and history key on first boot. The script
# publishes it here and in the region's anchor set, which verifiers of
# signed time read (SPEC §12).

locals {
  uninitialized = "uninitialized"
}

resource "aws_ssm_parameter" "anchor" {
  name           = "/logkeeper/${local.region}/journals/${var.journal.id}/anchor"
  description    = "Base64 journal anchor written by deploy/init-journal.sh"
  type           = "String"
  insecure_value = local.uninitialized

  lifecycle {
    ignore_changes = [insecure_value]
  }
}

resource "aws_ssm_parameter" "anchor_set" {
  count          = var.journal.kind == "anchor" ? 1 : 0
  name           = "/logkeeper/${local.region}/anchors/${var.journal.id}"
  description    = "The region anchor journal's anchor, in the region's anchor set"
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
    Statement = [
      {
        Effect   = "Allow"
        Action   = ["ssm:GetParameter", "ssm:PutParameter"]
        Resource = concat([aws_ssm_parameter.anchor.arn], [for p in aws_ssm_parameter.anchor_set : p.arn])
      },
      {
        Effect   = "Allow"
        Action   = ["autoscaling:DescribeAutoScalingGroups", "ec2:DescribeInstances"]
        Resource = "*"
      },
      {
        Effect   = "Allow"
        Action   = ["servicediscovery:RegisterInstance", "servicediscovery:GetOperation"]
        Resource = "*"
      },
      {
        Effect    = "Allow"
        Action    = "acm-pca:IssueCertificate"
        Resource  = var.pki.ca_arn
        Condition = { StringEquals = { "acm-pca:TemplateArn" = local.steward_pki.template_arn } }
      },
      {
        Effect   = "Allow"
        Action   = "acm-pca:GetCertificate"
        Resource = var.pki.ca_arn
      },
    ]
  })
}
