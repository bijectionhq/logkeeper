# Keeper certificates name {node, cell, pool} and never a role or a database
# (transport::named, IDEAL L7): urn:logkeeper:node:<uuid>,
# urn:logkeeper:cell:<cell>, urn:logkeeper:pool:keepers. A keeper mints its
# own key on its instance store and requests its own certificate from the
# cell's CA. That identity is its only signing key: it serves mTLS with it
# and signs fence replies (SignedFenced) with it; there is no fence key.
#
# The CA issues at most 7 days (`pki.validity_days`), so the host renews the
# certificate while the keeper runs (logkeeper-renew.service, SPEC §7.3):
# re-issued for the same key, written atomically, hot-reloaded by the keeper.
# Issuing at first boot and renewing need the same two CA permissions below,
# and nothing else.

locals {
  # Server and client authentication: keepers serve, and call each other.
  keeper_pki = {
    ca_arn            = var.pki.ca_arn
    signing_algorithm = var.pki.signing_algorithm
    template_arn      = "arn:${local.partition}:acm-pca:::template/EndEntityCertificate/V1"
    validity_days     = var.pki.validity_days
  }

  # The keepers' prefix in the registers bucket (SPEC r4 §5.1, §5.2).
  keeper_prefix = "hint/${var.cell}/"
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
        # First boot and renewal (keeper.sh `pki_issue`): issue, then read
        # the certificate back. Only on the cell's CA, and only with the
        # end-entity template.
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
        # A keeper publishes its UUID and the image its host started on its
        # own instance, and nothing else.
        Effect   = "Allow"
        Action   = "ec2:CreateTags"
        Resource = "arn:${local.partition}:ec2:${local.region}:${local.account}:instance/*"
        Condition = {
          StringEquals                = { "aws:ResourceTag/LogkeeperPool" = var.name }
          "ForAllValues:StringEquals" = { "aws:TagKeys" = ["LogkeeperId", "LogkeeperRunning"] }
        }
      },
      {
        # The host reads the target binary; it never writes it.
        Effect   = "Allow"
        Action   = "ssm:GetParameter"
        Resource = aws_ssm_parameter.keeper_image.arn
      },
      {
        Effect = "Allow"
        Action = [
          # SSM sessions and Run Command (operators restart keepers with it).
          "ssm:UpdateInstanceInformation",
          "ssmmessages:CreateControlChannel", "ssmmessages:CreateDataChannel",
          "ssmmessages:OpenControlChannel", "ssmmessages:OpenDataChannel",
          "ec2messages:AcknowledgeMessage", "ec2messages:DeleteMessage", "ec2messages:FailMessage",
          "ec2messages:GetEndpoint", "ec2messages:GetMessages", "ec2messages:SendReply",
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
    ]
  })
}

# The keeper's registers (SPEC r4 §5.1, §5.2): it lists, reads, writes and
# deletes its own hint under `hint/<cell>/` and writes leaf summaries with
# conditional puts. RTDB's keeper role
# (rtdb-cluster `multi_keeper.tf`) grants the same on `hint/<cell>/`.
resource "aws_iam_role_policy" "keeper_registers" {
  name = "logkeeper-registers"
  role = aws_iam_role.keeper.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat([
      {
        Sid       = "KeeperRegistersList"
        Effect    = "Allow"
        Action    = "s3:ListBucket"
        Resource  = local.registers_arn
        Condition = { StringLike = { "s3:prefix" = ["${local.keeper_prefix}*"] } }
      },
      {
        Sid      = "KeeperHints"
        Effect   = "Allow"
        Action   = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"]
        Resource = "${local.registers_arn}/${local.keeper_prefix}*"
      },
      ], var.advance_directory == null ? [] : [{
        Sid    = "KeeperAdvanceDirectory"
        Effect = "Allow"
        Action = ["s3:GetObject", "s3:PutObject"]
        Resource = [for pool in var.advance_directory.pools :
          "${local.registers_arn}/dir/${var.cell}/${pool}/*"
        ]
    }])
  })
}
