mock_provider "aws" {
  override_during = plan

  mock_data "aws_partition" {
    defaults = { partition = "aws", dns_suffix = "amazonaws.com" }
  }
  mock_data "aws_region" {
    defaults = { region = "eu-north-1" }
  }
  mock_data "aws_caller_identity" {
    defaults = { account_id = "123456789012" }
  }
  mock_data "aws_ec2_instance_type" {
    defaults = {
      supported_architectures = ["arm64"]
      hypervisor              = "nitro"
      instance_disks          = [{ count = 1, size = 468, type = "ssd" }]
    }
  }
  mock_data "aws_ami" {
    defaults = { architecture = "arm64" }
  }
  mock_data "aws_subnet" {
    defaults = { vpc_id = "vpc-fixture", map_public_ip_on_launch = false }
  }
}

variables {
  name                      = "fixture"
  vpc_id                    = "vpc-fixture"
  private_subnet_ids        = ["subnet-a", "subnet-b", "subnet-c"]
  client_security_group_ids = ["sg-fixture"]
  ami_id                    = "ami-0123456789abcdef0"
  dns_zone_name             = "fixture.internal"
  image_repository_name     = "logkeeper"
  image_digest              = "sha256:${sha256("logkeeper")}"
  client_names              = ["rtdb"]
  writer_names              = ["ingestor"]
  pki = {
    ca_arn            = "arn:aws:acm-pca:eu-north-1:123456789012:certificate-authority/b13da2b8-a89d-4637-8e3d-395479203d17"
    signing_algorithm = "SHA256WITHRSA"
    ca_certificate    = "public trust bundle fixture"
  }
}

override_data {
  target = data.aws_subnet.keeper["1"]
  values = {
    availability_zone       = "eu-north-1a"
    availability_zone_id    = "eun1-az1"
    vpc_id                  = "vpc-fixture"
    map_public_ip_on_launch = false
  }
}

override_data {
  target = data.aws_subnet.keeper["2"]
  values = {
    availability_zone       = "eu-north-1b"
    availability_zone_id    = "eun1-az2"
    vpc_id                  = "vpc-fixture"
    map_public_ip_on_launch = false
  }
}

override_data {
  target = data.aws_subnet.keeper["3"]
  values = {
    availability_zone       = "eu-north-1c"
    availability_zone_id    = "eun1-az3"
    vpc_id                  = "vpc-fixture"
    map_public_ip_on_launch = false
  }
}

