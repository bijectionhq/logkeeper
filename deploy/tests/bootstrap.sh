#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
mkdir -p "$root/target"
fixture=$(mktemp -d "$root/target/n5-bootstrap.XXXXXX")
trap 'rm -rf -- "$fixture"' EXIT
export fixture
module="$root/deploy/terraform/logkeeper-cluster"

argument() {
    local option=$1
    shift
    while [[ $# -gt 1 ]]; do
        if [[ $1 == "$option" ]]; then
            printf '%s\n' "$2"
            return
        fi
        shift
    done
    return 1
}

# This signer uses a temporary CA and mimics the template's CSR SAN and EKU behavior.
mock_aws() {
    local template csr purpose secret version key
    case "$1/$2" in
        acm-pca/issue-certificate)
            template=$(argument --template-arn "$@")
            csr=$(argument --csr "$@")
            case "$template" in
                fixture-server) purpose=serverAuth ;;
                fixture-client) purpose=clientAuth ;;
                *) return 1 ;;
            esac
            purpose=${wrong_purpose:-$purpose}
            printf '[leaf]\nbasicConstraints=CA:FALSE\nextendedKeyUsage=%s\n' "$purpose" > "$fixture/leaf.cnf"
            if [[ -n ${wrong_san:-} ]]; then
                printf 'subjectAltName=URI:urn:logkeeper:client:wrong\n' >> "$fixture/leaf.cnf"
            fi
            openssl x509 -req -in "${csr#fileb://}" -CA "$fixture/ca.pem" -CAkey "$fixture/ca.key" \
                -set_serial 1 -days 90 -copy_extensions copy -extfile "$fixture/leaf.cnf" \
                -extensions leaf -out "$fixture/leaf.pem" 2>/dev/null
            printf 'fixture-certificate\n'
            ;;
        acm-pca/wait) ;;
        acm-pca/get-certificate) jq -n --rawfile leaf "$fixture/leaf.pem" '{Certificate: $leaf}' ;;
        secretsmanager/put-secret-value)
            secret=$(argument --secret-id "$@")
            version=$(argument --client-request-token "$@" || printf 'issued')
            key=$(argument --secret-string "$@")
            [[ ! -e "$fixture/$secret.$version" ]] || return 1
            cp "${key#file://}" "$fixture/$secret.$version"
            ;;
        secretsmanager/get-secret-value)
            secret=$(argument --secret-id "$@")
            version=$(argument --version-id "$@")
            echo "$version" >> "$fixture/lookups"
            cat "${wrong_key:-$fixture/$secret.$version}"
            ;;
        *) printf 'Unexpected mock AWS command %s %s\n' "$1" "$2" >&2; return 1 ;;
    esac
}

mkdir "$fixture/bin" "$fixture/first" "$fixture/replacement" "$fixture/runtime"
{
    printf '#!/usr/bin/env bash\nset -euo pipefail\n'
    declare -f argument mock_aws
    printf 'mock_aws "$@"\n'
} > "$fixture/bin/aws"
chmod +x "$fixture/bin/aws"
export PATH="$fixture/bin:$PATH"

openssl req -new -x509 -newkey rsa:2048 -nodes -days 120 -subj '/CN=Local test CA' \
    -addext 'basicConstraints=critical,CA:TRUE' -keyout "$fixture/ca.key" -out "$fixture/ca.pem" 2>/dev/null
cat > "$fixture/deployment.json" <<'JSON'
{
  "host": "keeper-1.fixture.internal",
  "key_secret": "keeper-key",
  "pki": {"ca_arn": "fixture-ca", "template_arn": "fixture-server", "signing_algorithm": "SHA256WITHRSA"},
  "listen": "0.0.0.0:5448",
  "zone": "eu-north-1a",
  "clients": ["urn:logkeeper:client:rtdb"],
  "writers": ["urn:logkeeper:client:ingestor"],
  "limits": {"stream_quota_bytes": 8589934592, "max_record_bytes": 33554432, "round_bytes_per_stream": 4194304, "round_requests": 64}
}
JSON

