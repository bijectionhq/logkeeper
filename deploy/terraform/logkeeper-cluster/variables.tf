variable "name" {
  description = "Pool name, unique in the AWS account and region. One module instance deploys one journal's keeper pool."
  type        = string

  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{0,30}$", var.name))
    error_message = "Use a lowercase name of 1–31 characters."
  }
}

variable "journal" {
  description = <<-EOT
    The journal this pool serves. `id` is 32 lowercase hex digits. `kind` is
    `data` (a cell's data journal: segments of 3 voters, one per zone) or
    `anchor` (the region anchor journal for signed time: 5 voters as
    2/2/1). The anchor journal carries no database streams.
  EOT
  type = object({
    id   = string
    kind = string
  })

  validation {
    condition     = can(regex("^[0-9a-f]{32}$", var.journal.id)) && var.journal.id != "00000000000000000000000000000000"
    error_message = "journal.id must be 32 lowercase hex digits and nonzero."
  }

  validation {
    condition     = contains(["data", "anchor"], var.journal.kind)
    error_message = "journal.kind must be data or anchor."
  }
}

variable "cell" {
  description = "The cell this journal serves; certificate scope `urn:logkeeper:cell:<cell>`. The region anchor journal uses the region's name."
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
  description = "Private subnets, one per availability zone, at least three distinct zones. Each gets its own Auto Scaling group."
  type        = list(string)

  validation {
    condition     = length(var.private_subnet_ids) >= 3 && length(distinct(var.private_subnet_ids)) == length(var.private_subnet_ids)
    error_message = "Supply at least three different private subnets."
  }
}

variable "keepers_per_zone" {
  description = <<-EOT
    Bounds of each zone's group. The reconciler's roster class sets the desired count
    inside them. `min` must exceed the per-zone cap of an ensemble (1 for
    data journals, 2 for the anchor journal) so a lost keeper always has a
    replacement in its zone.
  EOT
  type = object({
    min = number
    max = number
  })
  default = {
    min = 3
    max = 64
  }

  validation {
    condition     = var.keepers_per_zone.min >= 2 && var.keepers_per_zone.min <= var.keepers_per_zone.max
    error_message = "Use 2 <= min <= max."
  }
}

variable "discovery" {
  description = "The region's Cloud Map private DNS namespace (`keepers.<region>.internal`), shared by every journal's pool."
  type = object({
    namespace_id   = string
    namespace_name = string
  })
}

variable "client_security_group_ids" {
  description = "Security groups permitted to connect to TCP 5448: nodes and workers of the cell's pools, the reconciler and repairers."
  type        = set(string)

  validation {
    condition     = length(var.client_security_group_ids) > 0
    error_message = "Supply at least one client security group."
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
  description = "Immutable Logkeeper multi-platform image index digest every keeper of the pool converges to. A change rolls keepers in place, one at a time, through the reconciler's deploy class; no instance is replaced."
  type        = string

  validation {
    condition     = can(regex("^sha256:[0-9a-f]{64}$", var.image_digest))
    error_message = "Supply an immutable SHA-256 image digest."
  }
}

variable "pki" {
  description = "The region's AWS Private CA, its signing algorithm and its PEM trust bundle."
  type = object({
    ca_arn            = string
    signing_algorithm = string
    ca_certificate    = string
  })
}

variable "archive_bucket" {
  description = "The region's archive bucket (`logkeeper-archive-<region>`). Set `create` on exactly one module instance per region."
  type = object({
    name   = string
    create = bool
  })
}

variable "key_home" {
  description = <<-EOT
    The storage domain's key home, where the keepers' at-rest epoch keys live
    (`keys/<domain>/logkeeper/<cell>/<pool>/epoch/<day>`): the RTDB Terraform output
    `multi_logkeeper`'s `key_home_domain`, `primary_bucket_name`,
    `secondary_bucket_name`, `key_prefix`, `kms_key_arn` and
    `kms_replica_arn`, copied as they are. Keepers refuse to start without it.
    The domain KMS key's key policy must also admit this module's keeper role.
  EOT
  type = object({
    key_home_domain       = string
    primary_bucket_name   = string
    secondary_bucket_name = string
    key_prefix            = string
    kms_key_arn           = string
    kms_replica_arn       = string
  })

  validation {
    condition     = var.key_home.key_prefix == "keys/${var.key_home.key_home_domain}/logkeeper/"
    error_message = "key_home.key_prefix must be keys/<key_home_domain>/logkeeper/."
  }
}

variable "limits" {
  description = "Keeper limits common to every keeper in the pool."
  type = object({
    stream_quota_bytes     = number
    max_record_bytes       = number
    round_bytes_per_stream = number
    round_requests         = number
  })
  default = {
    stream_quota_bytes     = 8589934592
    max_record_bytes       = 33554432
    round_bytes_per_stream = 4194304
    round_requests         = 64
  }

  validation {
    condition = (
      alltrue([for limit in values(var.limits) : limit > 0 && floor(limit) == limit && limit <= 9007199254740991]) &&
      var.limits.max_record_bytes <= min(var.limits.stream_quota_bytes, 4294967295)
    )
    error_message = "Limits must be positive, exactly representable integers. A record must fit its stream quota and the wire's u32 limit."
  }
}

variable "reconciler" {
  description = <<-EOT
    The journal's Logkeeper reconciler (`logkeeper reconcile`, SPEC §5.11):
    classes roster, custody, deploy and drill, run by `replicas` ECS tasks
    without election (every act is safe to duplicate; custody and drill work
    is partitioned among the running tasks). `image` is the digest-pinned
    reconcile image built from deploy/reconcile/Dockerfile. The segment
    watermarks are per keeper. Each class has its own token bucket.
  EOT
  type = object({
    cluster_arn        = string
    subnet_ids         = list(string)
    security_group_ids = set(string)
    image              = string
    replicas           = optional(number, 2)
    cpu                = optional(number, 512)
    memory             = optional(number, 1024)
    silent_after_secs  = optional(number, 60)
    segments_high      = optional(number, 200000)
    segments_low       = optional(number, 150000)
    segments_target    = optional(number, 100000)
    snapshot_every     = optional(number, 1024)
    deploy_settle_secs = optional(number, 120)
    drill_period_secs  = optional(number, 3600)
    drill_per_round    = optional(number, 4)
    budgets = optional(object({
      roster_per_sec  = optional(number, 20)
      roster_burst    = optional(number, 100)
      custody_per_sec = optional(number, 200)
      custody_burst   = optional(number, 200)
      deploy_per_sec  = optional(number, 0.0166667)
      drill_per_sec   = optional(number, 0.1)
      drill_burst     = optional(number, 8)
    }), {})
  })

  validation {
    condition     = can(regex("@sha256:[0-9a-f]{64}$", var.reconciler.image))
    error_message = "Pin the reconcile image by digest."
  }

  validation {
    condition     = var.reconciler.replicas >= 2
    error_message = "Run at least two reconciler replicas (SPEC §6.1)."
  }

  validation {
    condition = (
      var.reconciler.segments_target <= var.reconciler.segments_low &&
      var.reconciler.segments_low < var.reconciler.segments_high
    )
    error_message = "Use segments_target <= segments_low < segments_high."
  }

  validation {
    condition = alltrue([
      for rate in values(var.reconciler.budgets) : rate > 0
    ]) && var.reconciler.snapshot_every > 0 && var.reconciler.drill_period_secs > 0
    error_message = "Every budget, snapshot_every and drill_period_secs must be positive."
  }
}
