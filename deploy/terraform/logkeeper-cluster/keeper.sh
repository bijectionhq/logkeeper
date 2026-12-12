#!/usr/bin/env bash
# The keeper host's launcher (SPEC r4): mounts the instance store, mints or
# loads the keeper's identity, writes the keeper config (`transport::Config`)
# and runs the keeper container. `logkeeper-keeper renew` is the host's
# certificate renewer (SPEC §7.3), run by logkeeper-renew.service.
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

# Certificate SANs name {cell, pool, node} and nothing else, never a role or
# a database (`transport::named`, IDEAL L7). Keepers are the reserved pool
# `keepers`; the cell is the one the keeper advertises under.
keeper_sans() {
    local id=$1 deployment=$2 cell
    cell=$(jq -er '.cell' "$deployment")
    printf 'URI:urn:logkeeper:node:%s,URI:urn:logkeeper:cell:%s,URI:urn:logkeeper:pool:keepers' \
        "$id" "$cell"
}

# Renewal while the keeper runs (SPEC §7.3). The cell CA issues certificates
# of at most 7 days. The host renews; the keeper hot-reloads the files and
# never presents or signs with a certificate outside its validity window.

# `certificate`'s notBefore and notAfter, in Unix seconds (GNU date).
certificate_window() {
    local certificate=$1 start end
    start=$(date -d "$(openssl x509 -in "$certificate" -noout -startdate | cut -d= -f2)" +%s)
    end=$(date -d "$(openssl x509 -in "$certificate" -noout -enddate | cut -d= -f2)" +%s)
    printf '%s %s\n' "$start" "$end"
}

