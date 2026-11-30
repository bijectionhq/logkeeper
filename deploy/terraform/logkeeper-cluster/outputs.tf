output "journal_url" {
  description = "Initial named journal URL (UUID@HOST:PORT entries for slots 1–3). Null until initialization is published and Terraform refreshed. Track subsequent routes in operator configuration."
  value       = local.bootstrap_published ? aws_ssm_parameter.journal_url.insecure_value : null
}

output "capacity_keepers" {
  description = "Additional slots for operator enrollment. Contains deployment addresses and AZs, without keeper UUIDs or roster membership."
  value = {
    for slot, subnet_slot in var.additional_keepers : slot => {
      endpoint             = "${local.slots[slot].host}:${local.port}"
      zone                 = data.aws_subnet.keeper[tostring(subnet_slot)].availability_zone
      availability_zone_id = data.aws_subnet.keeper[tostring(subnet_slot)].availability_zone_id
    }
  }
}

output "anchor" {
  description = "Base64 of the journal trust anchor file consumers pin. Null until deploy/init-journal.sh ran and Terraform refreshed."
  value       = local.bootstrap_published ? aws_ssm_parameter.anchor.insecure_value : null
}

output "journal_init" {
  description = "Operator input for deploy/init-journal.sh. Attach initializer_policy_arn to the operator who initializes the journal."
  value = {
    region                 = local.region
    keeper_endpoints       = local.keeper_endpoints
    journal_url_parameter  = aws_ssm_parameter.journal_url.name
    anchor_parameter       = aws_ssm_parameter.anchor.name
    initializer_policy_arn = aws_iam_policy.journal_initializer.arn
  }
}

output "ca_certificate" {
  description = "PEM trust bundle for client credentials."
  value       = var.pki.ca_certificate
}

output "client_issuance" {
  description = "Operator input for deploy/issue-client.sh. Attach issuer_policy_arn to the trusted issuer."
  value = merge(local.client_pki, {
    region            = local.region
    ca_certificate    = var.pki.ca_certificate
    issuer_policy_arn = aws_iam_policy.client_issuer.arn
    key_secrets       = { for name, secret in aws_secretsmanager_secret.client : name => secret.arn }
  })
}
