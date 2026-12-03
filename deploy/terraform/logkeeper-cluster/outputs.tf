output "journal" {
  description = "The journal this pool serves."
  value       = var.journal
}

output "placement" {
  description = <<-EOT
    The segment placement of this journal (OD-SP4). Logkeeper fills in the
    ensemble; RTDB never chooses it. Data journals: 3 voters, at most 1 per
    zone. Region anchor journal: 5 voters, at most 2 per zone, and no
    database or activation streams.
  EOT
  value       = local.placement
}

output "placement_profiles" {
  description = "Every journal kind's placement: application data journals and the region anchor journal."
  value = {
    application   = local.placement_profiles.data
    region_anchor = local.placement_profiles.anchor
  }
}

output "discovery_domain" {
  description = "Keepers of this journal resolve as <keeper uuid>.<discovery_domain>:5448."
  value       = local.discovery_domain
}

output "anchor" {
  description = "Base64 of the journal anchor. Null until deploy/init-journal.sh ran and Terraform refreshed."
  value       = aws_ssm_parameter.anchor.insecure_value != local.uninitialized ? aws_ssm_parameter.anchor.insecure_value : null
}

output "journal_init" {
  description = "Operator input for deploy/init-journal.sh. Attach initializer_policy_arn to the operator who bootstraps the journal."
  value = {
    region                 = local.region
    journal                = var.journal.id
    voters                 = local.placement.members
    max_members_per_zone   = local.placement.max_members_per_zone
    groups                 = { for zone, group in aws_autoscaling_group.keeper : zone => group.name }
    service_id             = aws_service_discovery_service.keeper.id
    port                   = local.port
    anchor_parameter       = aws_ssm_parameter.anchor.name
    anchor_set_parameter   = one([for p in aws_ssm_parameter.anchor_set : p.name])
    identity               = local.reconcile_identity
    initializer_policy_arn = aws_iam_policy.journal_initializer.arn
  }
}

output "lifecycle_queue_url" {
  description = "The queue of this pool's lifecycle notices, which wake the reconciler."
  value       = aws_sqs_queue.lifecycle.url
}

output "keeper_image_parameter" {
  description = "The SSM parameter holding the target keeper binary. The reconciler's deploy class pins keepers to it one at a time."
  value       = aws_ssm_parameter.keeper_image.name
}

output "reconcile_service" {
  description = "The reconciler's ECS service (SPEC §5.11: classes roster, custody, deploy, drill)."
  value       = aws_ecs_service.reconcile.name
}

output "ca_certificate" {
  description = "PEM trust bundle."
  value       = var.pki.ca_certificate
}
