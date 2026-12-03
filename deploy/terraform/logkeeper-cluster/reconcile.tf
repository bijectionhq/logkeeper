# The journal's Logkeeper reconciler (`logkeeper reconcile`, SPEC §5.11,
# OD-SP10), one ECS service of `reconciler.replicas` tasks (2+ per cell, and
# 2+ in region scope for the anchor journal), with four classes:
#   roster   enrolls launching keepers, retires and drains leaving ones,
#            replaces lost ones, sets each zone's desired count, and
#            snapshots the journal's roster;
#   custody  steward claim(Custody) -> scope-preserving extend -> release on
#            every log that names a lost, retired or overloaded keeper;
#   deploy   pins one keeper at a time to the target binary; the keeper's
#            host restarts it in place;
#   drill    verifies sampled archive slices and runs seal-and-extend drills
#            on idle, released logs.
# Replicas run without election: every act is safe to duplicate (R9) and
# custody and drill work is partitioned by rank among the running tasks.
# Each task issues itself a `steward` certificate for this journal (OD-SP11).

locals {
  reconcile_service = "logkeeper-reconcile-${var.name}"
  reconcile_config = {
    journal            = var.journal.id
    certificate        = "/run/logkeeper/certificate.pem"
    private_key        = "/run/logkeeper/private-key.pem"
    discovery          = local.discovery_domain
    fleet              = "/usr/local/libexec/logkeeper/fleet.sh"
    voters             = local.placement.members
    silent_after_secs  = var.reconciler.silent_after_secs
    segments_high      = var.reconciler.segments_high
    segments_low       = var.reconciler.segments_low
    segments_target    = var.reconciler.segments_target
    min_per_zone       = var.keepers_per_zone.min
    max_per_zone       = var.keepers_per_zone.max
    snapshot_every     = var.reconciler.snapshot_every
    deploy_settle_secs = var.reconciler.deploy_settle_secs
    drill_period_secs  = var.reconciler.drill_period_secs
    drill_per_round    = var.reconciler.drill_per_round
    budgets = {
      roster  = { per_sec = var.reconciler.budgets.roster_per_sec, burst = var.reconciler.budgets.roster_burst }
      custody = { per_sec = var.reconciler.budgets.custody_per_sec, burst = var.reconciler.budgets.custody_burst }
      deploy  = { per_sec = var.reconciler.budgets.deploy_per_sec, burst = 1 }
      drill   = { per_sec = var.reconciler.budgets.drill_per_sec, burst = var.reconciler.budgets.drill_burst }
    }
    metrics_listen = "0.0.0.0:9548"
  }
  # What deploy/reconcile/fleet.sh needs to find this pool's machines, the
  # keeper binaries and the reconciler's own replicas.
  reconcile_fleet = {
    region           = local.region
    queue_url        = aws_sqs_queue.lifecycle.url
    groups           = { for zone, group in aws_autoscaling_group.keeper : zone => group.name }
    service_id       = aws_service_discovery_service.keeper.id
    journal          = var.journal.id
    port             = local.port
    launch_hook      = "logkeeper-launch"
    destroy_hook     = "logkeeper-terminate"
    target_parameter = aws_ssm_parameter.keeper_image.name
    pins_path        = local.pins_path
    ecs_cluster      = var.reconciler.cluster_arn
    ecs_service      = local.reconcile_service
  }
  reconcile_identity = {
    pki     = local.steward_pki
    cell    = var.cell
    pool    = local.keeper_pool
    journal = var.journal.id
  }
}

resource "aws_cloudwatch_log_group" "reconcile" {
  name              = "/logkeeper/${var.name}/reconcile"
  retention_in_days = 30
}

resource "aws_iam_role" "reconcile_task" {
  name = "${var.name}-reconcile"
  assume_role_policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Effect    = "Allow"
      Action    = "sts:AssumeRole"
      Principal = { Service = "ecs-tasks.amazonaws.com" }
    }]
  })
}

