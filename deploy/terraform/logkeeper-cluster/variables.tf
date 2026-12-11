variable "name" {
  description = "Pool name, unique in the AWS account and region. One module instance deploys one cell's keepers."
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{0,30}$", var.name))
    error_message = "Use a lowercase name of 1–31 characters."
  }
}

variable "cell" {
  description = <<-EOT
    The cell these keepers serve: their certificates' `urn:logkeeper:cell:<cell>`
    and their hints under `hint/<cell>/` in the registers bucket.
  EOT
  type        = string

  validation {
    condition     = can(regex("^[a-z0-9][a-z0-9-]{0,62}$", var.cell))
    error_message = "Use 1–63 lowercase letters, digits or hyphens."
  }
}

variable "vpc_id" {
  description = "VPC for the keepers."
  type        = string
}

variable "private_subnet_ids" {
  description = "Private subnets, one per availability zone, at least three distinct zones (a segment's members are one keeper in each of three zones). Each gets its own Auto Scaling group."
  type        = list(string)

  validation {
    condition     = length(var.private_subnet_ids) >= 3 && length(distinct(var.private_subnet_ids)) == length(var.private_subnet_ids)
    error_message = "Supply at least three different private subnets."
  }
}

variable "keepers_per_zone" {
  description = <<-EOT
    Keepers in each zone's group. The group replaces a failed instance with a
    new keeper (a new identity on a fresh disk); nothing else changes the
    count. Every keeper is protected from scale-in: to shrink, an operator
    terminates a chosen keeper (README).
  EOT
  type        = number
  default     = 2

  validation {
    condition     = var.keepers_per_zone >= 1 && floor(var.keepers_per_zone) == var.keepers_per_zone
    error_message = "Use a whole number of at least 1."
  }
}

variable "client_security_group_ids" {
  description = "Security groups permitted to connect to TCP 5448: the nodes of the cell's pools."
  type        = set(string)

  validation {
    condition     = length(var.client_security_group_ids) > 0
    error_message = "Supply at least one client security group."
  }
}

variable "metrics_security_group_ids" {
  description = "Security groups permitted to scrape the keepers' Prometheus endpoint (TCP 9448). Empty: no scrape from outside the host."
  type        = set(string)
  default     = []
}

variable "instance_type" {
  description = "Qualified arm64 or x86_64 Nitro EC2 type with exactly one local NVMe SSD."
  type        = string
  default     = "i8g.large"
}

variable "ami_id" {
  description = "Qualified Amazon Linux 2023 AMI with cloud-init, matching the instance type architecture."
  type        = string
}

variable "image_repository_name" {
  description = "Logkeeper's private ECR repository in the AWS provider's account and region."
  type        = string
}

variable "image_digest" {
  description = "Immutable Logkeeper multi-platform image index digest. Keepers read it at each start; a change restarts nothing (README: roll a release)."
  type        = string

  validation {
    condition     = can(regex("^sha256:[0-9a-f]{64}$", var.image_digest))
    error_message = "Supply an immutable SHA-256 image digest."
  }
}

variable "pki" {
  description = <<-EOT
    The cell's AWS Private CA, which issues the keepers' TLS identities and
    which every node and keeper of the cell trusts: its ARN, signing
    algorithm and PEM trust bundle. `validity_days` is the keeper
    certificate's lifetime, at most 7 days (the cell CA's short-lived
    mode). Each keeper host renews its certificate while the keeper runs,
    between two thirds and three quarters of that lifetime, and the keeper
    hot-reloads it (SPEC §7.3, README: Renew a certificate).
  EOT
  type = object({
    ca_arn            = string
    signing_algorithm = string
    ca_certificate    = string
    validity_days     = optional(number, 7)
  })

  validation {
    condition = (
      var.pki.validity_days >= 3 && var.pki.validity_days <= 7 &&
      floor(var.pki.validity_days) == var.pki.validity_days
    )
    error_message = "pki.validity_days must be a whole number from 3 to 7: the cell CA issues short-lived certificates of at most 7 days."
  }
}

variable "timings" {
  description = <<-EOT
    Keeper timings (IMPLEMENTATION §2, SPEC r4 §5.5):
    - `quiet_ms`: the cell's writer silence `q`. Must equal the nodes' `q`
      (RTDB's `multi_logkeeper.q_ms`, the nodes' `--q-cell-ms`).
    - `segment_expiry_secs`: an empty segment with no append for this long
      becomes a tombstone. At least 60 × q; default 6 h. RTDB's
      `multi_logkeeper.segment_expiry_secs` must be the same.
    - `hint_ttl_secs`: how long a keeper hint stays live; republished every
      third of it.
    - `capacity`: most live segments a keeper holds (`Full` beyond).
  EOT
  type = object({
    quiet_ms            = number
    segment_expiry_secs = optional(number, 21600)
    hint_ttl_secs       = optional(number, 30)
    capacity            = optional(number, 1048576)
  })

  validation {
    condition = (
      var.timings.quiet_ms > 0 &&
      var.timings.segment_expiry_secs * 1000 >= 60 * var.timings.quiet_ms &&
      var.timings.hint_ttl_secs >= 3 &&
      var.timings.capacity > 0
    )
    error_message = "Use quiet_ms > 0, segment_expiry_secs ≥ 60 × quiet_ms / 1000, hint_ttl_secs ≥ 3 and capacity > 0."
  }
}

# ---------------------------------------------------------------------------
# The cell's registers bucket: consumed, or created here (`create_registers`)
# ---------------------------------------------------------------------------

variable "create_registers" {
  description = "Create the cell's registers bucket, its policy, and the node and control roles here (standalone). Leave false when RTDB's rtdb-cluster module owns them (its `multi_registers` output) and pass `registers_bucket_name`."
  type        = bool
  default     = false
}

variable "registers_bucket_name" {
  description = "The cell's registers bucket (RTDB output `multi_logkeeper.registers_bucket_name`). Required unless `create_registers`."
  type        = string
  default     = null
}

variable "node_pools" {
  description = "With `create_registers`: the cell's pools. One node role per pool, with RTDB's node grants on the registers."
  type        = list(string)
  default     = []

  validation {
    condition     = alltrue([for pool in var.node_pools : can(regex("^[a-z0-9][a-z0-9-]{0,62}$", pool))])
    error_message = "Pools are 1–63 lowercase letters, digits or hyphens."
  }

  validation {
    condition     = length(setintersection(var.node_pools, ["keepers", "control"])) == 0
    error_message = "`keepers` and `control` are reserved pools and name no database."
  }
}

variable "role_trust" {
  description = "With `create_registers`: the services that assume the node and control roles (default ECS tasks), and `control_principals`, other IAM principals that may assume the control role, the only writer of `route/<cell>/`."
  type = object({
    services           = optional(list(string), ["ecs-tasks.amazonaws.com"])
    control_principals = optional(list(string), [])
  })
  default = {}
}

variable "advance_directory" {
  description = "Application pools served by the signed owner-feed directory and the cell clock drift bound in milliseconds."
  type = object({
    pools    = set(string)
    drift_ms = number
  })
  default = null

  validation {
    condition = var.advance_directory == null ? true : (
      length(var.advance_directory.pools) > 0 &&
      var.advance_directory.drift_ms >= 0 &&
      floor(var.advance_directory.drift_ms) == var.advance_directory.drift_ms &&
      alltrue([for pool in var.advance_directory.pools :
        can(regex("^[A-Za-z0-9._-]{1,63}$", pool)) && !contains([".", "..", "keepers", "control"], pool)
      ])
    )
    error_message = "Use configured application pool names and a whole, nonnegative drift_ms."
  }
}
