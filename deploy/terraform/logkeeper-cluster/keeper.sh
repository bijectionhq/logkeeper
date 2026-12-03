#!/usr/bin/env bash
# The keeper host's launcher (SPEC r4): mounts the instance store, mints or
# loads the keeper's identity, renews its certificate when due, writes the
# keeper config (`transport::Config`) and runs the keeper container.
set -euo pipefail
umask 077

fail() {
    echo "$*" >&2
    exit 1
}

mount_instance_store() {
    local destination=$1 devices device filesystem signatures stage_mount
    udevadm settle
    devices=$(lsblk --json --nodeps --paths --output NAME,TYPE,MODEL)
    device=$(jq -er '
        [.blockdevices[] | select(.type == "disk" and .model == "Amazon EC2 NVMe Instance Storage") | .name]
        | select(length == 1) | .[0]' <<< "$devices") ||
        fail "Expected exactly one EC2 NVMe instance-store disk"
    [[ $device =~ ^/dev/nvme[0-9]+n[0-9]+$ ]] || fail "Unexpected instance-store device: $device"

    mkdir -p "$destination"
    if ! findmnt --mountpoint "$destination" >/dev/null; then
        if findmnt --source "$device" >/dev/null; then
            fail "Instance store is mounted elsewhere: $device"
        fi
        [[ $(lsblk --noheadings --list --output TYPE "$device") == disk ]] ||
            fail "Instance store has a partition or dependent device: $device"
        filesystem=$(lsblk --noheadings --nodeps --output FSTYPE "$device")
        if [[ -z $filesystem ]]; then
            signatures=$(wipefs --noheadings --output TYPE "$device")
            [[ -z $signatures ]] || fail "Instance store has existing signatures: $device"
            mkfs.xfs -q -L logkeeper "$device"
        fi
        [[ $(blkid -p -s LABEL -o value "$device") == logkeeper ]] ||
            fail "Instance store is missing the logkeeper filesystem label: $device"
        mount -t xfs -o nodev,nosuid,noexec "$device" "$destination"
    fi
    stage_mount=$(findmnt --noheadings --output SOURCE,FSTYPE --mountpoint "$destination")
    [[ $stage_mount == "$device xfs" ]] || fail "Keeper data path is not the local XFS instance store"
}

mint_keeper_id() {
    cat /proc/sys/kernel/random/uuid
}

imds() {
    local token
    token=$(curl -sf -X PUT http://169.254.169.254/latest/api/token \
        -H 'X-aws-ec2-metadata-token-ttl-seconds: 60')
    curl -sf -H "X-aws-ec2-metadata-token: $token" "http://169.254.169.254/latest/meta-data/$1"
}

# Certificate SANs name the keeper, its cell and pool and its role, never a
# database (`transport::named`). The cell is the one the keeper advertises
# under.
keeper_sans() {
    local id=$1 deployment=$2 cell pool
    cell=$(jq -er '.cell' "$deployment")
    pool=$(jq -er '.pool' "$deployment")
    printf 'URI:urn:logkeeper:node:%s,URI:urn:logkeeper:cell:%s,URI:urn:logkeeper:pool:%s,URI:urn:logkeeper:role:keeper' \
        "$id" "$cell" "$pool"
}

# Whether `certificate` is past `percent` of its lifetime. A keeper reads its
# certificate only when it starts, so the host renews it at a start once two
# thirds of its lifetime have passed (the alert fires at the same point).
certificate_due() {
    local certificate=$1 percent=$2 start end now
    start=$(date -d "$(openssl x509 -in "$certificate" -noout -startdate | cut -d= -f2)" +%s)
    end=$(date -d "$(openssl x509 -in "$certificate" -noout -enddate | cut -d= -f2)" +%s)
    now=$(date +%s)
    (( (now - start) * 100 >= (end - start) * percent ))
}

# The keeper's CA-issued TLS identity is its only signing key: it serves and
# calls over mTLS with it and signs fence replies with it (there is no
# separate fence key). It lives only on the instance store: a lost disk is a
# new keeper with a new identity. Prints the keeper's UUID.
prepare_keeper() {
    local store=$1 runtime=$2 deployment=$3 ca=$4
    local state="$store/keeper" pending="$store/.pending" id uri pki existing sans

    pki=$(jq -ec '.pki' "$deployment")

    if [[ ! -e $state ]]; then
        # A pending directory has never served. Everything else must be accounted for.
        existing=$(find "$store" -mindepth 1 -maxdepth 1 ! -name .pending -print -quit)
        [[ -z $existing ]] ||
            fail "Instance store has data without a keeper identity"
        rm -rf "$pending"
        mkdir -p "$pending/data"
        id=$(mint_keeper_id)
        uri="urn:logkeeper:node:$id"
        sans=$(keeper_sans "$id" "$deployment")
        openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$pending/private-key.pem" 2>/dev/null
        pki_issue "$pki" "$runtime" "$pending/private-key.pem" "$id" "$sans" "$pending/certificate.pem" >&2
        pki_verify "$pending/certificate.pem" "$pending/private-key.pem" "$ca" any "$uri" >&2
        printf '%s\n' "$id" > "$pending/id"
        mv "$pending" "$state"
    else
        [[ -d $state/data ]] || fail "Keeper identity exists but its data directory is missing"
        [[ -f $state/private-key.pem ]] || fail "Keeper identity exists but its TLS key is missing"
        read -r id < "$state/id"
        [[ $id =~ ^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$ ]] ||
            fail "Invalid persisted keeper ID"
        uri="urn:logkeeper:node:$id"
        pki_verify "$state/certificate.pem" "$state/private-key.pem" "$ca" any "$uri" -no_check_time >&2
        if certificate_due "$state/certificate.pem" 66; then
            sans=$(keeper_sans "$id" "$deployment")
            pki_issue "$pki" "$runtime" "$state/private-key.pem" "$id" "$sans" "$runtime/renewed.pem" >&2
            pki_verify "$runtime/renewed.pem" "$state/private-key.pem" "$ca" any "$uri" >&2
            cp "$runtime/renewed.pem" "$state/certificate.pem.new"
            mv -f "$state/certificate.pem.new" "$state/certificate.pem"
            echo "Renewed the certificate of keeper $id" >&2
        fi
    fi
    cp "$state/certificate.pem" "$runtime/certificate.pem"
    cp "$state/private-key.pem" "$runtime/private-key.pem"
    cp "$ca" "$runtime/ca.pem"

    # Make the identity durable before serving it.
    sync -f "$store"
    printf '%s\n' "$id"
}

# The keeper's configuration (`transport::Config`, deny_unknown_fields) from
# the pool's deployment and this keeper's UUID, zone and address:
# - `data`: the WAL (`<data>/segments`) on the instance store;
# - its TLS identity, which also signs fence replies;
# - `hints`: its hint under `keeper/<cell>/` in the cell's registers bucket,
#   from which nodes choose segment members;
# - `quiet_ms` (the cell's writer silence `q`, equal to the nodes'),
#   `segment_expiry_secs` (at least 60 × q) and `capacity`.
render_config() {
    local deployment=$1 id=$2 zone=$3 address=$4
    jq -e --arg keeper "$id" --arg zone "$zone" --arg address "$address" '{
        keeper: $keeper,
        listen,
        metrics_listen,
        data: "/var/lib/logkeeper/data",
        zone: $zone,
        certificate: "/etc/logkeeper/certificate.pem",
        private_key: "/etc/logkeeper/private-key.pem",
        ca: "/etc/logkeeper/ca.pem",
        quiet_ms,
        capacity,
        segment_expiry_secs,
        hints: {
            cell,
            bucket: ("s3://" + .registers_bucket),
            advertise: $address,
            ttl_secs: .hint_ttl_secs
        }
    }' "$deployment"
}

