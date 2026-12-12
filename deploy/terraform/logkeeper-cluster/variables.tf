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

variable "trusted_prefix_list_ids" {
  description = "IPv6 managed prefix lists (gateway aggregates, Home) permitted to connect to TCP 5448. Member networking is IPv6 only (R128): an IPv4 prefix list is refused."
  type        = set(string)
  default     = []
  nullable    = false

  validation {
    condition     = alltrue([for id in var.trusted_prefix_list_ids : can(regex("^pl-[0-9a-f]+$", id))])
    error_message = "Each trusted prefix list is a managed prefix list ID (pl-...)."
  }
}

variable "peer_ipv6_cidrs" {
  description = "Peer IPv6 CIDR blocks permitted to connect to TCP 5448. Member networking is IPv6 only (R128): IPv4 and IPv4-mapped blocks are refused."
  type        = set(string)
  default     = []
  nullable    = false

  validation {
    condition = alltrue([for cidr in var.peer_ipv6_cidrs :
      can(cidrhost(cidr, 0)) && strcontains(cidr, ":") && !startswith(lower(cidr), "::ffff:")
    ])
    error_message = "Each peer CIDR must be an IPv6 CIDR block (not IPv4 or IPv4-mapped)."
  }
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
  description = "Immutable Logkeeper multi-platform image index digest embedded in the keeper launch template."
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
      (the RTDB cell's `keepers.q_ms` output).
    - `segment_expiry_secs`: an empty segment with no append for this long
      becomes a tombstone. At least 60 × q; default 6 h. RTDB publishes this value as
      `keepers.segment_expiry_secs`.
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
# The registers bucket belongs to the RTDB cell.
variable "registers_bucket_name" {
  description = "The registers.bucket_name output of RTDB's rtdb-cell module."
  type        = string
  nullable    = false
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
