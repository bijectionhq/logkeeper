#!/usr/bin/env bash
# Initialize a deployed journal once: run `logkeeper journal init` against the
# module's keeper endpoints with a writer's credentials, then publish the named
# journal URL and the anchor to the module's parameters. Refresh Terraform
# afterwards to see them as the `journal_url` and `anchor` outputs.
set -euo pipefail
umask 077

if [[ $# != 2 ]]; then
    echo "Usage: $0 JOURNAL_INIT_JSON WRITER_CREDENTIALS_DIRECTORY" >&2
    exit 2
fi

init=$(cat -- "$1")
credentials=$2
logkeeper=${LOGKEEPER:-logkeeper}
region=$(jq -er '.region' <<< "$init")
endpoints=$(jq -er '.keeper_endpoints' <<< "$init")
url_parameter=$(jq -er '.journal_url_parameter' <<< "$init")
anchor_parameter=$(jq -er '.anchor_parameter' <<< "$init")
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""

for parameter in "$anchor_parameter" "$url_parameter"; do
    current=$(aws ssm get-parameter --name "$parameter" --query Parameter.Value --output text)
    if [[ $current != uninitialized ]]; then
        echo "The journal is already initialized ($parameter is set)" >&2
        exit 1
    fi
done

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
url=$("$logkeeper" journal init --url "$endpoints" --tls "$credentials" --out "$work/anchor")
if [[ ! $url =~ ^logkeeper\+tls://[0-9a-f-]{36}@[^,]+(,[0-9a-f-]{36}@[^,]+){2,}$ ]]; then
    echo "journal init returned no named journal URL: $url" >&2
    exit 1
fi
anchor=$(base64 < "$work/anchor" | tr -d '\n')

# The anchor first: a published URL means the journal is complete.
aws ssm put-parameter --name "$anchor_parameter" --value "$anchor" --overwrite >/dev/null
aws ssm put-parameter --name "$url_parameter" --value "$url" --overwrite >/dev/null
echo "Initialized $url"
echo "Run 'terraform apply -refresh-only' to publish journal_url and anchor."
