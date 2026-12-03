# Per-role IAM on the registers when this module runs standalone
# (`create_registers`): one node role per pool and the cell's control role.
# The grants mirror RTDB's (rtdb-cluster `multi_registers.tf`); when RTDB's
# module owns the registers it owns these roles too. The keeper role is
# identity.tf's.
#   node of <pool>: reads every pool's `head/`, its own pool's `name/`,
#                   `member/` and `due/`, the cell's `route/` and keeper
#                   hints; creates `head/`, `name/`, `member/`, `due/` of its
#                   pool (if-none-match), swaps `head/`, `name/`, `member/`
#                   (if-match), deletes `member/` and `due/`.
#   control:        the only writer of `route/<cell>/`, and RTDB's
#                   `named/<cell>/`, `retry/<cell>/` and `due/<cell>/retry/`.
# No role may delete a `head/` or `name/` register: `End` and a dropped name
# are values, not absences. Certificates for nodes come from the cell's CA
# through the caller's issuance path (RTDB's issuance function), not from
# this module.

locals {
  node_pools = var.create_registers ? toset(var.node_pools) : toset([])

  register_grants = merge(
    { for pool in local.node_pools : pool => {
      read = concat(
        [for other in var.node_pools : "head/${other}/"],
        [for kind in ["name", "member", "due"] : "${kind}/${pool}/"],
        [local.route_prefix, local.keeper_prefix],
      )
      create = [for kind in ["head", "name", "member", "due"] : "${kind}/${pool}/"]
      swap   = [for kind in ["head", "name", "member"] : "${kind}/${pool}/"]
      delete = ["member/${pool}/", "due/${pool}/"]
    } },
    var.create_registers ? {
      "*control" = {
        read   = [local.route_prefix, "named/${var.cell}/", "retry/${var.cell}/", "due/${var.cell}/retry/"]
        create = [local.route_prefix, "named/${var.cell}/", "retry/${var.cell}/", "due/${var.cell}/retry/"]
        swap   = [local.route_prefix, "named/${var.cell}/", "retry/${var.cell}/"]
        delete = ["retry/${var.cell}/", "due/${var.cell}/retry/"]
      }
    } : {},
  )

  # One policy document per grant set: list and read the `read` prefixes,
  # create and swap by condition, delete.
  register_policy = { for key, grants in local.register_grants : key => concat(
    [
      {
        Sid       = "RegistersList"
        Effect    = "Allow"
        Action    = "s3:ListBucket"
        Resource  = local.registers_arn
        Condition = { StringLike = { "s3:prefix" = [for prefix in grants.read : "${prefix}*"] } }
      },
      {
        Sid      = "RegistersRead"
        Effect   = "Allow"
        Action   = "s3:GetObject"
        Resource = [for prefix in grants.read : "${local.registers_arn}/${prefix}*"]
      },
    ],
    length(grants.create) == 0 ? [] : [{
      Sid       = "RegistersCreateOnly"
      Effect    = "Allow"
      Action    = "s3:PutObject"
      Resource  = [for prefix in grants.create : "${local.registers_arn}/${prefix}*"]
      Condition = { StringEquals = { "s3:if-none-match" = "*" } }
    }],
    length(grants.swap) == 0 ? [] : [{
      Sid       = "RegistersCompareAndSet"
      Effect    = "Allow"
      Action    = "s3:PutObject"
      Resource  = [for prefix in grants.swap : "${local.registers_arn}/${prefix}*"]
      Condition = { Null = { "s3:if-match" = "false" } }
    }],
    length(grants.delete) == 0 ? [] : [{
      Sid      = "RegistersDelete"
      Effect   = "Allow"
      Action   = "s3:DeleteObject"
      Resource = [for prefix in grants.delete : "${local.registers_arn}/${prefix}*"]
    }],
  ) }
}

resource "aws_iam_role" "node" {
  for_each = local.node_pools
  name     = "${var.name}-${each.key}-node"
  assume_role_policy = jsonencode({
    Version   = "2012-10-17"
    Statement = [{ Effect = "Allow", Principal = { Service = var.role_trust.services }, Action = "sts:AssumeRole" }]
  })
}

resource "aws_iam_role_policy" "node_registers" {
  for_each = local.node_pools
  name     = "logkeeper-node-registers"
  role     = aws_iam_role.node[each.key].id
  policy   = jsonencode({ Version = "2012-10-17", Statement = local.register_policy[each.key] })
}

resource "aws_iam_role" "control" {
  count = var.create_registers ? 1 : 0
  name  = "${var.name}-control"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = concat(
      [{ Effect = "Allow", Principal = { Service = var.role_trust.services }, Action = "sts:AssumeRole" }],
      length(var.role_trust.control_principals) == 0 ? [] : [
        { Effect = "Allow", Principal = { AWS = var.role_trust.control_principals }, Action = "sts:AssumeRole" },
      ],
    )
  })
}

resource "aws_iam_role_policy" "control" {
  count  = var.create_registers ? 1 : 0
  name   = "logkeeper-control-routes"
  role   = aws_iam_role.control[0].id
  policy = jsonencode({ Version = "2012-10-17", Statement = local.register_policy["*control"] })
}
