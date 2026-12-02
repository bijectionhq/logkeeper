variable "kernel_control_streams" {
  description = "Enable the five-member control stream bootstrap profile for a new kernel deployment."
  type        = bool
  default     = false
}

locals {
  kernel_bootstrap_slots = ["1", "2", "3", "4", "5"]
  kernel_bootstrap_zones = [
    for slot in local.kernel_bootstrap_slots : local.slots[slot].subnet_slot
    if contains(keys(local.slots), slot)
  ]
}

output "kernel_journal_init" {
  description = "Five-endpoint input for deploy/init-kernel-journal.sh. Null outside the kernel bootstrap profile."
  value = var.kernel_control_streams ? {
    region                 = local.region
    keeper_endpoints       = "logkeeper+tls://${join(",", [for slot in local.kernel_bootstrap_slots : "${local.slots[slot].host}:${local.port}" if contains(keys(local.slots), slot)])}"
    journal_url_parameter  = aws_ssm_parameter.journal_url.name
    anchor_parameter       = aws_ssm_parameter.anchor.name
    initializer_policy_arn = aws_iam_policy.journal_initializer.arn
  } : null

  precondition {
    condition = !var.kernel_control_streams || (
      length(local.kernel_bootstrap_zones) == 5 &&
      alltrue([
        for zone in ["1", "2", "3"] :
        length([for slot_zone in local.kernel_bootstrap_zones : slot_zone if slot_zone == zone]) <= 2
      ])
    )
    error_message = "The kernel profile requires slots 1–5 with at most two bootstrap keepers in each AZ. Provision additional slots 4 and 5 in different AZs."
  }
}

output "kernel_stream_placement" {
  description = "Genesis placement policy for Logkeeper and RTDB control streams and RTDB application streams."
  value = var.kernel_control_streams ? {
    journal         = { members = 5, max_members_per_zone = 2 }
    rtdb_root       = { members = 5, max_members_per_zone = 2 }
    rtdb_activation = { members = 5, max_members_per_zone = 2 }
    application     = { members = 3, max_members_per_zone = 1 }
  } : null
}
