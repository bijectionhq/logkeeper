# The journal's pool manager and custodian (`logkeeper pool`, SPEC §5.6):
# enrolls launching keepers, retires and drains leaving ones, sweeps lost
# and overloaded keepers by extending their segments, and sets each zone's
# desired count. It holds a `pool` certificate for this journal, which it
# issues for itself at start.

locals {
  pool_config = {
    journal           = var.journal.id
    certificate       = "/run/logkeeper/certificate.pem"
    private_key       = "/run/logkeeper/private-key.pem"
    discovery         = local.discovery_domain
    fleet             = "/usr/local/libexec/logkeeper/fleet.sh"
    voters            = local.placement.members
    silent_after_secs = var.pool_manager.silent_after_secs
    segments_high     = var.pool_manager.segments_high
    segments_low      = var.pool_manager.segments_low
    segments_target   = var.pool_manager.segments_target
    min_per_zone      = var.keepers_per_zone.min
    max_per_zone      = var.keepers_per_zone.max
    extends_per_sec   = var.pool_manager.extends_per_sec
    metrics_listen    = "0.0.0.0:9548"
  }
  # What deploy/pool/fleet.sh needs to find this pool's machines.
  pool_fleet = {
    region       = local.region
    queue_url    = aws_sqs_queue.pool.url
    groups       = { for zone, group in aws_autoscaling_group.keeper : zone => group.name }
    service_id   = aws_service_discovery_service.keeper.id
    journal      = var.journal.id
    port         = local.port
    launch_hook  = "logkeeper-launch"
    destroy_hook = "logkeeper-terminate"
  }
  pool_identity = {
    pki     = local.pool_pki
    cell    = var.cell
    pool    = local.keeper_pool
    journal = var.journal.id
  }
}

resource "aws_cloudwatch_log_group" "pool" {
  name              = "/logkeeper/${var.name}/pool"
  retention_in_days = 30
}

resource "aws_iam_role" "pool_task" {
  name = "${var.name}-pool"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { Service = "ecs-tasks.amazonaws.com" }
    }]
  })
}

resource "aws_iam_role_policy" "pool_task" {
  name = "pool"
  role = aws_iam_role.pool_task.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        Effect    = "Allow"
        Action    = "acm-pca:IssueCertificate"
        Resource  = var.pki.ca_arn
        Condition = { StringEquals = { "acm-pca:TemplateArn" = local.pool_pki.template_arn } }
      },
      {
        Effect   = "Allow"
        Action   = "acm-pca:GetCertificate"
        Resource = var.pki.ca_arn
      },
      {
        Effect   = "Allow"
        Action   = ["sqs:ReceiveMessage", "sqs:DeleteMessage", "sqs:GetQueueAttributes"]
        Resource = aws_sqs_queue.pool.arn
      },
      {
        Effect = "Allow"
        Action = [
          "autoscaling:CompleteLifecycleAction",
          "autoscaling:RecordLifecycleActionHeartbeat",
          "autoscaling:SetInstanceProtection",
          "autoscaling:SetDesiredCapacity",
          "autoscaling:TerminateInstanceInAutoScalingGroup",
        ]
        Resource = [for group in aws_autoscaling_group.keeper : group.arn]
      },
      {
        Effect   = "Allow"
        Action   = ["autoscaling:DescribeAutoScalingGroups", "ec2:DescribeInstances"]
        Resource = "*"
      },
      {
        Effect   = "Allow"
        Action   = ["servicediscovery:RegisterInstance", "servicediscovery:DeregisterInstance"]
        Resource = aws_service_discovery_service.keeper.arn
      },
      {
        # The journal's anchor locates its own log (roster records).
        Effect   = "Allow"
        Action   = "ssm:GetParameter"
        Resource = aws_ssm_parameter.anchor.arn
      },
      {
        # Chain walks read hints and the root; the session reads archive cuts.
        Effect   = "Allow"
        Action   = "s3:GetObject"
        Resource = "${local.archive_arn}/archive/*"
      },
      {
        Effect   = "Allow"
        Action   = "s3:ListBucket"
        Resource = local.archive_arn
      },
      {
        # Cloud Map writes the records on the registrant's behalf.
        Effect = "Allow"
        Action = [
          "servicediscovery:GetOperation",
          "route53:ChangeResourceRecordSets", "route53:GetHostedZone",
          "route53:CreateHealthCheck", "route53:DeleteHealthCheck",
          "route53:GetHealthCheck", "route53:UpdateHealthCheck",
        ]
        Resource = "*"
      },
    ]
  })
}

resource "aws_iam_role" "pool_execution" {
  name = "${var.name}-pool-execution"
  assume_role_policy = aws_iam_role.pool_task.assume_role_policy
}

resource "aws_iam_role_policy_attachment" "pool_execution" {
  role       = aws_iam_role.pool_execution.name
  policy_arn = "arn:${local.partition}:iam::aws:policy/service-role/AmazonECSTaskExecutionRolePolicy"
}

resource "aws_ecs_task_definition" "pool" {
  family                   = "logkeeper-pool-${var.name}"
  requires_compatibilities = ["FARGATE"]
  network_mode             = "awsvpc"
  cpu                      = var.pool_manager.cpu
  memory                   = var.pool_manager.memory
  task_role_arn            = aws_iam_role.pool_task.arn
  execution_role_arn       = aws_iam_role.pool_execution.arn

  container_definitions = jsonencode([{
    name      = "pool"
    image     = var.pool_manager.image
    essential = true
    environment = [
      { name = "LOGKEEPER_POOL_CONFIG", value = jsonencode(local.pool_config) },
      { name = "LOGKEEPER_POOL_FLEET", value = jsonencode(local.pool_fleet) },
      { name = "LOGKEEPER_POOL_IDENTITY", value = jsonencode(local.pool_identity) },
      { name = "LOGKEEPER_CA_PEM", value = var.pki.ca_certificate },
      { name = "LOGKEEPER_ANCHOR_PARAMETER", value = aws_ssm_parameter.anchor.name },
      { name = "LOGKEEPER_ARCHIVE_BUCKET", value = var.archive_bucket.name },
    ]
    portMappings = [{ containerPort = 9548, protocol = "tcp" }]
    logConfiguration = {
      logDriver = "awslogs"
      options = {
        awslogs-group         = aws_cloudwatch_log_group.pool.name
        awslogs-region        = local.region
        awslogs-stream-prefix = "pool"
      }
    }
  }])
}

resource "aws_ecs_service" "pool" {
  name            = "logkeeper-pool-${var.name}"
  cluster         = var.pool_manager.cluster_arn
  task_definition = aws_ecs_task_definition.pool.arn
  desired_count   = 1
  launch_type     = "FARGATE"

  # Duplicates are safe (custody claims fence each other); a gap only
  # delays repair, so replace without overlap constraints.
  deployment_minimum_healthy_percent = 0
  deployment_maximum_percent         = 100

  network_configuration {
    subnets          = var.pool_manager.subnet_ids
    security_groups  = var.pool_manager.security_group_ids
    assign_public_ip = false
  }
}
