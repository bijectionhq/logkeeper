#!/usr/bin/env bash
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
    [[ $stage_mount == "$device xfs" ]] || fail "Journal path is not the local XFS instance store"
}

mint_keeper_id() {
    cat /proc/sys/kernel/random/uuid
}

# The keeper's Ed25519 history key signs its committed heads. It lives only
# beside the journal: a lost disk means a new keeper identity and a new key.
mint_history_key() {
    openssl genpkey -algorithm ed25519 -outform DER -out "$1"
}

imds() {
    local token
    token=$(curl -sf -X PUT http://169.254.169.254/latest/api/token \
        -H 'X-aws-ec2-metadata-token-ttl-seconds: 60')
    curl -sf -H "X-aws-ec2-metadata-token: $token" "http://169.254.169.254/latest/meta-data/$1"
}

# Certificate SANs name the node, its cell and pool and its role, never a
# database (docs/endgame/IMPLEMENTATION.md §2.5).
keeper_sans() {
    local id=$1 deployment=$2 cell pool discovery
    cell=$(jq -er '.cell' "$deployment")
    pool=$(jq -er '.pool' "$deployment")
    discovery=$(jq -er '.discovery' "$deployment")
    printf 'URI:urn:logkeeper:node:%s,URI:urn:logkeeper:cell:%s,URI:urn:logkeeper:pool:%s,URI:urn:logkeeper:role:keeper,DNS:%s.%s' \
        "$id" "$cell" "$pool" "$id" "$discovery"
}

# The identity, TLS key and history key live only on the instance store. A
# lost disk is a new keeper: a new identity, enrolled by the pool manager.
prepare_keeper() {
    local store=$1 runtime=$2 deployment=$3 ca=$4
    local state="$store/keeper" pending="$store/.pending" id uri pki existing sans instance zone
    local certificate="$runtime/certificate.pem" key="$runtime/private-key.pem"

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
        pki_issue "$pki" "$runtime" "$pending/private-key.pem" "$id" "$sans" "$pending/certificate.pem"
        pki_verify "$pending/certificate.pem" "$pending/private-key.pem" "$ca" any "$uri"
        mint_history_key "$pending/history-0000.pk8"
        printf '%s\n' "$id" > "$pending/id"
        mv "$pending" "$state"
    else
        [[ -d $state/data ]] || fail "Keeper identity exists but the journal directory is missing"
        [[ -f $state/history-0000.pk8 ]] || fail "Keeper identity exists but its history key is missing"
        [[ -f $state/private-key.pem ]] || fail "Keeper identity exists but its TLS key is missing"
        read -r id < "$state/id"
        [[ $id =~ ^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$ ]] ||
            fail "Invalid persisted keeper ID"
        uri="urn:logkeeper:node:$id"
        pki_verify "$state/certificate.pem" "$state/private-key.pem" "$ca" any "$uri" -no_check_time
        if ! openssl x509 -in "$state/certificate.pem" -noout -checkend 2592000 >/dev/null; then
            sans=$(keeper_sans "$id" "$deployment")
            pki_issue "$pki" "$runtime" "$state/private-key.pem" "$id" "$sans" "$runtime/renewed.pem"
            pki_verify "$runtime/renewed.pem" "$state/private-key.pem" "$ca" any "$uri"
            cp "$runtime/renewed.pem" "$state/certificate.pem.new"
            mv -f "$state/certificate.pem.new" "$state/certificate.pem"
        fi
    fi
    cp "$state/certificate.pem" "$certificate"
    cp "$state/private-key.pem" "$key"

    # Make the identity durable before publishing or serving it.
    sync -f "$store"
    # Publish the identity on the instance; the pool manager reads it, checks
    # possession of the keys and enrolls the keeper.
    instance=$(imds instance-id)
    zone=$(imds placement/availability-zone)
    aws ec2 create-tags --resources "$instance" --tags "Key=LogkeeperId,Value=$id" >/dev/null

    cp "$ca" "$runtime/ca.pem"
    # Every history key a chain may still name, oldest first; rotation adds the next.
    local keys=() history
    for history in "$state"/history-*.pk8; do
        cp "$history" "$runtime/${history##*/}"
        keys+=("/etc/logkeeper/${history##*/}")
    done
    # The keeper's configuration (`transport::Config`, deny_unknown_fields).
    # Its store identity and WAL live on the instance store mount.
    jq --arg keeper "$id" --arg zone "$zone" '{
        keeper: $keeper, listen, zone: $zone, journal,
        identity: "/var/lib/logkeeper/identity", data: "/var/lib/logkeeper/data",
        certificate: "/etc/logkeeper/certificate.pem",
        private_key: "/etc/logkeeper/private-key.pem",
        ca: "/etc/logkeeper/ca.pem",
        history_keys: $ARGS.positional,
        archive: {bucket: .archive_bucket}
    } + (if .metrics_listen then {metrics_listen} else {} end)' "$deployment" --args "${keys[@]}" > "$runtime/keeper.json"
    echo "Keeper $id in $zone"
}

start_keeper() {
    local store=/mnt/logkeeper runtime=/run/logkeeper deployment=/etc/logkeeper/deployment.json
    local region registry image auth discovery
    # shellcheck source=deploy/terraform/logkeeper-cluster/pki.sh
    source /usr/local/lib/logkeeper/pki.sh

    region=$(jq -er '.region' "$deployment")
    export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""
    registry=$(jq -er '.registry' "$deployment")
    image=$(jq -er '.image' "$deployment")
    [[ ${image%%/*} == "$registry" && $image =~ @sha256:[0-9a-f]{64}$ ]] ||
        fail "Expected a digest-pinned image from $registry"

    if ! docker image inspect "$image" >/dev/null 2>&1; then
        auth=$(mktemp -d "$runtime/docker.XXXXXX")
        aws ecr get-login-password | docker --config "$auth" login --username AWS --password-stdin "$registry"
        docker --config "$auth" pull "$image"
        rm -rf "$auth"
    fi

    mount_instance_store "$store"
    prepare_keeper "$store" "$runtime" "$deployment" /etc/logkeeper/ca.pem
    discovery=$(jq -er '.discovery' "$deployment")
    mkdir -p "$store/keeper/data/identity" "$store/keeper/data/data"
    chown 10001:10001 "$store/keeper/data" "$store/keeper/data/identity" "$store/keeper/data/data"
    chgrp 10001 "$runtime" "$runtime/"{certificate.pem,private-key.pem,ca.pem,keeper.json} "$runtime"/history-*.pk8
    chmod 0750 "$runtime"
    chmod 0440 "$runtime/"{certificate.pem,private-key.pem,ca.pem,keeper.json} "$runtime"/history-*.pk8

    exec docker run --rm --name logkeeper --pull never --read-only --cap-drop ALL \
        --security-opt no-new-privileges --publish 5448:5448 \
        --mount "type=bind,source=$store/keeper/data,target=/var/lib/logkeeper" \
        --mount "type=bind,source=$runtime,target=/etc/logkeeper,readonly" \
        --env "AWS_REGION=$region" --env "LOGKEEPER_DISCOVERY=$discovery" \
        "$image"
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    start_keeper
fi
