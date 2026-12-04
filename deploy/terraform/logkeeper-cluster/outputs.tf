output "cell" {
  description = "The cell these keepers serve."
  value       = var.cell
}

output "keeper_role_arn" {
  description = "The keepers' instance role."
  value       = aws_iam_role.keeper.arn
}

output "keeper_security_group_id" {
  description = "The keepers' security group (TCP 5448 from clients, 9448 for scrapes)."
  value       = aws_security_group.keeper.id
}

output "keeper_groups" {
  description = "Each zone's Auto Scaling group."
  value       = { for zone, group in aws_autoscaling_group.keeper : zone => group.name }
}

output "keeper_image_parameter" {
  description = "The SSM parameter holding the keeper image keepers start."
  value       = aws_ssm_parameter.keeper_image.name
}

output "registers" {
  description = "The cell's registers bucket and the keepers' prefix in it. Nodes read keeper hint buckets under `keeper_prefix` (`hint/<cell>/`, SCALE-v1 S1) to choose segment members."
  value = {
    bucket_name   = local.registers_bucket_name
    bucket_arn    = local.registers_arn
    keeper_prefix = local.keeper_prefix
    created       = var.create_registers
  }
}

output "roles" {
  description = "With `create_registers`: the node role of each pool and the control role, the only writer of `route/<cell>/`."
  value = {
    node    = { for pool, role in aws_iam_role.node : pool => role.arn }
    control = one(aws_iam_role.control[*].arn)
  }
}

output "timings" {
  description = "The keepers' timings. Nodes must use the same `quiet_ms` (`q`); RTDB's `multi.logkeeper.q_ms` and `segment_expiry_secs` must equal these."
  value       = var.timings
}

output "ca_certificate" {
  description = "PEM trust bundle of the cell CA."
  value       = var.pki.ca_certificate
}
