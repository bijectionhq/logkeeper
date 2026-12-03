#!/usr/bin/env bash
# The pool manager's fleet program on AWS (src/stream/repair/fleet.rs):
#   fleet.sh inventory      print the pool's instances and per-zone capacity
#   fleet.sh wait SECONDS   return on a lifecycle notice or after SECONDS
#   fleet.sh act JSON       perform one idempotent action
# Configuration: LOGKEEPER_POOL_FLEET (JSON: region, queue_url, groups
# {zone: group}, service_id, journal, port, launch_hook, destroy_hook).
set -euo pipefail

fleet=${LOGKEEPER_POOL_FLEET:?}
region=$(jq -er '.region' <<< "$fleet")
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""

group_of_zone() {
    jq -er --arg zone "$1" '.groups[$zone]' <<< "$fleet"
}

group_of_instance() {
    aws autoscaling describe-auto-scaling-instances --instance-ids "$1" \
        --query 'AutoScalingInstances[0].AutoScalingGroupName' --output text
}

inventory() {
    local groups described ids details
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
    jq -n --argjson asg "$described" --argjson ec2 "$details" --argjson fleet "$fleet" '
        ($ec2.Reservations | map(.Instances[]) | map({key: .InstanceId, value: {
            address: (if .PrivateIpAddress then "\(.PrivateIpAddress):\($fleet.port)" else null end),
            keeper: ((.Tags // []) | map(select(.Key == "LogkeeperId")) | .[0].Value // null)
        }}) | from_entries) as $meta
        | ($fleet.groups | to_entries | map({key: .value, value: .key}) | from_entries) as $zone_of
        | {
            instances: [$asg.AutoScalingGroups[] | . as $g | .Instances[] | {
                id: .InstanceId,
                zone: $zone_of[$g.AutoScalingGroupName],
                address: $meta[.InstanceId].address,
                keeper: $meta[.InstanceId].keeper,
                lifecycle: .LifecycleState
            }],
            zones: ([$asg.AutoScalingGroups[] | {key: $zone_of[.AutoScalingGroupName], value: {
                desired: .DesiredCapacity,
                running: ([.Instances[] | select(.LifecycleState == "InService")] | length)
            }}] | from_entries)
        }'
}

wait_notice() {
    local seconds=$1 queue messages handle
    queue=$(jq -er '.queue_url' <<< "$fleet")
    (( seconds > 20 )) && seconds=20
    messages=$(aws sqs receive-message --queue-url "$queue" --wait-time-seconds "$seconds" \
        --max-number-of-messages 10 --output json || echo '{}')
    # Notices only wake the manager; it reads states from the groups.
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

act() {
    local action=$1 kind instance keeper address service port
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
            ;;
        complete_terminate)
            instance=$(jq -er '.instance' <<< "$action")
            complete_hook "$instance" "$(jq -er '.destroy_hook' <<< "$fleet")" CONTINUE
            ;;
        set_desired)
            aws autoscaling set-desired-capacity \
                --auto-scaling-group-name "$(group_of_zone "$(jq -er '.zone' <<< "$action")")" \
                --desired-capacity "$(jq -er '.desired' <<< "$action")" --honor-cooldown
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
