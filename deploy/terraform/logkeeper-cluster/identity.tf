# Certificates name {node, cell, pool, role} and never a database
# (SPEC P6, IMPLEMENTATION §2.5):
#   urn:logkeeper:node:<uuid>  urn:logkeeper:cell:<cell>
#   urn:logkeeper:pool:<pool>  urn:logkeeper:role:<node|steward|repairer|keeper>
#   urn:logkeeper:journal:<032x>  (steward role only)
# The steward role (OD-SP11) is the reconciler's: Custody claims on any
# segment of its cell, with scope-preserving extends only; Writer claims on
# its journal's own log (roster records); floors and forgetting. It never
# appends data or changes a scope. Keepers and the reconciler mint their own
# keys and request their own certificates. Keys never leave the machine
# that uses them.

locals {
  # Server and client authentication: keepers serve and call each other.
  keeper_pki = {
    ca_arn            = var.pki.ca_arn
    signing_algorithm = var.pki.signing_algorithm
    template_arn      = "arn:${local.partition}:acm-pca:::template/EndEntityCertificate/V1"
  }
  # Client authentication only: the reconciler calls keepers and serves
  # nothing but its metrics.
  steward_pki = merge(local.keeper_pki, {
    template_arn = "arn:${local.partition}:acm-pca:::template/EndEntityClientAuthCertificate/V1"
  })
}

resource "aws_iam_role" "keeper" {
  name = "${var.name}-keeper"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { Service = "ec2.amazonaws.com" }
    }]
  })
}

resource "aws_iam_instance_profile" "keeper" {
  name = aws_iam_role.keeper.name
  role = aws_iam_role.keeper.name
}

resource "aws_iam_role_policy" "keeper" {
  name = "logkeeper"
  role = aws_iam_role.keeper.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect    = "Allow"
        Action    = "acm-pca:IssueCertificate"
        Resource  = var.pki.ca_arn
        Condition = { StringEquals = { "acm-pca:TemplateArn" = local.keeper_pki.template_arn } }
      },
      {
        Effect   = "Allow"
        Action   = "acm-pca:GetCertificate"
        Resource = var.pki.ca_arn
      },
      {
        # A keeper publishes the identity it minted on its disk and the
        # binary its host last started, and nothing else.
        Effect   = "Allow"
        Action   = "ec2:CreateTags"
        Resource = "arn:${local.partition}:ec2:${local.region}:${local.account}:instance/*"
        Condition = {
          StringEquals                = { "aws:ResourceTag/LogkeeperJournal" = var.journal.id }
          "ForAllValues:StringEquals" = { "aws:TagKeys" = ["LogkeeperId", "LogkeeperRunning"] }
        }
      },
      {
        # The host reads its pin (set by the reconciler's deploy class) and
        # the target binary; it never writes either.
        Effect   = "Allow"
        Action   = "ssm:GetParameter"
        Resource = [aws_ssm_parameter.keeper_image.arn, "${local.pins_arn}/*"]
      },
      {
        Effect = "Allow"
        Action = [
          "ssm:UpdateInstanceInformation",
          "ssmmessages:CreateControlChannel", "ssmmessages:CreateDataChannel",
          "ssmmessages:OpenControlChannel", "ssmmessages:OpenDataChannel",
        ]
        Resource = "*"
      },
      {
        Effect   = "Allow"
        Action   = "ecr:GetAuthorizationToken"
        Resource = "*"
      },
      {
        Effect = "Allow"
        Action = [
          "ecr:BatchCheckLayerAvailability", "ecr:BatchGetImage", "ecr:GetDownloadUrlForLayer",
        ]
        Resource = local.registry_arn
      },
      {
        # Archive slices, terminals, hints and roots are create-only
        # (the bucket policy enforces If-None-Match); records slices are
        # collected once wholly below the log floor.
        Effect   = "Allow"
        Action   = ["s3:PutObject", "s3:GetObject"]
        Resource = "${local.archive_arn}/archive/*"
      },
      {
        Effect    = "Allow"
        Action    = "s3:ListBucket"
        Resource  = local.archive_arn
        Condition = { StringLike = { "s3:prefix" = ["archive/*"] } }
      },
      {
        Effect   = "Allow"
        Action   = "s3:DeleteObject"
        Resource = "${local.archive_arn}/archive/*/*/records/*"
      },
    ]
  })
}
