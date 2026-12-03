#!/usr/bin/env bash
# Start the Logkeeper reconciler: mint a key, issue the journal's `steward`
# certificate for it, write the configuration, then run `logkeeper reconcile`.
# Environment (set by deploy/terraform/logkeeper-cluster/reconcile.tf):
#   LOGKEEPER_RECONCILE_CONFIG    the `logkeeper reconcile` configuration (JSON)
#   LOGKEEPER_RECONCILE_IDENTITY  {pki, cell, pool, journal}
#   LOGKEEPER_RECONCILE_FLEET     fleet.sh configuration
#   LOGKEEPER_CA_PEM              the CA trust bundle (PEM)
#   LOGKEEPER_ANCHOR_PARAMETER    the SSM parameter holding the journal anchor
#   LOGKEEPER_ARCHIVE_BUCKET      the region's archive bucket (session, drills)
set -euo pipefail
umask 077

# shellcheck source=deploy/terraform/logkeeper-cluster/pki.sh
source /usr/local/lib/logkeeper/pki.sh

runtime=/run/logkeeper
mkdir -p "$runtime"
identity=${LOGKEEPER_RECONCILE_IDENTITY:?}
region=$(jq -er '.region' <<< "${LOGKEEPER_RECONCILE_FLEET:?}")
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""

printf '%s\n' "${LOGKEEPER_CA_PEM:?}" > "$runtime/ca.pem"
# `NodeIdentity::load` reads the trust anchors from this path.
export LOGKEEPER_CA="$runtime/ca.pem"
# The session locates the journal's own log through its anchor.
mkdir -p "$runtime/anchors"
anchor=$(aws ssm get-parameter --name "${LOGKEEPER_ANCHOR_PARAMETER:?}" --query Parameter.Value --output text)
[[ $anchor != uninitialized ]] || { echo "The journal has no anchor yet" >&2; exit 1; }
base64 -d <<< "$anchor" > "$runtime/anchors/$(jq -er '.journal' <<< "$identity")"
export LOGKEEPER_ANCHORS="$runtime/anchors"
# The steward certificate (OD-SP11) names the cell, the keeper pool and the
# journal; never a database. Keepers admit it for Custody claims in the cell
# (scope-preserving extends only), Writer claims on the journal's own log,
# floors and forgetting.
id=$(cat /proc/sys/kernel/random/uuid)
uri="urn:logkeeper:node:$id"
sans=$(jq -er --arg id "$id" '
    "URI:urn:logkeeper:node:\($id),URI:urn:logkeeper:cell:\(.cell),URI:urn:logkeeper:pool:\(.pool),URI:urn:logkeeper:role:steward,URI:urn:logkeeper:journal:\(.journal)"' <<< "$identity")
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$runtime/private-key.pem" 2>/dev/null
pki_issue "$(jq -ec '.pki' <<< "$identity")" "$runtime" "$runtime/private-key.pem" "$id" "$sans" "$runtime/certificate.pem"
pki_verify "$runtime/certificate.pem" "$runtime/private-key.pem" "$runtime/ca.pem" sslclient "$uri"
printf '%s\n' "${LOGKEEPER_RECONCILE_CONFIG:?}" > "$runtime/reconcile.json"

exec /usr/local/bin/logkeeper reconcile --config "$runtime/reconcile.json"
