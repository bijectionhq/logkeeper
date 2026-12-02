#!/usr/bin/env bash
# Bootstrap the five control voters, then publish their authenticated routes and anchor.
set -euo pipefail
umask 077

if [[ $# != 3 ]]; then
    echo "Usage: $0 KERNEL_JOURNAL_INIT_JSON WRITER_CREDENTIALS_DIRECTORY BOOTSTRAP_DIRECTORY" >&2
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

scheme='logkeeper+tls://'
endpoint='[a-z0-9.-]+:5448'
if [[ ! $endpoints =~ ^logkeeper\+tls://$endpoint(,$endpoint){4}$ ]]; then
    echo "Expected exactly five unnamed bootstrap endpoints" >&2
    exit 1
fi
IFS=, read -r -a expected <<< "${endpoints#"$scheme"}"
if [[ $(printf '%s\n' "${expected[@]}" | LC_ALL=C sort -u | wc -l) -ne 5 ]]; then
    echo "Expected five distinct bootstrap endpoints" >&2
    exit 1
fi

current_anchor=$(aws ssm get-parameter --name "$anchor_parameter" --query Parameter.Value --output text)
current_url=$(aws ssm get-parameter --name "$url_parameter" --query Parameter.Value --output text)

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
if [[ ! $url =~ ^logkeeper\+tls://$named(,$named){4}$ ]]; then
    echo "Expected five named bootstrap endpoints" >&2
    exit 1
fi
IFS=, read -r -a routes <<< "${url#"$scheme"}"
ids=()
for i in "${!expected[@]}"; do
    if [[ ${routes[i]#*@} != "${expected[i]}" ]]; then
        echo "Expected the named URL to match the bootstrap endpoints in order" >&2
        exit 1
    fi
    ids+=("${routes[i]%@*}")
done
if [[ $(printf '%s\n' "${ids[@]}" | LC_ALL=C sort -u | wc -l) -ne 5 ]]; then
    echo "Expected five distinct keeper IDs" >&2
    exit 1
fi

anchor=$(base64 < "$work/anchor" | tr -d '\n')
if [[ ($current_anchor != uninitialized && $current_anchor != "$anchor") ||
      ($current_url != uninitialized && $current_url != "$url") ||
      ($current_url != uninitialized && $current_anchor == uninitialized) ]]; then
    echo "Published bootstrap data differs from $work" >&2
    exit 1
fi

if [[ $current_anchor == uninitialized ]]; then
    aws ssm put-parameter --name "$anchor_parameter" --value "$anchor" --overwrite >/dev/null
fi
if [[ $current_url == uninitialized ]]; then
    aws ssm put-parameter --name "$url_parameter" --value "$url" --overwrite >/dev/null
fi
echo "Initialized $url"
echo "Run 'terraform apply -refresh-only' to publish journal_url and anchor."
