data "aws_partition" "current" {}
data "aws_region" "current" {}
data "aws_caller_identity" "current" {}

data "aws_ec2_instance_type" "keeper" {
  instance_type = var.instance_type
}

data "aws_ami" "keeper" {
  include_deprecated = true

  filter {
    name   = "image-id"
    values = [var.ami_id]
  }
}

data "aws_subnet" "keeper" {
  for_each = toset(var.private_subnet_ids)
  id       = each.value
}

locals {
  # OD-SP4: data journals place 3 voters one per zone; the region anchor
  # journal places 5 voters as 2/2/1. A zone never holds more than n / 2.
  placement_profiles = {
    data   = { members = 3, max_members_per_zone = 1 }
    anchor = { members = 5, max_members_per_zone = 2 }
  }
  placement = local.placement_profiles[var.journal.kind]

  zones        = { for id, subnet in data.aws_subnet.keeper : subnet.availability_zone => id }
  port         = 5448
  partition    = data.aws_partition.current.partition
  region       = data.aws_region.current.region
  account      = data.aws_caller_identity.current.account_id
  registry     = "${local.account}.dkr.ecr.${local.region}.${data.aws_partition.current.dns_suffix}"
  repository   = "${local.registry}/${var.image_repository_name}"
  registry_arn = "arn:${local.partition}:ecr:${local.region}:${local.account}:repository/${var.image_repository_name}"
  keeper_image = "${local.repository}@${var.image_digest}"
  # Deploy class (SPEC §5.11 step 5): the owner's target binary, and one pin
  # per keeper instance that the reconciler sets one keeper at a time.
  pins_path = "/logkeeper/${local.region}/journals/${var.journal.id}/keepers"
  pins_arn  = "arn:${local.partition}:ssm:${local.region}:${local.account}:parameter${local.pins_path}"
  # Keepers resolve as <keeper uuid>.<journal>.<namespace>.
  discovery_domain = "${var.journal.id}.${var.discovery.namespace_name}"
  keeper_pool      = "keepers"
}

resource "aws_security_group" "keeper" {
  name        = "${var.name}-keepers"
  description = "Logkeeper mTLS"
  vpc_id      = var.vpc_id

  lifecycle {
    precondition {
      condition = alltrue([
        for subnet in data.aws_subnet.keeper : subnet.vpc_id == var.vpc_id && !subnet.map_public_ip_on_launch
      ])
      error_message = "Every keeper subnet must be private and in the supplied VPC."
    }
    precondition {
      condition     = length(distinct([for subnet in data.aws_subnet.keeper : subnet.availability_zone_id])) == length(var.private_subnet_ids)
      error_message = "Supply one subnet per availability zone."
    }
    precondition {
      # The anchor journal's 2/2/1 needs three zones of at least the cap;
      # every journal needs a replacement beyond the cap in each zone.
      condition     = var.keepers_per_zone.min > local.placement.max_members_per_zone
      error_message = "keepers_per_zone.min must exceed the journal's per-zone cap."
    }
  }
}

resource "aws_vpc_security_group_ingress_rule" "client" {
  for_each                     = var.client_security_group_ids
  security_group_id            = aws_security_group.keeper.id
  referenced_security_group_id = each.key
  ip_protocol                  = "tcp"
  from_port                    = local.port
  to_port                      = local.port
}

# Keepers call each other: archive confirmation and chain observation of
# successors (Keeper role).
resource "aws_vpc_security_group_ingress_rule" "peer" {
  security_group_id            = aws_security_group.keeper.id
  referenced_security_group_id = aws_security_group.keeper.id
  ip_protocol                  = "tcp"
  from_port                    = local.port
  to_port                      = local.port
}

resource "aws_vpc_security_group_egress_rule" "peer" {
  security_group_id            = aws_security_group.keeper.id
  referenced_security_group_id = aws_security_group.keeper.id
  ip_protocol                  = "tcp"
  from_port                    = local.port
  to_port                      = local.port
}