run "three_private_endpoints" {
  command = plan

  override_resource {
    target          = aws_instance.keeper["1"]
    override_during = plan
    values          = { private_ip = "10.0.1.10" }
  }

  override_resource {
    target          = aws_iam_role.keeper["1"]
    override_during = plan
    values          = { arn = "arn:aws:iam::123456789012:role/fixture-keeper-1" }
  }

  override_resource {
    target          = aws_instance.keeper["2"]
    override_during = plan
    values          = { private_ip = "10.0.2.10" }
  }

  override_resource {
    target          = aws_iam_role.keeper["2"]
    override_during = plan
    values          = { arn = "arn:aws:iam::123456789012:role/fixture-keeper-2" }
  }

  override_resource {
    target          = aws_instance.keeper["3"]
    override_during = plan
    values          = { private_ip = "10.0.3.10" }
  }

  override_resource {
    target          = aws_iam_role.keeper["3"]
    override_during = plan
    values          = { arn = "arn:aws:iam::123456789012:role/fixture-keeper-3" }
  }

  override_resource {
    target          = aws_secretsmanager_secret.keeper["1"]
    override_during = plan
    values          = { arn = "arn:aws:secretsmanager:eu-north-1:123456789012:secret:logkeeper/fixture/keeper-1/key-asdfgh" }
  }

  override_resource {
    target          = aws_secretsmanager_secret.keeper["2"]
    override_during = plan
    values          = { arn = "arn:aws:secretsmanager:eu-north-1:123456789012:secret:logkeeper/fixture/keeper-2/key-asdfgh" }
  }

  override_resource {
    target          = aws_secretsmanager_secret.keeper["3"]
    override_during = plan
    values          = { arn = "arn:aws:secretsmanager:eu-north-1:123456789012:secret:logkeeper/fixture/keeper-3/key-asdfgh" }
  }

  override_resource {
    target          = aws_secretsmanager_secret.client["ingestor"]
    override_during = plan
    values          = { arn = "arn:aws:secretsmanager:eu-north-1:123456789012:secret:fixture-client-ingestor-asdfgh" }
  }

  override_resource {
    target          = aws_secretsmanager_secret.client["rtdb"]
    override_during = plan
    values          = { arn = "arn:aws:secretsmanager:eu-north-1:123456789012:secret:fixture-client-rtdb-asdfgh" }
  }

  assert {
    condition     = alltrue([for keeper in aws_instance.keeper : keeper.instance_type == "i8g.large"])
    error_message = "Every keeper must default to i8g.large Graviton."
  }

  override_resource {
    target          = aws_ssm_parameter.journal_url
    override_during = plan
    values          = { arn = "arn:aws:ssm:eu-north-1:123456789012:parameter/logkeeper/fixture/journal-url" }
  }

  override_resource {
    target          = aws_ssm_parameter.anchor
    override_during = plan
    values          = { arn = "arn:aws:ssm:eu-north-1:123456789012:parameter/logkeeper/fixture/anchor" }
  }

  assert {
    condition = (
      output.journal_init.keeper_endpoints == "logkeeper+tls://keeper-1.fixture.internal:5448,keeper-2.fixture.internal:5448,keeper-3.fixture.internal:5448" &&
      length(output.capacity_keepers) == 0 &&
      toset(keys(aws_instance.keeper)) == toset(["1", "2", "3"])
    )
    error_message = "The default plan only creates the three bootstrap endpoints, in subnet order."
  }

  assert {
    condition = (
      output.journal_url == null && output.anchor == null &&
      aws_ssm_parameter.journal_url.insecure_value == "uninitialized" &&
      aws_ssm_parameter.anchor.insecure_value == "uninitialized"
    )
    error_message = "The module publishes no journal URL or anchor before journal init names the keepers."
  }

  assert {
    condition = (
      output.journal_init.journal_url_parameter == "/logkeeper/fixture/journal-url" &&
      output.journal_init.anchor_parameter == "/logkeeper/fixture/anchor" &&
      output.journal_init.region == "eu-north-1" &&
      toset(jsondecode(aws_iam_policy.journal_initializer.policy).Statement[0].Resource) == toset([
        aws_ssm_parameter.journal_url.arn, aws_ssm_parameter.anchor.arn,
      ]) &&
      toset(jsondecode(aws_iam_policy.journal_initializer.policy).Statement[0].Action) == toset(["ssm:GetParameter", "ssm:PutParameter"])
    )
    error_message = "The initializer may read and write only the journal URL and anchor parameters."
  }

  assert {
    condition = alltrue([
      !aws_instance.keeper["1"].associate_public_ip_address,
      !aws_instance.keeper["2"].associate_public_ip_address,
      !aws_instance.keeper["3"].associate_public_ip_address,
      [aws_instance.keeper["1"].subnet_id, aws_instance.keeper["2"].subnet_id, aws_instance.keeper["3"].subnet_id] == var.private_subnet_ids,
      aws_route53_record.keeper["1"].records == toset([aws_instance.keeper["1"].private_ip]),
      aws_route53_record.keeper["2"].records == toset([aws_instance.keeper["2"].private_ip]),
      aws_route53_record.keeper["3"].records == toset([aws_instance.keeper["3"].private_ip]),
    ])
    error_message = "Each DNS record must address exactly its own private keeper."
  }

  assert {
    condition = alltrue([
      for slot, deployment in local.keeper_deployment :
      deployment.image == "123456789012.dkr.ecr.eu-north-1.amazonaws.com/logkeeper@${var.image_digest}" &&
      aws_instance.keeper[slot].tags.LogkeeperImage == deployment.image
    ])
    error_message = "Every keeper's launch configuration and LogkeeperImage tag must match the pinned cluster image."
  }

  assert {
    condition = alltrue([
      for keeper in aws_iam_role_policy.keeper :
      !strcontains(keeper.policy, "ssm:GetParameter")
    ])
    error_message = "Keeper roles must launch without reading an image from Parameter Store."
  }

  assert {
    condition = alltrue([
      for slot in [
        { policy = aws_secretsmanager_secret_policy.keeper["1"].policy, arn = aws_iam_role.keeper["1"].arn },
        { policy = aws_secretsmanager_secret_policy.keeper["2"].policy, arn = aws_iam_role.keeper["2"].arn },
        { policy = aws_secretsmanager_secret_policy.keeper["3"].policy, arn = aws_iam_role.keeper["3"].arn },
      ] :
      jsondecode(slot.policy).Statement[0].Effect == "Deny" &&
      contains(jsondecode(slot.policy).Statement[0].Action, "secretsmanager:GetSecretValue") &&
      jsondecode(slot.policy).Statement[0].Condition.ArnNotEquals["aws:PrincipalArn"] == slot.arn
    ])
    error_message = "A keeper secret's read exception must be restricted to its own slot role."
  }

  assert {
    condition = (
      local.client_uris == ["urn:logkeeper:client:rtdb"] &&
      local.writer_uris == ["urn:logkeeper:client:ingestor"] &&
      toset(keys(output.client_issuance.key_secrets)) == toset(["rtdb", "ingestor"])
    )
    error_message = "Readers and writers must keep distinct allowlists while both can receive credentials."
  }

  assert {
    condition = (
      output.ca_certificate == var.pki.ca_certificate &&
      output.client_issuance.key_secrets["rtdb"] == aws_secretsmanager_secret.client["rtdb"].arn &&
      endswith(output.client_issuance.template_arn, "/EndEntityClientAuthCertificate/V1") &&
      endswith(local.keeper_pki.template_arn, "/EndEntityServerAuthCertificate/V1") &&
      jsondecode(aws_secretsmanager_secret_policy.client["rtdb"].policy).Statement[0].Effect == "Deny" &&
      jsondecode(aws_secretsmanager_secret_policy.client["rtdb"].policy).Statement[0].Action == "secretsmanager:GetSecretValue" &&
      toset(jsondecode(aws_secretsmanager_secret_policy.client["rtdb"].policy).Statement[0].Condition.ArnNotEquals["aws:PrincipalArn"]) == toset([aws_iam_role.keeper["1"].arn, aws_iam_role.keeper["2"].arn, aws_iam_role.keeper["3"].arn]) &&
      !strcontains(aws_iam_policy.client_issuer.policy, "secretsmanager:GetSecretValue")
    )
    error_message = "Client issuance must use the client TLS template and handoff, with secret reads restricted to keeper roles."
  }
}

