# One cell's keepers (IDEAL §0): one Auto Scaling group per availability zone
# over at least three zones, keepers on EC2 NVMe instance store. There is no
# roster or reconciler: each keeper advertises itself under `hint/<cell>/`
# in the cell's registers bucket, and nodes choose a segment's members from
# those hints, one keeper per zone. Keepers store ciphertext only and need no
# key-home or KMS access.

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
  zones        = { for id, subnet in data.aws_subnet.keeper : subnet.availability_zone => id }
  port         = 5448
  metrics_port = 9448
  partition    = data.aws_partition.current.partition
  region       = data.aws_region.current.region
  account      = data.aws_caller_identity.current.account_id
  registry     = "${local.account}.dkr.ecr.${local.region}.${data.aws_partition.current.dns_suffix}"
  repository   = "${local.registry}/${var.image_repository_name}"
  registry_arn = "arn:${local.partition}:ecr:${local.region}:${local.account}:repository/${var.image_repository_name}"
  keeper_image = "${local.repository}@${var.image_digest}"
  # The keepers' certificate pool: the reserved pool `keepers` is what makes
  # a certificate a keeper's (IDEAL L7). Keepers serve every database pool of
  # their cell; no database lives in `keepers`.
  keeper_pool = "keepers"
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
      condition     = var.create_registers == (var.registers_bucket_name == null)
      error_message = "Either create the registers bucket (create_registers) or name RTDB's (registers_bucket_name), not both."
    }
    precondition {
      condition     = var.create_registers || length(var.node_pools) == 0
      error_message = "node_pools creates node roles only with create_registers; RTDB's module owns them otherwise."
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

resource "aws_vpc_security_group_ingress_rule" "metrics" {
  for_each                     = var.metrics_security_group_ids
  security_group_id            = aws_security_group.keeper.id
  referenced_security_group_id = each.key
  ip_protocol                  = "tcp"
  from_port                    = local.metrics_port
  to_port                      = local.metrics_port
}

# S3 (registers bucket hints), ACM PCA, ECR and SSM over HTTPS (or their VPC endpoints).
resource "aws_vpc_security_group_egress_rule" "https" {
  security_group_id = aws_security_group.keeper.id
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "tcp"
  from_port         = 443
  to_port           = 443
}

# The keeper binary of the pool. Changing `image_digest` changes only this
# parameter: the launch template stays the same, no instance is replaced
# and no keeper restarts. Each keeper runs the target from its next start;
# an operator restarts them one at a time (README).
resource "aws_ssm_parameter" "keeper_image" {
  name           = "/logkeeper/${local.region}/${var.name}/keeper-image"
  description    = "The digest-pinned keeper image keepers of ${var.name} start"
  type           = "String"
  insecure_value = local.keeper_image
}

locals {
  # Common to every keeper of the pool, the input of keeper.sh's
  # `render_config` (deploy/tests/keeper-deployment.json is an example). The
  # keeper's UUID, zone and address come from its own disk and instance
  # metadata.
  keeper_deployment = {
    region              = local.region
    registry            = local.registry
    image_target        = aws_ssm_parameter.keeper_image.name
    pki                 = local.keeper_pki
    port                = local.port
    listen              = "0.0.0.0:${local.port}"
    metrics_listen      = "127.0.0.1:${local.metrics_port}"
    cell                = var.cell
    pool                = local.keeper_pool
    registers_bucket    = local.registers_bucket_name
    advance_directory   = var.advance_directory
    quiet_ms            = var.timings.quiet_ms
    segment_expiry_secs = var.timings.segment_expiry_secs
    hint_ttl_secs       = var.timings.hint_ttl_secs
    capacity            = var.timings.capacity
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
      # Renews the keeper's certificate while it runs (SPEC §7.3).
      { path = "/etc/systemd/system/logkeeper-renew.service", permissions = "0644", content = file("${path.module}/logkeeper-renew.service") },
    ]
    runcmd = [
      ["systemctl", "daemon-reload"],
      ["systemctl", "enable", "--now", "logkeeper.service", "logkeeper-renew.service"],
    ]
  })}")

  tag_specifications {
    resource_type = "instance"
    # The host adds `LogkeeperId` (the keeper's UUID) and `LogkeeperRunning`
    # (the image it started).
    tags = {
      Name          = "${var.name}-keeper"
      LogkeeperPool = var.name
      LogkeeperCell = var.cell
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

# One group per zone, of a fixed size. A failed instance is replaced by a
# new keeper; every keeper is protected from scale-in, so a smaller size
# terminates nothing until an operator chooses which keeper goes.
resource "aws_autoscaling_group" "keeper" {
  for_each                         = local.zones
  name                             = "${var.name}-keepers-${each.key}"
  vpc_zone_identifier              = [each.value]
  min_size                         = var.keepers_per_zone
  max_size                         = var.keepers_per_zone
  desired_capacity                 = var.keepers_per_zone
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

  tag {
    key                 = "LogkeeperZone"
    value               = each.key
    propagate_at_launch = true
  }
}
