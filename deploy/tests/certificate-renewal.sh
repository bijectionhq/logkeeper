#!/usr/bin/env bash
# The host renewer's schedule (keeper.sh, SPEC §7.3):
# - a certificate is renewed between 2/3 and 3/4 of its lifetime, at a point
#   seeded by the certificate itself (stable for a certificate, spread across
#   certificates), before the keeper reports `Expiring` at 5/6;
# - `renewal_delay` counts down to that point and is 0 once due;
# - failures back off from 1 minute, doubling to 30 minutes, plus up to half
#   of that at random.
# Needs bash, GNU date and openssl (Linux, like the keeper host).
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=deploy/terraform/logkeeper-cluster/keeper.sh
source "$here/../terraform/logkeeper-cluster/keeper.sh"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

check() {
    local what=$1
    shift
    "$@" || fail "certificate-renewal: $what"
}

# A self-signed certificate valid for `days` from now.
certificate() {
    local name=$1 days=$2
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -keyout "$work/$name.key" -out "$work/$name.pem" -days "$days" -subj "/CN=$name" 2>/dev/null
    printf '%s\n' "$work/$name.pem"
}

points=()
for name in a b c d; do
    pem=$(certificate "$name" 7)
    read -r start end <<< "$(certificate_window "$pem")"
    lifetime=$(( end - start ))
    check "a 7-day certificate lives 7 days" test "$lifetime" -eq $(( 7 * 86400 ))
    point=$(renewal_point "$pem")
    check "$name renews at or after 2/3 of its lifetime" test "$point" -ge $(( start + lifetime * 2 / 3 ))
    check "$name renews by 3/4 of its lifetime" test "$point" -le $(( start + lifetime * 3 / 4 ))
    check "$name renews before the keeper reports Expiring at 5/6" \
        test "$point" -lt $(( start + lifetime * 5 / 6 ))
    check "$name's renewal point is stable" test "$(renewal_point "$pem")" -eq "$point"
    check "$name counts down to its renewal point" \
        test "$(renewal_delay "$pem" "$start")" -eq $(( point - start ))
    check "$name is due at its renewal point" test "$(renewal_delay "$pem" "$point")" -eq 0
    check "$name stays due past it" test "$(renewal_delay "$pem" "$end")" -eq 0
    points+=("$point")
done
distinct=$(printf '%s\n' "${points[@]}" | sort -u | wc -l)
check "renewal points are spread across certificates" test "$distinct" -gt 1

# Backoff: 60, 120, 240, 480, 960, then 1800 s, plus up to half at random.
expected=(60 120 240 480 960 1800 1800 1800)
for failures in 1 2 3 4 5 6 7 8; do
    base=${expected[failures - 1]}
    check "retry $failures without jitter waits ${base}s" test "$(retry_delay "$failures" 0)" -eq "$base"
    for random in 1 77 32767; do
        delay=$(retry_delay "$failures" "$random")
        check "retry $failures waits at least ${base}s" test "$delay" -ge "$base"
        check "retry $failures waits at most 1.5 x ${base}s" test "$delay" -le $(( base + base / 2 ))
    done
done
check "a long outage still retries every 30 to 45 minutes" test "$(retry_delay 1000 32767)" -le 2700

echo "keeper.sh renews between 2/3 and 3/4 of the lifetime and backs off to 30 minutes"