resource "aws_vpc_security_group_egress_rule" "https" {
  security_group_id = aws_security_group.keeper.id
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
}

# The keeper binary the owner wants on every keeper of the pool. Changing
# `image_digest` changes only this parameter: the launch template stays the
# same, no instance is replaced, and the reconciler's deploy class rolls the
# keepers in place one at a time (instance-store data survives a process
# restart). New instances boot on the target.
resource "aws_ssm_parameter" "keeper_image" {
  name           = "/logkeeper/${local.region}/journals/${var.journal.id}/keeper-image"
  description    = "The digest-pinned keeper image every keeper of the pool converges to"
  type           = "String"
  insecure_value = local.keeper_image
}

locals {
  # Common to every keeper of the pool. The keeper's identity, zone and
  # address come from its own disk and instance metadata; its binary from
  # its pin, else the target.
  keeper_deployment = {
    region         = local.region
    registry       = local.registry
    image_target   = aws_ssm_parameter.keeper_image.name
    pins_path      = local.pins_path
    pki            = local.keeper_pki
    listen         = "0.0.0.0:${local.port}"
    journal        = var.journal.id
    cell           = var.cell
    pool           = local.keeper_pool
    archive_bucket = var.archive_bucket.name
    discovery      = local.discovery_domain
    limits         = var.limits
    key_home       = var.key_home
  }
}

resource "aws_launch_template" "keeper" {
  name_prefix             = "${var.name}-keeper-"
  image_id                = var.ami_id
  instance_type           = var.instance_type
  vpc_security_group_ids  = [aws_security_group.keeper.id]
  disable_api_stop        = true
  disable_api_termination = true
  # A stopped keeper never resumes: its successor is a new identity.
  instance_initiated_shutdown_behavior = "terminate"
  update_default_version               = true

  iam_instance_profile {
    arn = aws_iam_instance_profile.keeper.arn
  }

  metadata_options {
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
    instance_metadata_tags      = "enabled"
  }

  block_device_mappings {
    device_name = data.aws_ami.keeper.root_device_name
    ebs {
      encrypted = true
    }
  }

  # Cloud-init files contain deployment data and public trust material.
  user_data = base64gzip("#cloud-config\n${yamlencode({
    packages = ["awscli2", "docker", "jq", "openssl", "xfsprogs"]
    write_files = [
      { path = "/etc/logkeeper/ca.pem", permissions = "0644", content = var.pki.ca_certificate },
      { path = "/etc/logkeeper/deployment.json", permissions = "0600", content = jsonencode(local.keeper_deployment) },
      { path = "/usr/local/lib/logkeeper/pki.sh", permissions = "0644", content = file("${path.module}/pki.sh") },
      { path = "/usr/local/sbin/logkeeper-keeper", permissions = "0755", content = file("${path.module}/keeper.sh") },
      { path = "/etc/systemd/system/logkeeper.service", permissions = "0644", content = file("${path.module}/logkeeper.service") },
      { path = "/etc/systemd/system/logkeeper-pin.service", permissions = "0644", content = file("${path.module}/logkeeper-pin.service") },
      { path = "/etc/systemd/system/logkeeper-pin.timer", permissions = "0644", content = file("${path.module}/logkeeper-pin.timer") },
    ]
    runcmd = [
      ["systemctl", "daemon-reload"],
      ["systemctl", "enable", "--now", "logkeeper.service"],
      ["systemctl", "enable", "--now", "logkeeper-pin.timer"],
    ]
  })}")

  tag_specifications {
    resource_type = "instance"
    # The running binary is the `LogkeeperRunning` tag the host sets, not a
    # launch-template value: a deploy never changes the template.
    tags = {
      Name             = "${var.name}-keeper"
      LogkeeperJournal = var.journal.id
    }
  }

  lifecycle {
    precondition {
      condition = (
        contains(["arm64", "x86_64"], data.aws_ami.keeper.architecture) &&
        contains(data.aws_ec2_instance_type.keeper.supported_architectures, data.aws_ami.keeper.architecture)
      )
      error_message = "The keeper AMI must use arm64 or x86_64 and match the instance type."
    }
    precondition {
      # Nitro exposes instance store as NVMe. instance_disks excludes EBS.
      condition = (
        data.aws_ec2_instance_type.keeper.hypervisor == "nitro" &&
        length(data.aws_ec2_instance_type.keeper.instance_disks) == 1 &&
        alltrue([for disk in data.aws_ec2_instance_type.keeper.instance_disks : disk.count == 1 && disk.type == "ssd"])
      )
      error_message = "Keepers require Nitro instances with a single local NVMe SSD."
    }
  }
}