boot() {
    bash -c '
        source "$1/keeper.sh"
        source "$1/pki.sh"
        mint_keeper_id() { printf "%s\n" "$test_id"; }
        sync() { [[ $1 == -f && $2 == "$store" ]]; }
        store=$2 test_id=$3
        prepare_keeper "$store" "$fixture/runtime" "$fixture/deployment.json" "$fixture/ca.pem"
    ' bash "$module" "$1" "$2"
}

expect_failure() {
    local check=$1
    shift
    if "$@" >"$fixture/last.log" 2>&1; then
        echo "Expected failure at $check" >&2
        return 1
    fi
    if ! grep -qF "$check" "$fixture/last.log"; then
        cat "$fixture/last.log" >&2
        return 1
    fi
    printf 'Control rejected at %s\n' "$check"
}

assert_replacement() {
    local id
    id=$(jq -er '.keeper' "$fixture/runtime/keeper.json")
    if [[ $id == "$1" ]]; then
        echo "Blank disk reused the retired keeper ID" >&2
        return 1
    fi
}

first=00000000-0000-4000-8000-000000000001
replacement=00000000-0000-4000-8000-000000000002
boot "$fixture/first" "$first"
printf 'journal witness\n' > "$fixture/first/keeper/data/record"
cp "$fixture/first/keeper/history-0000.pk8" "$fixture/first-history.pk8"
boot "$fixture/first" "$replacement"
[[ $(jq -er '.keeper' "$fixture/runtime/keeper.json") == "$first" ]]
[[ $(cat "$fixture/first/keeper/data/record") == "journal witness" ]]
cmp -s "$fixture/first/keeper/history-0000.pk8" "$fixture/first-history.pk8"
cmp -s "$fixture/runtime/history-0000.pk8" "$fixture/first-history.pk8"
openssl pkey -inform DER -in "$fixture/first-history.pk8" -noout -text 2>/dev/null | grep -q ED25519
[[ $(cat "$fixture/lookups") == "$first" ]]
echo "Retained disk reused its identity, selected its exact secret version and retained its journal"

# The old config is the negative control for the blank-disk check.
expect_failure "Blank disk reused the retired keeper ID" assert_replacement "$first"
boot "$fixture/replacement" "$replacement"
assert_replacement "$first"
[[ $(jq -er '.keeper' "$fixture/runtime/keeper.json") == "$replacement" ]]
[[ $(cat "$fixture/lookups") == "$first" ]]
[[ -f "$fixture/keeper-key.$first" && -f "$fixture/keeper-key.$replacement" ]]
echo "Blank disk minted a different identity with the previous key still present"

jq -e --arg keeper "$replacement" --slurpfile host "$fixture/deployment.json" '. == {
    keeper: $keeper, listen: $host[0].listen, data: "/var/lib/logkeeper", zone: $host[0].zone,
    tls: {
        certificate: "/etc/logkeeper/certificate.pem",
        private_key: "/etc/logkeeper/private-key.pem",
        ca: "/etc/logkeeper/ca.pem"
    },
    clients: $host[0].clients, writers: $host[0].writers, limits: $host[0].limits,
    history: {keys: ["/etc/logkeeper/history-0000.pk8"]}
}' "$fixture/runtime/keeper.json" >/dev/null
if cmp -s "$fixture/replacement/keeper/history-0000.pk8" "$fixture/first-history.pk8"; then
    echo "A new identity reused the retired history key" >&2
    exit 1
fi
echo "Keeper JSON exactly matches the deployment format"

project_clock() {
    bash -c '
        source "$1/keeper.sh"
        prepare_clock "$fixture/runtime" "$fixture/timed"
    ' bash "$module"
}