# When `certificate` is renewed, in Unix seconds: two thirds of its lifetime
# (`RENEW_AT`), plus up to a twelfth (`RENEW_JITTER`). The draw is seeded by
# the certificate's own bytes, so it does not move when the renewer restarts,
# and differs between keepers. That puts it between 2/3 and 3/4, before the
# keeper reports `Expiring` at 5/6.
renewal_point() {
    local certificate=$1 window start end lifetime seed
    window=$(certificate_window "$certificate")
    read -r start end <<< "$window"
    lifetime=$(( end - start ))
    seed=$(openssl x509 -in "$certificate" -outform DER | sha256sum | cut -c1-12)
    printf '%s\n' $(( start + lifetime * 2 / 3 + 16#$seed % (lifetime / 12 + 1) ))
}

# Seconds from `now` until `certificate` is due for renewal (0 once due).
renewal_delay() {
    local certificate=$1 now=$2 point
    point=$(renewal_point "$certificate")
    printf '%s\n' $(( point > now ? point - now : 0 ))
}

# Seconds before retrying after `failures` failed renewals in a row: 1 minute,
# doubling up to 30 minutes, plus up to half of that at random (`random`,
# default $RANDOM, is the draw).
retry_delay() {
    local failures=$1 random=${2:-$RANDOM} base=60 step
    for (( step = 1; step < failures && base < 1800; step++ )); do
        base=$(( base * 2 ))
    done
    base=$(( base > 1800 ? 1800 : base ))
    printf '%s\n' $(( base + random % (base / 2 + 1) ))
}

# Copy the persisted certificate into the runtime directory the running
# keeper reloads from, atomically (write, then rename), if it is running.
# Callers hold the identity lock.
publish_certificate() {
    local state=$1 runtime=$2
    [[ -d $runtime ]] || return 0
    install -m 0440 -g 10001 "$state/certificate.pem" "$runtime/.certificate.pem.new"
    mv -f "$runtime/.certificate.pem.new" "$runtime/certificate.pem"
}

# Re-issue the keeper's certificate for its existing key (a renewal keeps the
# key: SPEC §7.3) and install it: first on the instance store, which a
# restart reads, then for the running keeper. The identity lock keeps a
# concurrent start from copying an older certificate over it.
renew_certificate() {
    local store=$1 runtime=$2 deployment=$3 ca=$4 work=$5
    local state="$store/keeper" id uri sans pki lock
    read -r id < "$state/id"
    uri="urn:logkeeper:node:$id"
    pki=$(jq -ec '.pki' "$deployment")
    sans=$(keeper_sans "$id" "$deployment")
    mkdir -p "$work"
    pki_issue "$pki" "$work" "$state/private-key.pem" "$id" "$sans" "$work/renewed.pem"
    pki_verify "$work/renewed.pem" "$state/private-key.pem" "$ca" any "$uri"
    exec {lock}>"$state/.lock"
    flock "$lock"
    cp "$work/renewed.pem" "$state/certificate.pem.new"
    sync "$state/certificate.pem.new"
    mv -f "$state/certificate.pem.new" "$state/certificate.pem"
    sync "$state"
    publish_certificate "$state" "$runtime"
    exec {lock}>&-
    echo "Renewed the certificate of keeper $id" >&2
}

# One renewal attempt, as its own process so that `set -e` holds whatever
# the caller's context. Exits non-zero if the attempt failed.
renew_once() {
    local deployment=/etc/logkeeper/deployment.json region
    # shellcheck source=deploy/terraform/logkeeper-cluster/pki.sh
    source /usr/local/lib/logkeeper/pki.sh
    region=$(jq -er '.region' "$deployment")
    export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""
    renew_certificate /mnt/logkeeper /run/logkeeper "$deployment" /etc/logkeeper/ca.pem \
        /run/logkeeper-renew
}

# The host's renewer (logkeeper-renew.service): sleep until the certificate's
# renewal point, renew, and retry failures with backoff until one succeeds.
# It wakes at least hourly, so a certificate replaced meanwhile (a new keeper
# after a lost disk) is rescheduled. It never stops or restarts the keeper:
# while renewal fails the keeper serves its current certificate, and refuses
# handshakes and signs nothing once that expires (EG2).
renew_loop() {
    local certificate=/mnt/logkeeper/keeper/certificate.pem failures=0 delay point last=""
    while :; do
        if [[ ! -f $certificate ]]; then
            # The keeper's first start mints its identity.
            sleep 60
            continue
        fi
        delay=$(renewal_delay "$certificate" "$(date +%s)")
        if (( delay > 0 )); then
            point=$(renewal_point "$certificate")
            if [[ $point != "$last" ]]; then
                echo "Keeper certificate renewal due at $(date -u -d "@$point" +%FT%TZ)"
                last=$point
            fi
            sleep $(( delay < 3600 ? delay : 3600 ))
            continue
        fi
        if "${BASH_SOURCE[0]}" renew-once; then
            failures=0
            continue
        fi
        failures=$(( failures + 1 ))
        delay=$(retry_delay "$failures")
        echo "Keeper certificate renewal failed ($failures in a row); retrying in ${delay}s" >&2
        sleep "$delay"
    done
}

# The keeper's CA-issued TLS identity is its only signing key: it serves and
# calls over mTLS with it and signs fence replies with it (there is no
# separate fence key). It lives only on the instance store: a lost disk is a
# new keeper with a new identity. Prints the keeper's UUID.
prepare_keeper() {
    local store=$1 runtime=$2 deployment=$3 ca=$4
    local state="$store/keeper" pending="$store/.pending" id uri pki existing sans lock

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
        # A start never calls the CA for an existing identity: the renewer
        # does (SPEC §7.3), so a restart while the CA is down still serves a
        # valid certificate (EG2). An expired one is served by nobody: the
        # keeper starts, refuses handshakes, and reloads the renewal.
        pki_verify "$state/certificate.pem" "$state/private-key.pem" "$ca" any "$uri" -no_check_time >&2
    fi
    exec {lock}>"$state/.lock"
    flock "$lock"
    cp "$state/certificate.pem" "$runtime/certificate.pem"
    cp "$state/private-key.pem" "$runtime/private-key.pem"
    cp "$ca" "$runtime/ca.pem"
    exec {lock}>&-

    # Make the identity durable before serving it.
    sync -f "$store"
    printf '%s\n' "$id"
}

# The keeper's configuration (`transport::Config`, deny_unknown_fields) from
# the pool's deployment and this keeper's UUID, zone and addresses (one or
# more `[ipv6]:port`, every one it is reachable at; member networking is
# IPv6 only, R128, and the keeper refuses any IPv4 address):
# - `data`: the WAL (`<data>/segments`) on the instance store;
# - its TLS identity, which also signs fence replies;
# - `hints`: its hint under `hint/<cell>/` in the cell's registers bucket,
#   from which nodes choose segment members;
# - `quiet_ms` (the cell's writer silence `q`, equal to the nodes'),
#   `segment_expiry_secs` (at least 60 × q) and `capacity`.
render_config() {
    local deployment=$1 id=$2 zone=$3 addresses
    shift 3
    (( $# > 0 )) || fail "render_config needs at least one address"
    addresses=$(jq -cn '$ARGS.positional' --args "$@")
    jq -e --arg keeper "$id" --arg zone "$zone" --argjson addresses "$addresses" '{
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
            advertise: $addresses,
            ttl_secs: .hint_ttl_secs
        }
    } + (if .advance_directory == null then {} else {
        advance_directory: .advance_directory
    } end)' "$deployment"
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
    local region image id zone port ipv6 mac instance
    # shellcheck source=deploy/terraform/logkeeper-cluster/pki.sh
    source /usr/local/lib/logkeeper/pki.sh

    region=$(jq -er '.region' "$deployment")
    export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""
    image=$(jq -er '.image' "$deployment") || fail "Missing keeper image in launch configuration"
    pull_image "$deployment" "$image" "$runtime"

    mount_instance_store "$store"
    id=$(prepare_keeper "$store" "$runtime" "$deployment" /etc/logkeeper/ca.pem)
    zone=$(imds placement/availability-zone)
    port=$(jq -er '.port' "$deployment")
    # IPv6 only (R128): advertise the interface's IPv6 address and nothing
    # else; the instance's IPv4 address is a local NAT block shared by every
    # member and is never advertised. A keeper without IPv6 does not start.
    mac=$(imds mac) || fail "No MAC address in instance metadata"
    ipv6=$(imds "network/interfaces/macs/$mac/ipv6s" | head -n 1) ||
        fail "No IPv6 address in instance metadata"
    [[ $ipv6 == *:* && $ipv6 != *.* ]] || fail "A keeper needs an IPv6 address"
    render_config "$deployment" "$id" "$zone" "[$ipv6]:$port" > "$runtime/keeper.json"

    # Operators find a keeper's UUID on its instance.
    instance=$(imds instance-id)
    aws ec2 create-tags --resources "$instance" \
        --tags "Key=LogkeeperId,Value=$id" "Key=LogkeeperRunning,Value=$image" >/dev/null
    echo "Keeper $id in $zone at [$ipv6]:$port on $image"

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
        renew) renew_loop ;;
        renew-once) renew_once ;;
        *) fail "Usage: $0 [renew | renew-once]" ;;
    esac
fi