ssm_value() {
    local value
    value=$(aws ssm get-parameter --name "$1" --query Parameter.Value --output text 2>/dev/null || true)
    [[ -n $value && $value != None ]] && printf '%s\n' "$value"
}

pull_image() {
    local deployment=$1 image=$2 scratch=$3 registry auth
    registry=$(jq -er '.registry' "$deployment")
    [[ ${image%%/*} == "$registry" && $image =~ @sha256:[0-9a-f]{64}$ ]] ||
        fail "Expected a digest-pinned image from $registry"
    if ! docker image inspect "$image" >/dev/null 2>&1; then
        auth=$(mktemp -d "$scratch/docker.XXXXXX")
        aws ecr get-login-password | docker --config "$auth" login --username AWS --password-stdin "$registry"
        docker --config "$auth" pull "$image"
        rm -rf "$auth"
    fi
}

start_keeper() {
    local store=/mnt/logkeeper runtime=/run/logkeeper deployment=/etc/logkeeper/deployment.json
    local region image id zone address instance
    # shellcheck source=deploy/terraform/logkeeper-cluster/pki.sh
    source /usr/local/lib/logkeeper/pki.sh

    region=$(jq -er '.region' "$deployment")
    export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""
    # The pool's target binary, read at every start: changing it restarts
    # nothing; an operator rolls the keepers one at a time (README).
    image=$(ssm_value "$(jq -er '.image_target' "$deployment")") || fail "No target keeper image"
    pull_image "$deployment" "$image" "$runtime"

    mount_instance_store "$store"
    id=$(prepare_keeper "$store" "$runtime" "$deployment" /etc/logkeeper/ca.pem)
    zone=$(imds placement/availability-zone)
    address="$(imds local-ipv4):$(jq -er '.port' "$deployment")"
    render_config "$deployment" "$id" "$zone" "$address" > "$runtime/keeper.json"

    # Operators find a keeper's UUID on its instance.
    instance=$(imds instance-id)
    aws ec2 create-tags --resources "$instance" \
        --tags "Key=LogkeeperId,Value=$id" "Key=LogkeeperRunning,Value=$image" >/dev/null
    echo "Keeper $id in $zone at $address on $image"

    chown 10001:10001 "$store/keeper/data"
    chgrp 10001 "$runtime" "$runtime/"{certificate.pem,private-key.pem,ca.pem,keeper.json}
    chmod 0750 "$runtime"
    chmod 0440 "$runtime/"{certificate.pem,private-key.pem,ca.pem,keeper.json}

    # Host networking: the keeper gets its S3 credentials from the
    # instance metadata service (whose hop limit stays 1) and listens on the
    # host's ports.
    exec docker run --rm --name logkeeper --pull never --read-only --cap-drop ALL \
        --security-opt no-new-privileges --network host \
        --mount "type=bind,source=$store/keeper/data,target=/var/lib/logkeeper" \
        --mount "type=bind,source=$runtime,target=/etc/logkeeper,readonly" \
        --env "AWS_REGION=$region" \
        "$image"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    case "${1:-}" in
        "") start_keeper ;;
        *) fail "Usage: $0" ;;
    esac
fi
