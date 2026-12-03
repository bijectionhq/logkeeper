#!/usr/bin/env bash
# Bootstrap a journal once, on the first keepers its groups launched:
# choose `voters` keepers laid out under the per-zone cap (1/1/1 for a data
# journal, 2/2/1 for the region anchor journal), register them in service
# discovery, run `logkeeper journal init` with a steward certificate for the
# journal, and publish the anchor. From then on the reconciler (`logkeeper
# reconcile`) enrolls, drains, replaces and rolls keepers on its own.
set -euo pipefail
umask 077

# shellcheck source=deploy/terraform/logkeeper-cluster/pki.sh
source "$(dirname "${BASH_SOURCE[0]}")/terraform/logkeeper-cluster/pki.sh"

if [[ $# != 3 ]]; then
    echo "Usage: $0 JOURNAL_INIT_JSON CA_PEM BOOTSTRAP_DIRECTORY" >&2
    exit 2
fi

init=$(cat -- "$1")
ca=$2
work=$3
logkeeper=${LOGKEEPER:-logkeeper}
region=$(jq -er '.region' <<< "$init")
journal=$(jq -er '.journal' <<< "$init")
voters=$(jq -er '.voters' <<< "$init")
cap=$(jq -er '.max_members_per_zone' <<< "$init")
port=$(jq -er '.port' <<< "$init")
service=$(jq -er '.service_id' <<< "$init")
anchor_parameter=$(jq -er '.anchor_parameter' <<< "$init")
anchor_set_parameter=$(jq -r '.anchor_set_parameter // empty' <<< "$init")
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""

current=$(aws ssm get-parameter --name "$anchor_parameter" --query Parameter.Value --output text)

if [[ ! -e $work ]]; then
    if [[ $current != uninitialized ]]; then
        echo "The journal already has a published anchor" >&2
        exit 1
    fi
    mkdir -- "$work"
    # The initializer acts as the journal's steward (OD-SP11): it may create
    # the journal's own log (Join) and claim its first Writer tenure, whose
    # writer scope is the steward's {cell, keeper pool}.
    id=$(cat /proc/sys/kernel/random/uuid 2>/dev/null || uuidgen | tr 'A-Z' 'a-z')
    sans=$(jq -er --arg id "$id" '.identity |
        "URI:urn:logkeeper:node:\($id),URI:urn:logkeeper:cell:\(.cell),URI:urn:logkeeper:pool:\(.pool),URI:urn:logkeeper:role:steward,URI:urn:logkeeper:journal:\(.journal)"' <<< "$init")
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$work/private-key.pem" 2>/dev/null
    pki_issue "$(jq -ec '.identity.pki' <<< "$init")" "$work" "$work/private-key.pem" "$id" "$sans" "$work/certificate.pem"
    pki_verify "$work/certificate.pem" "$work/private-key.pem" "$ca" sslclient "urn:logkeeper:node:$id"

    # Candidates: instances with a published identity, per zone, in a stable order.
    : > "$work/candidates"
    while IFS=$'\t' read -r zone group; do
        instances=$(aws autoscaling describe-auto-scaling-groups --auto-scaling-group-names "$group" \
            --query 'AutoScalingGroups[0].Instances[?LifecycleState==`InService` || LifecycleState==`Pending:Wait`].InstanceId' \
            --output text)
        [[ -n $instances ]] || continue
        # shellcheck disable=SC2086
        aws ec2 describe-instances --instance-ids $instances --output json |
            jq -r --arg zone "$zone" '.Reservations[].Instances[]
                | select(.PrivateIpAddress != null)
                | [$zone, .InstanceId, .PrivateIpAddress, ((.Tags // []) | map(select(.Key == "LogkeeperId")) | .[0].Value // "")]
                | select(.[3] != "") | @tsv' >> "$work/candidates"
    done < <(jq -r '.groups | to_entries[] | [.key, .value] | @tsv' <<< "$init")

    # Spread first, then stack, never more than `cap` per zone.
    LC_ALL=C sort -k1,1 -k2,2 "$work/candidates" | awk -F '\t' -v n="$voters" -v cap="$cap" '
        { zone[NR] = $1; line[NR] = $0; if (!($1 in seen)) { seen[$1] = 1; zones[++z] = $1 } }
        END {
            for (level = 1; level <= cap && picked < n; level++)
                for (i = 1; i <= z && picked < n; i++) {
                    for (j = 1; j <= NR; j++) if (zone[j] == zones[i] && !(j in used)) {
                        if (taken[zones[i]] >= level) break
                        used[j] = 1; taken[zones[i]]++; picked++; print line[j]; break
                    }
                }
        }' > "$work/chosen"
    if [[ $(wc -l < "$work/chosen") -ne $voters ]]; then
        rm -rf -- "$work"
        echo "Not enough keepers with published identities for $voters voters at most $cap per zone; retry once they boot" >&2
        exit 1
    fi
fi

[[ -s $work/chosen && -s $work/certificate.pem ]] || {
    echo "Incomplete bootstrap in $work" >&2
    exit 1
}

keepers=()
while IFS=$'\t' read -r _ _ address keeper; do
    aws servicediscovery register-instance --service-id "$service" --instance-id "$keeper" \
        --attributes "AWS_INSTANCE_IPV4=$address,AWS_INSTANCE_PORT=$port" >/dev/null
    keepers+=("$keeper@$address:$port")
done < "$work/chosen"

if [[ ! -s $work/anchor ]]; then
    "$logkeeper" journal init --journal "$journal" --voters "$voters" \
        --keepers "$(IFS=,; echo "${keepers[*]}")" \
        --certificate "$work/certificate.pem" --private-key "$work/private-key.pem" --ca "$ca" \
        --out "$work/anchor.new"
    mv -- "$work/anchor.new" "$work/anchor"
fi

anchor=$(base64 < "$work/anchor" | tr -d '\n')
if [[ $current != uninitialized && $current != "$anchor" ]]; then
    echo "The published anchor differs from $work/anchor" >&2
    exit 1
fi
if [[ -n $anchor_set_parameter ]]; then
    aws ssm put-parameter --name "$anchor_set_parameter" --value "$anchor" --overwrite >/dev/null
fi
# The journal anchor last: a published anchor means the bootstrap is complete.
if [[ $current == uninitialized ]]; then
    aws ssm put-parameter --name "$anchor_parameter" --value "$anchor" --overwrite >/dev/null
fi
echo "Initialized journal $journal on ${keepers[*]}"
echo "Run 'terraform apply -refresh-only' to publish the anchor output."