resource "aws_iam_role_policy" "reconcile_task" {
  name = "reconcile"
  role = aws_iam_role.reconcile_task.name
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [
      {
        # Only the steward template: the certificate's role comes from the
        # task role, never from a field the caller chose.
        Effect    = "Allow"
        Action    = "acm-pca:IssueCertificate"
        Resource  = var.pki.ca_arn
        Condition = { StringEquals = { "acm-pca:TemplateArn" = local.steward_pki.template_arn } }
      },
      {
        Effect   = "Allow"
        Action   = "acm-pca:GetCertificate"
        Resource = var.pki.ca_arn
      },
      {
        Effect   = "Allow"
        Action   = ["sqs:ReceiveMessage", "sqs:DeleteMessage", "sqs:GetQueueAttributes"]
        Resource = aws_sqs_queue.lifecycle.arn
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
        Effect = "Allow"
        Action = [
          "autoscaling:DescribeAutoScalingGroups", "autoscaling:DescribeAutoScalingInstances",
          "ec2:DescribeInstances",
        ]
        Resource = "*"
      },
      {
        Effect   = "Allow"
        Action   = ["servicediscovery:RegisterInstance", "servicediscovery:DeregisterInstance"]
        Resource = aws_service_discovery_service.keeper.arn
      },
      {
        # The journal's anchor locates its own log (roster records); the
        # target binary is the deploy class's goal.
        Effect   = "Allow"
        Action   = "ssm:GetParameter"
        Resource = [aws_ssm_parameter.anchor.arn, aws_ssm_parameter.keeper_image.arn]
      },
      {
        # Deploy class: one pin per keeper instance, removed with it.
        Effect   = "Allow"
        Action   = ["ssm:GetParametersByPath", "ssm:PutParameter", "ssm:DeleteParameter"]
        Resource = [local.pins_arn, "${local.pins_arn}/*"]
      },
      {
        # Partitioning: the running replicas of this service.
        Effect    = "Allow"
        Action    = "ecs:ListTasks"
        Resource  = "*"
        Condition = { ArnEquals = { "ecs:cluster" = var.reconciler.cluster_arn } }
      },
      {
        # Chain walks read hints and the root; the session reads archive
        # cuts; the drill class verifies sampled slices. Read-only.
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

resource "aws_iam_role" "reconcile_execution" {
  name               = "${var.name}-reconcile-execution"
  assume_role_policy = aws_iam_role.reconcile_task.assume_role_policy
}

resource "aws_iam_role_policy_attachment" "reconcile_execution" {
  role       = aws_iam_role.reconcile_execution.name
  policy_arn = "arn:${local.partition}:iam::aws:policy/service-role/AmazonECSTaskExecutionRolePolicy"
}

resource "aws_ecs_task_definition" "reconcile" {
  family                   = local.reconcile_service
  requires_compatibilities = ["FARGATE"]
  network_mode             = "awsvpc"
  cpu                      = var.reconciler.cpu
  memory                   = var.reconciler.memory
  task_role_arn            = aws_iam_role.reconcile_task.arn
  execution_role_arn       = aws_iam_role.reconcile_execution.arn

  container_definitions = jsonencode([{
    name      = "reconcile"
    image     = var.reconciler.image
    essential = true
    environment = [
      { name = "LOGKEEPER_RECONCILE_CONFIG", value = jsonencode(local.reconcile_config) },
      { name = "LOGKEEPER_RECONCILE_FLEET", value = jsonencode(local.reconcile_fleet) },
      { name = "LOGKEEPER_RECONCILE_IDENTITY", value = jsonencode(local.reconcile_identity) },
      { name = "LOGKEEPER_CA_PEM", value = var.pki.ca_certificate },
      { name = "LOGKEEPER_ANCHOR_PARAMETER", value = aws_ssm_parameter.anchor.name },
      { name = "LOGKEEPER_ARCHIVE_BUCKET", value = var.archive_bucket.name },
    ]
    portMappings = [{ containerPort = 9548, protocol = "tcp" }]
    logConfiguration = {
      logDriver = "awslogs"
      options = {
        awslogs-group         = aws_cloudwatch_log_group.reconcile.name
        awslogs-region        = local.region
        awslogs-stream-prefix = "reconcile"
      }
    }
  }])
}

resource "aws_ecs_service" "reconcile" {
  name            = local.reconcile_service
  cluster         = var.reconciler.cluster_arn
  task_definition = aws_ecs_task_definition.reconcile.arn
  desired_count   = var.reconciler.replicas
  launch_type     = "FARGATE"

  # Duplicates are safe (R9) and the service is never on a request path, so
  # a rolling replacement may overlap old and new tasks freely.
  deployment_minimum_healthy_percent = 50
  deployment_maximum_percent         = 200

  network_configuration {
    subnets          = var.reconciler.subnet_ids
    security_groups  = var.reconciler.security_group_ids
    assign_public_ip = false
  }
}