clock='{
    "signer_pkcs8_file": "/run/logkeeper-timed-original/signer.der",
    "receiver_certificate_file": "/run/logkeeper-timed-original/receiver.json",
    "receiver_issuer_key": [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32],
    "deployment": "00000000-0000-4000-8000-0000000000d0",
    "source": "00000000-0000-4000-8000-0000000000e0",
    "cell": "cell-1",
    "rtdb_image": "rtdb@sha256:fixture",
    "service_scope": "scope",
    "clock_socket": "/run/logkeeper-timed-clock/clock.sock",
    "clock_verification_key": [32,31,30,29,28,27,26,25,24,23,22,21,20,19,18,17,16,15,14,13,12,11,10,9,8,7,6,5,4,3,2,1],
    "clock_timeout_ms": 100
}'
mkdir "$fixture/timed"
printf '%s\n' "$clock" > "$fixture/timed/keeper-profile.json"
project_clock
# The profile becomes the keeper's `clock` section and nothing else changes.
jq -e --argjson clock "$clock" '.clock == $clock and (.history.keys | length) == 1 and (has("timed_original") | not)' \
    "$fixture/runtime/keeper.json" >/dev/null

mv "$fixture/timed/keeper-profile.json" "$fixture/timed/recovered-profile.json"
expect_failure "The keeper requires an installed clock profile" project_clock
printf '%s\n' '{"trust_file":"/run/logkeeper-timed-original/trust.json"}' \
    > "$fixture/timed/keeper-profile.json"
expect_failure "Invalid installed clock profile" project_clock
printf '%s\n' "$clock" | jq '.clock_socket = "/tmp/clock.sock"' > "$fixture/timed/keeper-profile.json"
expect_failure "Invalid installed clock profile" project_clock

project_publication() {
    bash -c '
        source "$1/keeper.sh"
        prepare_publication_peers "$fixture/runtime" "$fixture/publication"
    ' bash "$module"
}

peers="logkeeper+tls://$first@keeper-1:5448,$replacement@keeper-2:5448,00000000-0000-4000-8000-000000000003@keeper-3:5448"
mkdir "$fixture/publication"
jq -n --arg url "$peers" '{url: $url}' > "$fixture/publication/keeper-profile.json"
cp "$fixture/runtime/certificate.pem" "$fixture/publication/certificate.pem"
cp "$fixture/runtime/private-key.pem" "$fixture/publication/private-key.pem"
expect_failure "Missing publication peer credential: ca.pem" project_publication
cp "$fixture/ca.pem" "$fixture/publication/ca.pem"
project_publication
jq -e --arg url "$peers" '.publication_peers == {url: $url, tls: {
    certificate: "/run/logkeeper-publication-peers/certificate.pem",
    private_key: "/run/logkeeper-publication-peers/private-key.pem",
    ca: "/run/logkeeper-publication-peers/ca.pem"
}}' "$fixture/runtime/keeper.json" >/dev/null
jq -n --arg url "$peers" '{url: $url, tls: {private_key: "/tmp/key.pem"}}' > "$fixture/publication/keeper-profile.json"
expect_failure "Invalid installed publication peer profile" project_publication

wrong_key="$fixture/keeper-key.$replacement" \
    expect_failure "Certificate does not match its private key" boot "$fixture/first" "$first"
mv "$fixture/replacement/keeper/history-0000.pk8" "$fixture/replacement/history-away"
expect_failure "Keeper identity exists but its history key is missing" boot "$fixture/replacement" "$replacement"
mv "$fixture/replacement/history-away" "$fixture/replacement/keeper/history-0000.pk8"
mv "$fixture/replacement/keeper/data" "$fixture/replacement/unbound"
expect_failure "Keeper identity exists but the journal directory is missing" boot "$fixture/replacement" "$replacement"
mv "$fixture/replacement/keeper" "$fixture/disconnected"
expect_failure "Instance store has data without a keeper identity" boot "$fixture/replacement" "$replacement"

