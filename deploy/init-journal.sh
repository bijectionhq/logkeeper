#!/usr/bin/env bash
# Initialize a deployed journal once: run `logkeeper journal init` against the
# module's bootstrap endpoints, keep the result, then publish it to SSM.
set -euo pipefail
umask 077

if [[ $# != 3 ]]; then
    echo "Usage: $0 JOURNAL_INIT_JSON WRITER_CREDENTIALS_DIRECTORY BOOTSTRAP_DIRECTORY" >&2
    exit 2
fi

init=$(cat -- "$1")
credentials=$2
work=$3
logkeeper=${LOGKEEPER:-logkeeper}
region=$(jq -er '.region' <<< "$init")
endpoints=$(jq -er '.keeper_endpoints' <<< "$init")
url_parameter=$(jq -er '.journal_url_parameter' <<< "$init")
anchor_parameter=$(jq -er '.anchor_parameter' <<< "$init")
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""

current_anchor=$(aws ssm get-parameter --name "$anchor_parameter" --query Parameter.Value --output text)
current_url=$(aws ssm get-parameter --name "$url_parameter" --query Parameter.Value --output text)

endpoint='[a-z0-9.-]+:5448'
if [[ ! $endpoints =~ ^logkeeper\+tls://$endpoint,$endpoint,$endpoint$ ]]; then
    echo "Expected exactly three unnamed bootstrap endpoints" >&2
    exit 1
fi

if [[ ! -e $work ]]; then
    if [[ $current_anchor != uninitialized || $current_url != uninitialized ]]; then
        echo "The journal already has published bootstrap data" >&2
        exit 1
    fi
    mkdir -- "$work"
    "$logkeeper" journal init --url "$endpoints" --tls "$credentials" --out "$work/anchor" > "$work/url"
fi
if [[ ! -s $work/anchor || ! -s $work/url ]]; then
    echo "Incomplete bootstrap in $work. Recover the bootstrap result before publishing." >&2
    exit 1
fi
url=$(cat -- "$work/url")
uuid='[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}'
named="$uuid@$endpoint"
if [[ ! $url =~ ^logkeeper\+tls://$named,$named,$named$ ||
    $(sed -E "s/${uuid}@//g" <<< "$url") != "$endpoints" ]]; then
    echo "Expected the named URL for exactly the three bootstrap endpoints in order" >&2
    exit 1
fi
anchor=$(base64 < "$work/anchor" | tr -d '\n')
if [[ ($current_anchor != uninitialized && $current_anchor != "$anchor") ||
      ($current_url != uninitialized && $current_url != "$url") ||
      ($current_url != uninitialized && $current_anchor == uninitialized) ]]; then
    echo "Published bootstrap data differs from $work" >&2
    exit 1
fi

# The anchor first: a published URL means the journal is complete.
if [[ $current_anchor == uninitialized ]]; then
    aws ssm put-parameter --name "$anchor_parameter" --value "$anchor" --overwrite >/dev/null
fi
if [[ $current_url == uninitialized ]]; then
    aws ssm put-parameter --name "$url_parameter" --value "$url" --overwrite >/dev/null
fi
echo "Initialized $url"
echo "Run 'terraform apply -refresh-only' to publish journal_url and anchor."
