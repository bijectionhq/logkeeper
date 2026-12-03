#!/usr/bin/env bash
# The reconciler's fleet program on AWS (src/stream/repair/fleet.rs):
#   fleet.sh inventory      print the pool's instances, per-zone capacity, the
#                           target and pinned keeper binaries, and the
#                           reconciler replicas
#   fleet.sh wait SECONDS   return on a lifecycle notice or after SECONDS
#   fleet.sh act JSON       perform one idempotent action
# Configuration: LOGKEEPER_RECONCILE_FLEET (JSON: region, queue_url, groups
# {zone: group}, service_id, journal, port, launch_hook, destroy_hook,
# target_parameter, pins_path, ecs_cluster, ecs_service).
set -euo pipefail

fleet=${LOGKEEPER_RECONCILE_FLEET:?}
region=$(jq -er '.region' <<< "$fleet")
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""

group_of_zone() {
    jq -er --arg zone "$1" '.groups[$zone]' <<< "$fleet"
}

group_of_instance() {
    aws autoscaling describe-auto-scaling-instances --instance-ids "$1" \
        --query 'AutoScalingInstances[0].AutoScalingGroupName' --output text
}

pin_name() {
    printf '%s/%s' "$(jq -er '.pins_path' <<< "$fleet")" "$1"
}

# Every pinned keeper binary, as {instance: image}.
pins() {
    aws ssm get-parameters-by-path --path "$(jq -er '.pins_path' <<< "$fleet")" --output json |
        jq '[.Parameters[] | {key: (.Name | split("/") | last), value: .Value}] | from_entries'
}

# The keeper binary the owner wants everywhere; null while unset.
target() {
    local value
    value=$(aws ssm get-parameter --name "$(jq -er '.target_parameter' <<< "$fleet")" \
        --query Parameter.Value --output text 2>/dev/null || true)
    if [[ -n $value && $value != None ]]; then
        jq -n --arg value "$value" '$value'
    else
        echo null
    fi
}

# This replica (its ECS task ARN), or null outside ECS.
me() {
    if [[ -n ${ECS_CONTAINER_METADATA_URI_V4:-} ]]; then
        curl -sf "$ECS_CONTAINER_METADATA_URI_V4/task" | jq '.TaskARN // null'
    else
        echo null
    fi
}

# The running replicas of this reconciler service. Work is partitioned by
# rank among them; a stale list only duplicates duplicate-safe acts.
reconcilers() {
    aws ecs list-tasks --cluster "$(jq -er '.ecs_cluster' <<< "$fleet")" \
        --service-name "$(jq -er '.ecs_service' <<< "$fleet")" --desired-status RUNNING \
        --output json | jq '.taskArns // []'
}