# One group per zone. Every keeper is protected from scale-in: only the
# reconciler's roster class terminates a keeper, and only once it is drained
# (or lost). It is the only decider of the keeper count (R8).
resource "aws_autoscaling_group" "keeper" {
  for_each                         = local.zones
  name                             = "${var.name}-keepers-${each.key}"
  vpc_zone_identifier              = [each.value]
  min_size                         = var.keepers_per_zone.min
  max_size                         = var.keepers_per_zone.max
  desired_capacity                 = var.keepers_per_zone.min
  health_check_type                = "EC2"
  protect_from_scale_in            = true
  suspended_processes              = ["AZRebalance"]
  wait_for_capacity_timeout        = "0"
  default_instance_warmup          = 0
  capacity_rebalance               = false
  termination_policies             = ["Default"]
  max_instance_lifetime            = 0
  ignore_failed_scaling_activities = true

  launch_template {
    id      = aws_launch_template.keeper.id
    version = "$Latest"
  }

  initial_lifecycle_hook {
    name                    = "logkeeper-launch"
    lifecycle_transition    = "autoscaling:EC2_INSTANCE_LAUNCHING"
    default_result          = "ABANDON"
    heartbeat_timeout       = 1800
    notification_target_arn = aws_sqs_queue.lifecycle.arn
    role_arn                = aws_iam_role.lifecycle.arn
  }

  initial_lifecycle_hook {
    name                    = "logkeeper-terminate"
    lifecycle_transition    = "autoscaling:EC2_INSTANCE_TERMINATING"
    default_result          = "CONTINUE"
    heartbeat_timeout       = 1800
    notification_target_arn = aws_sqs_queue.lifecycle.arn
    role_arn                = aws_iam_role.lifecycle.arn
  }

  tag {
    key                 = "LogkeeperZone"
    value               = each.key
    propagate_at_launch = true
  }

  lifecycle {
    # The reconciler's roster class owns the desired count.
    ignore_changes = [desired_capacity]
  }
}

# Lifecycle notices wake the reconciler; it reads instance states from the
# groups themselves, so a lost notice costs one tick.
resource "aws_sqs_queue" "lifecycle" {
  name                       = "logkeeper-lifecycle-${var.name}"
  message_retention_seconds  = 86400
  visibility_timeout_seconds = 30
  receive_wait_time_seconds  = 20
  sqs_managed_sse_enabled    = true
}

resource "aws_iam_role" "lifecycle" {
  name = "${var.name}-keeper-lifecycle"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { Service = "autoscaling.amazonaws.com" }
    }]
  })
}

resource "aws_iam_role_policy" "lifecycle" {
  name = "notify"
  role = aws_iam_role.lifecycle.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect   = "Allow"
      Action   = ["sqs:SendMessage", "sqs:GetQueueUrl"]
      Resource = aws_sqs_queue.lifecycle.arn
    }]
  })
}

# Service discovery: the reconciler's roster class registers each keeper's
# address under its UUID. A record is a hint and confers no vote.
resource "aws_service_discovery_service" "keeper" {
  name = var.journal.id

  dns_config {
    namespace_id   = var.discovery.namespace_id
    routing_policy = "MULTIVALUE"

    dns_records {
      type = "A"
      ttl  = 10
    }

    dns_records {
      type = "SRV"
      ttl  = 10
    }
  }
}