run "publication_repair_allows_only_keeper_peer_routes" {
  command = plan

  variables {
    publication_repair_enabled = true
  }

  assert {
    condition = (
      aws_vpc_security_group_ingress_rule.publication_peer[0].from_port == 5448 &&
      aws_vpc_security_group_ingress_rule.publication_peer[0].to_port == 5448 &&
      aws_vpc_security_group_ingress_rule.publication_peer[0].ip_protocol == "tcp" &&
      aws_vpc_security_group_egress_rule.publication_peer[0].from_port == 5448 &&
      aws_vpc_security_group_egress_rule.publication_peer[0].to_port == 5448 &&
      aws_vpc_security_group_egress_rule.publication_peer[0].ip_protocol == "tcp"
    )
    error_message = "Publication peer traffic must only admit the keeper TCP port."
  }
}

run "add_stable_capacity_slots" {
  command = plan

  variables {
    additional_keepers = { "4" = 2, "7" = 2, "9" = 1 }
  }

  override_resource {
    target          = aws_secretsmanager_secret.keeper["7"]
    override_during = plan
    values          = { arn = "arn:aws:secretsmanager:eu-north-1:123456789012:secret:logkeeper/fixture/keeper-7/key-asdfgh" }
  }

  assert {
    condition = (
      output.journal_init.keeper_endpoints == run.three_private_endpoints.journal_init.keeper_endpoints &&
      output.anchor == run.three_private_endpoints.anchor &&
      output.journal_url == run.three_private_endpoints.journal_url &&
      toset(keys(aws_instance.keeper)) == toset(["1", "2", "3", "4", "7", "9"]) &&
      toset(keys(output.capacity_keepers)) == toset(["4", "7", "9"])
    )
    error_message = "Adding sparse slot keys must preserve the bootstrap resources and discovery outputs."
  }

  assert {
    condition = (
      [for key in ["1", "2", "3", "4", "7", "9"] : aws_instance.keeper[key].subnet_id] == [
        "subnet-a", "subnet-b", "subnet-c", "subnet-b", "subnet-b", "subnet-a"
      ] &&
      output.capacity_keepers["7"] == {
        endpoint             = "keeper-7.fixture.internal:5448"
        zone                 = "eu-north-1b"
        availability_zone_id = "eun1-az2"
      } &&
      aws_route53_record.keeper["7"].name == "keeper-7.fixture.internal" &&
      local.keeper_deployment["7"].zone == local.keeper_deployment["2"].zone &&
      local.keeper_deployment["7"].image == local.keeper_deployment["2"].image &&
      local.keeper_deployment["7"].key_secret == aws_secretsmanager_secret.keeper["7"].arn &&
      aws_secretsmanager_secret.keeper["7"].name == "logkeeper/fixture/keeper-7/key" &&
      aws_iam_role.keeper["7"].name == "fixture-keeper-7"
    )
    error_message = "Capacity must share the selected bootstrap AZ and image while keeping its own endpoint, role, and key secret."
  }
}