probe_mount() {
    local devices
    devices=$(jq -cn --arg model "$1" --argjson extra "${5:-0}" '
        [{name: "/dev/nvme0n1", type: "disk", model: "Amazon Elastic Block Store"}]
        + [range(1; 2 + $extra) | {name: "/dev/nvme\(.)n1", type: "disk", model: $model}]
        | {blockdevices: .}')
    bash -c '
        source "$1/keeper.sh"
        udevadm() { :; }
        test_devices=$2 test_device=$3 test_mounted=$4 test_signature=$5
        findmnt() {
            case "$1" in
                --source) return 1 ;;
                --mountpoint) [[ $test_mounted == yes ]] ;;
                --noheadings) printf "%s xfs\n" "$test_device" ;;
            esac
        }
        lsblk() {
            case "$1" in
                --json) printf "%s\n" "$test_devices" ;;
                --noheadings)
                    [[ $4 != TYPE ]] || printf "disk\n"
                    ;;
            esac
        }
        wipefs() { printf "%s\n" "$test_signature"; }
        mkfs.xfs() {
            [[ $* == "-q -L logkeeper /dev/nvme1n1" ]] || return 1
            touch "$fixture/formatted"
        }
        blkid() { printf "logkeeper\n"; }
        mount() {
            [[ $* == "-t xfs -o nodev,nosuid,noexec /dev/nvme1n1 $fixture/mount" ]] || return 1
            test_mounted=yes
        }
        mount_instance_store "$fixture/mount"
    ' bash "$module" "$devices" "$2" "${3:-yes}" "${4:-}"
}

probe_mount "Amazon EC2 NVMe Instance Storage" /dev/nvme1n1
echo "Mounted local NVMe is accepted alongside an EBS root disk"
expect_failure "Expected exactly one EC2 NVMe instance-store disk" probe_mount "Amazon Elastic Block Store" /dev/nvme0n1
expect_failure "Expected exactly one EC2 NVMe instance-store disk" probe_mount "Amazon EC2 NVMe Instance Storage" /dev/nvme1n1 yes '' 1
expect_failure "Journal path is not the local XFS instance store" probe_mount "Amazon EC2 NVMe Instance Storage" /dev/nvme0n1
probe_mount "Amazon EC2 NVMe Instance Storage" /dev/nvme1n1 no
[[ -f "$fixture/formatted" ]]
echo "A blank local NVMe disk is formatted and mounted"
rm "$fixture/formatted"
expect_failure "Instance store has existing signatures" probe_mount "Amazon EC2 NVMe Instance Storage" /dev/nvme1n1 no gpt
[[ ! -e "$fixture/formatted" ]]

jq -n --rawfile ca "$fixture/ca.pem" '{
    ca_arn: "fixture-ca", signing_algorithm: "SHA256WITHRSA", template_arn: "fixture-client",
    region: "fixture-region", ca_certificate: $ca, key_secrets: {rtdb: "client-key"}
}' > "$fixture/issuance.json"
"$root/deploy/issue-client.sh" "$fixture/issuance.json" rtdb "$fixture/client"
cmp "$fixture/client/private-key.pem" "$fixture/client-key.issued"
echo "Client issuance delivered the matching signed key and escrowed a copy"
expect_failure "client is not allowed" "$root/deploy/issue-client.sh" "$fixture/issuance.json" unlisted "$fixture/unlisted"
wrong_san=1 expect_failure "Certificate is missing URI SAN urn:logkeeper:client:rtdb" \
    "$root/deploy/issue-client.sh" "$fixture/issuance.json" rtdb "$fixture/wrong-san"
wrong_purpose=serverAuth expect_failure "unsuitable certificate purpose" \
    "$root/deploy/issue-client.sh" "$fixture/issuance.json" rtdb "$fixture/wrong-purpose"

mkdir "$fixture/kernel-bin" "$fixture/ssm"
{
    printf '#!/usr/bin/env bash\nset -euo pipefail\n'
    declare -f argument
    cat <<'MOCK'
parameter="$fixture/ssm/$(argument --name "$@")"
case "$1/$2" in
    ssm/get-parameter) cat "$parameter" ;;
    ssm/put-parameter)
        if [[ $parameter == */journal-url && ${FAIL_URL_WRITE:-} == 1 ]]; then
            echo "Mock interruption publishing the journal URL" >&2
            exit 1
        fi
        printf '%s\n' "$(argument --value "$@")" > "$parameter"
        ;;
    *) printf 'Unexpected SSM command %s %s\n' "$1" "$2" >&2; exit 1 ;;
