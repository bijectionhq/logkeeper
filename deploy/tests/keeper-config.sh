#!/usr/bin/env bash
# The keeper config keeper.sh writes, from an example of the deployment the
# Terraform module renders (`local.keeper_deployment`), must equal
# keeper.example.json, which `cargo test -p logkeeper-server --test
# deploy_config` parses with the keeper's `logkeeper_server::Config`
# (deny_unknown_fields). With --update, rewrites keeper.example.json.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=deploy/terraform/logkeeper-cluster/keeper.sh
source "$here/../terraform/logkeeper-cluster/keeper.sh"

rendered=$(render_config "$here/keeper-deployment.json" \
    3f2504e0-4f89-41d3-9a0c-0305e82c3301 eu-west-1a 10.0.1.17:5448 '[fd00::17]:5448')
if [[ ${1:-} == --update ]]; then
    printf '%s\n' "$rendered" > "$here/keeper.example.json"
    exit 0
fi
diff -u "$here/keeper.example.json" <(printf '%s\n' "$rendered")
echo "keeper.sh renders keeper.example.json"