run "bootstrap_key_cannot_be_reassigned_as_capacity" {
  command = plan

  variables {
    additional_keepers = { "1" = 2 }
  }

  expect_failures = [var.additional_keepers]
}

run "too_many_keepers_in_one_az_is_refused" {
  command = plan

  variables {
    additional_keepers = { "4" = 1, "5" = 1, "6" = 1 }
  }

  expect_failures = [var.additional_keepers]
}

run "x86_64_override_is_accepted" {
  command = plan

  variables {
    instance_type = "i4i.large"
  }

  override_data {
    target = data.aws_ec2_instance_type.keeper
    values = {
      supported_architectures = ["x86_64"]
      hypervisor              = "nitro"
      instance_disks          = [{ count = 1, size = 468, type = "ssd" }]
    }
  }

  override_data {
    target = data.aws_ami.keeper
    values = { architecture = "x86_64" }
  }

  assert {
    condition     = alltrue([for keeper in aws_instance.keeper : keeper.instance_type == "i4i.large"])
    error_message = "A matching x86_64 instance type override must be used for all keepers."
  }
}

run "mismatched_ami_is_refused" {
  command = plan

  override_data {
    target = data.aws_ami.keeper
    values = { architecture = "x86_64" }
  }

  expect_failures = [aws_instance.keeper]
}

run "unsupported_architecture_is_refused" {
  command = plan

  override_data {
    target = data.aws_ec2_instance_type.keeper
    values = {
      supported_architectures = ["arm64_mac"]
      hypervisor              = "nitro"
      instance_disks          = [{ count = 1, size = 468, type = "ssd" }]
    }
  }

  override_data {
    target = data.aws_ami.keeper
    values = { architecture = "arm64_mac" }
  }

  expect_failures = [aws_instance.keeper]
}