inventory() {
    local groups described ids details pinned wanted self replicas
    groups=$(jq -r '[.groups[]] | join(" ")' <<< "$fleet")
    # shellcheck disable=SC2086
    described=$(aws autoscaling describe-auto-scaling-groups --auto-scaling-group-names $groups --output json)
    ids=$(jq -r '[.AutoScalingGroups[].Instances[].InstanceId] | join(" ")' <<< "$described")
    if [[ -n $ids ]]; then
        # shellcheck disable=SC2086
        details=$(aws ec2 describe-instances --instance-ids $ids --output json)
    else
        details='{"Reservations":[]}'
    fi
    pinned=$(pins)
    wanted=$(target)
    self=$(me)
    replicas=$(reconcilers || echo '[]')
    jq -n --argjson asg "$described" --argjson ec2 "$details" --argjson fleet "$fleet" \
        --argjson pinned "$pinned" --argjson target "$wanted" --argjson me "$self" \
        --argjson reconcilers "$replicas" '
        def tag($tags; $key): ($tags // []) | map(select(.Key == $key)) | .[0].Value // null;
        ($ec2.Reservations | map(.Instances[]) | map({key: .InstanceId, value: {
            address: (if .PrivateIpAddress then "\(.PrivateIpAddress):\($fleet.port)" else null end),
            keeper: tag(.Tags; "LogkeeperId"),
            running: tag(.Tags; "LogkeeperRunning")
        }}) | from_entries) as $meta
        | ($fleet.groups | to_entries | map({key: .value, value: .key}) | from_entries) as $zone_of
        | {
            instances: [$asg.AutoScalingGroups[] | . as $g | .Instances[] | {
                id: .InstanceId,
                zone: $zone_of[$g.AutoScalingGroupName],
                address: $meta[.InstanceId].address,
                keeper: $meta[.InstanceId].keeper,
                lifecycle: .LifecycleState,
                pinned: ($pinned[.InstanceId] // null),
                running: $meta[.InstanceId].running
            }],
            zones: ([$asg.AutoScalingGroups[] | {key: $zone_of[.AutoScalingGroupName], value: {
                desired: .DesiredCapacity,
                running: ([.Instances[] | select(.LifecycleState == "InService")] | length)
            }}] | from_entries),
            target: $target,
            me: $me,
            reconcilers: $reconcilers
        }'
}

wait_notice() {
    local seconds=$1 queue messages handle
    queue=$(jq -er '.queue_url' <<< "$fleet")
    (( seconds > 20 )) && seconds=20
    messages=$(aws sqs receive-message --queue-url "$queue" --wait-time-seconds "$seconds" \
        --max-number-of-messages 10 --output json || echo '{}')
    # Notices only wake the reconciler; it reads states from the groups.
    for handle in $(jq -r '.Messages // [] | .[].ReceiptHandle' <<< "$messages"); do
        aws sqs delete-message --queue-url "$queue" --receipt-handle "$handle" || true
    done
}

complete_hook() {
    local instance=$1 hook=$2 result=$3 group
    group=$(group_of_instance "$instance")
    aws autoscaling complete-lifecycle-action --auto-scaling-group-name "$group" \
        --lifecycle-hook-name "$hook" --instance-id "$instance" --lifecycle-action-result "$result" ||
        true # a completed or expired hook is not an error
}

forget_pin() {
    aws ssm delete-parameter --name "$(pin_name "$1")" >/dev/null 2>&1 || true
}

act() {
    local action=$1 kind instance keeper address service port version
    kind=$(jq -er '.action' <<< "$action")
    service=$(jq -er '.service_id' <<< "$fleet")
    case "$kind" in
        register)
            keeper=$(jq -er '.keeper' <<< "$action")
            address=$(jq -er '.address' <<< "$action")
            port=${address##*:}
            aws servicediscovery register-instance --service-id "$service" --instance-id "$keeper" \
                --attributes "AWS_INSTANCE_IPV4=${address%:*},AWS_INSTANCE_PORT=$port" >/dev/null
            ;;
        deregister)
            keeper=$(jq -er '.keeper' <<< "$action")
            aws servicediscovery deregister-instance --service-id "$service" --instance-id "$keeper" >/dev/null ||
                true
            ;;
        complete_launch)
            instance=$(jq -er '.instance' <<< "$action")
            if [[ $(jq -er '.proceed' <<< "$action") == true ]]; then
                complete_hook "$instance" "$(jq -er '.launch_hook' <<< "$fleet")" CONTINUE
            else
                complete_hook "$instance" "$(jq -er '.launch_hook' <<< "$fleet")" ABANDON
            fi
            ;;
        heartbeat)
            instance=$(jq -er '.instance' <<< "$action")
            aws autoscaling record-lifecycle-action-heartbeat \
                --auto-scaling-group-name "$(group_of_instance "$instance")" \
                --lifecycle-hook-name "$(jq -er '.destroy_hook' <<< "$fleet")" --instance-id "$instance" || true
            ;;
        terminate)
            instance=$(jq -er '.instance' <<< "$action")
            aws autoscaling set-instance-protection --instance-ids "$instance" \
                --auto-scaling-group-name "$(group_of_instance "$instance")" --no-protected-from-scale-in
            if [[ $(jq -er '.replace' <<< "$action") == true ]]; then
                aws autoscaling terminate-instance-in-auto-scaling-group --instance-id "$instance" \
                    --no-should-decrement-desired-capacity >/dev/null
            else
                aws autoscaling terminate-instance-in-auto-scaling-group --instance-id "$instance" \
                    --should-decrement-desired-capacity >/dev/null
            fi
            forget_pin "$instance"
            ;;
        complete_terminate)
            instance=$(jq -er '.instance' <<< "$action")
            complete_hook "$instance" "$(jq -er '.destroy_hook' <<< "$fleet")" CONTINUE
            forget_pin "$instance"
            ;;
        set_desired)
            aws autoscaling set-desired-capacity \
                --auto-scaling-group-name "$(group_of_zone "$(jq -er '.zone' <<< "$action")")" \
                --desired-capacity "$(jq -er '.desired' <<< "$action")" --honor-cooldown
            ;;
        pin)
            # The keeper's host supervisor (logkeeper-pin.timer) restarts the
            # keeper in place on the pinned binary; instance-store data
            # survives a process restart.
            instance=$(jq -er '.instance' <<< "$action")
            version=$(jq -er '.version' <<< "$action")
            aws ssm put-parameter --name "$(pin_name "$instance")" --value "$version" \
                --type String --overwrite >/dev/null
            ;;
        *)
            echo "unknown fleet action $kind" >&2
            exit 2
            ;;
    esac
}

case "${1:-}" in
    inventory) inventory ;;
    wait) wait_notice "${2:?}" ;;
    act) act "${2:?}" ;;
    *)
        echo "Usage: $0 inventory | wait SECONDS | act JSON" >&2
        exit 2
        ;;
esac