esac
MOCK
} > "$fixture/kernel-bin/aws"
cat > "$fixture/kernel-bin/logkeeper" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
[[ $# == 8 && $1 == journal && $2 == init && $3 == --url && $4 == "$endpoints" ]]
[[ $5 == --tls && $6 == "$fixture/client" && $7 == --out && ${EXPECT_NO_INIT:-} != 1 ]]
printf 'kernel anchor witness\n' > "$8"
printf '%s\n' "${TEST_URL:-$named_url}"
MOCK
chmod +x "$fixture/kernel-bin/aws" "$fixture/kernel-bin/logkeeper"
export PATH="$fixture/kernel-bin:$PATH"

endpoints='logkeeper+tls://'
named_url='logkeeper+tls://'
for slot in 1 2 3 4 5; do
    host="keeper-$slot.fixture.internal:5448"
    endpoints+="$host,"
    named_url+="00000000-0000-4000-8000-00000000000$slot@$host,"
done
endpoints=${endpoints%,}
named_url=${named_url%,}
export endpoints named_url
jq -n --arg endpoints "$endpoints" '{
    region: "fixture-region", keeper_endpoints: $endpoints,
    journal_url_parameter: "journal-url", anchor_parameter: "anchor"
}' > "$fixture/kernel-init.json"

reset_parameters() {
    printf 'uninitialized\n' | tee "$fixture/ssm/anchor" "$fixture/ssm/journal-url" >/dev/null
}

bootstrap_kernel() {
    LOGKEEPER="$fixture/kernel-bin/logkeeper" \
        "$root/deploy/init-kernel-journal.sh" "$fixture/kernel-init.json" "$fixture/client" "$fixture/$1"
}

reset_parameters
FAIL_URL_WRITE=1 expect_failure "Mock interruption publishing the journal URL" bootstrap_kernel kernel
[[ $(cat "$fixture/ssm/journal-url") == uninitialized ]]
[[ $(cat "$fixture/ssm/anchor") == "$(base64 < "$fixture/kernel/anchor" | tr -d '\n')" ]]
EXPECT_NO_INIT=1 bootstrap_kernel kernel
[[ $(cat "$fixture/ssm/journal-url") == "$named_url" ]]
expect_failure "The journal already has published bootstrap data" bootstrap_kernel second
EXPECT_NO_INIT=1 bootstrap_kernel kernel

reset_parameters
TEST_URL="${named_url%,*}" expect_failure "Expected five named bootstrap endpoints" bootstrap_kernel incomplete
TEST_URL="${named_url/keeper-5.fixture.internal/keeper-6.fixture.internal}" \
    expect_failure "Expected the named URL to match the bootstrap endpoints in order" bootstrap_kernel different
TEST_URL="${named_url/000000000005@/000000000004@}" \
    expect_failure "Expected five distinct keeper IDs" bootstrap_kernel repeated
cp "$fixture/kernel-init.json" "$fixture/full-kernel-init.json"
jq --arg endpoints "${endpoints%,*}" '.keeper_endpoints = $endpoints' \
    "$fixture/full-kernel-init.json" > "$fixture/kernel-init.json"
expect_failure "Expected exactly five unnamed bootstrap endpoints" bootstrap_kernel too-few
jq --arg endpoints "${endpoints/keeper-5.fixture.internal/keeper-4.fixture.internal}" \
    '.keeper_endpoints = $endpoints' "$fixture/full-kernel-init.json" > "$fixture/kernel-init.json"
expect_failure "Expected five distinct bootstrap endpoints" bootstrap_kernel duplicate
[[ $(cat "$fixture/ssm/journal-url") == uninitialized && $(cat "$fixture/ssm/anchor") == uninitialized ]]