run "duplicate_az_is_refused" {
  command = plan

  override_data {
    target = data.aws_subnet.keeper["3"]
    values = {
      availability_zone       = "eu-north-1a"
      availability_zone_id    = "eun1-az1"
      vpc_id                  = "vpc-fixture"
      map_public_ip_on_launch = false
    }
  }

  expect_failures = [aws_security_group.keeper]
}

run "public_subnet_is_refused" {
  command = plan

  override_data {
    target = data.aws_subnet.keeper["3"]
    values = {
      availability_zone       = "eu-north-1c"
      availability_zone_id    = "eun1-az3"
      map_public_ip_on_launch = true
    }
  }

  expect_failures = [aws_security_group.keeper]
}

run "ebs_only_is_refused" {
  command = plan

  override_data {
    target = data.aws_ec2_instance_type.keeper
    values = {
      supported_architectures = ["arm64"]
      hypervisor              = "nitro"
      instance_disks          = []
    }
  }

  expect_failures = [aws_instance.keeper]
}

run "multiple_disks_are_refused" {
  command = plan

  override_data {
    target = data.aws_ec2_instance_type.keeper
    values = {
      supported_architectures = ["arm64"]
      hypervisor              = "nitro"
      instance_disks          = [{ count = 2, size = 3750, type = "ssd" }]
    }
  }

  expect_failures = [aws_instance.keeper]
}

run "hard_disk_is_refused" {
  command = plan

  override_data {
    target = data.aws_ec2_instance_type.keeper
    values = {
      supported_architectures = ["arm64"]
      hypervisor              = "nitro"
      instance_disks          = [{ count = 1, size = 468, type = "hdd" }]
    }
  }

  expect_failures = [aws_instance.keeper]
}

run "non_nitro_is_refused" {
  command = plan

  override_data {
    target = data.aws_ec2_instance_type.keeper
    values = {
      supported_architectures = ["arm64"]
      hypervisor              = "xen"
      instance_disks          = [{ count = 1, size = 468, type = "ssd" }]
    }
  }

  expect_failures = [aws_instance.keeper]
}

run "kernel_control_and_application_placement" {
  command = plan

  variables {
    kernel_control_streams = true
    additional_keepers     = { "4" = 1, "5" = 2, "6" = 3 }
  }

  assert {
    condition = (
      output.kernel_journal_init.keeper_endpoints == "logkeeper+tls://keeper-1.fixture.internal:5448,keeper-2.fixture.internal:5448,keeper-3.fixture.internal:5448,keeper-4.fixture.internal:5448,keeper-5.fixture.internal:5448" &&
      [for slot in ["1", "2", "3", "4", "5"] : aws_instance.keeper[slot].subnet_id] == ["subnet-a", "subnet-b", "subnet-c", "subnet-a", "subnet-b"] &&
      contains(keys(aws_instance.keeper), "6")
    )
    error_message = "The kernel initializer must use slots 1–5 in three AZs and leave slot 6 outside the bootstrap ensemble."
  }

  assert {
    condition = (
      output.kernel_stream_placement == {
        journal         = { members = 5, max_members_per_zone = 2 }
        rtdb_root       = { members = 5, max_members_per_zone = 2 }
        rtdb_activation = { members = 5, max_members_per_zone = 2 }
        application     = { members = 3, max_members_per_zone = 1 }
      }
    )
    error_message = "Every control stream needs five members and each application stream needs three."
  }
}

run "kernel_bootstrap_needs_five_slots" {
  command = plan

  variables {
    kernel_control_streams = true
  }

  expect_failures = [output.kernel_journal_init]
}

run "kernel_bootstrap_rejects_three_voters_in_one_zone" {
  command = plan

  variables {
    kernel_control_streams = true
    additional_keepers     = { "4" = 1, "5" = 1 }
  }

  expect_failures = [output.kernel_journal_init]
}
