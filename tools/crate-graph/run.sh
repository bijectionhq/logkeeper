#!/usr/bin/env bash
# Run every crate-graph and module-graph analysis on a Logkeeper revision. Compiles nothing: the only
# cargo call is `cargo metadata --no-deps --offline`.
#
# usage: tools/crate-graph/run.sh [-C <repo>] [-r <rev>] [--enforce endgame] [--wave <n>] [<out-dir>]
#   -C <repo>   the git checkout to read (default: the checkout holding this script)
#   -r <rev>    the revision to analyse (default: HEAD); its tree is exported with `git archive`, so the
#               working tree's uncommitted changes are never measured
#   --enforce endgame   exit 1 when an enforced endgame rule that is not pending fails (crate-graph/rules/endgame.json)
#   --wave <n>  score the endgame as if waves 1..n were done (to try a wave before marking it done)
#   <out-dir>   where outputs go (default: <repo>/target/crate-graph)
#
# The analysis scripts are always the ones beside this file, whatever revision is analysed.
# The run ends by printing the endgame scorecard (18-endgame.txt).
set -euo pipefail

TOOLS=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO=$TOOLS/../..
REV=HEAD
ENFORCE=""
WAVE=""
ARGS=()
while [ $# -gt 0 ]; do
  case $1 in
    --enforce) [ "${2:-}" = endgame ] || { echo "--enforce takes: endgame" >&2; exit 2; }; ENFORCE=--enforce; shift 2 ;;
    --wave) WAVE="--wave ${2:?--wave takes a number}"; shift 2 ;;
    *) ARGS+=("$1"); shift ;;
  esac
done
set -- ${ARGS[@]+"${ARGS[@]}"}
while getopts "C:r:h" opt; do
  case $opt in
    C) REPO=$OPTARG ;;
    r) REV=$OPTARG ;;
    *) sed -n '2,15p' "${BASH_SOURCE[0]}"; exit 2 ;;
  esac
done
shift $((OPTIND - 1))
REPO=$(git -C "$REPO" rev-parse --show-toplevel)
SHA=$(git -C "$REPO" rev-parse --verify "$REV^{commit}")
OUT=${1:-$REPO/target/crate-graph}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
PY="python3 -I"

# The analysed tree: the revision's files, outside the working tree's state.
TREE=$OUT/tree
rm -rf "$TREE"; mkdir -p "$TREE"
git -C "$REPO" archive "$SHA" | tar -x -C "$TREE"
(cd "$TREE" && cargo metadata --no-deps --format-version 1 --offline) > "$OUT/metadata.json"
MEMBERS=$($PY -c 'import json,sys; m=json.load(open(sys.argv[1])); p={x["id"]:x["name"] for x in m["packages"]}; print(" ".join(p[i] for i in m["workspace_members"]))' "$OUT/metadata.json")
API_ROOTS=""; for m in $MEMBERS; do API_ROOTS="$API_ROOTS --api-root $m"; done
# Never read this tool's own fixtures as Logkeeper code; `verification/verus` holds the proofs, while
# `verification/measure` holds example targets that must stay visible.
SCOPE="--ignore-dir tools/crate-graph --proof-dir verification/verus"

cd "$OUT"
step() { local name=$1; shift; echo "== $name"; "$@" > "$OUT/$name" 2> "$OUT/$name.err" || { echo "   FAILED, see $OUT/$name.err"; return 1; }; [ -s "$OUT/$name.err" ] || rm -f "$OUT/$name.err"; }

# Crate level (with 4 crates these are short; they are kept so a new crate shows up at once).
step 01-graph.txt          $PY "$TOOLS/graph.py" metadata.json crates.json
step 02-analyze.txt        $PY "$TOOLS/analyze.py" crates.json
step 03-usage.txt          $PY "$TOOLS/usage.py" "$TREE" crates.json edges.json
step 04-testonly.txt       $PY "$TOOLS/testonly.py" "$TREE" crates.json prod_test_refs.json
step 05-global.txt         $PY "$TOOLS/global.py" crates.json edges.json
step 06-whatif.txt         $PY "$TOOLS/whatif.py" crates.json edges.json prod_test_refs.json
step 07-crate-modules.txt  $PY "$TOOLS/modules.py" "$TREE" "" crates.json
step 08-longest-chain.txt  $PY "$TOOLS/metrics/longest_chain.py" metadata.json --top 10
step 09-graph-metrics.json $PY "$TOOLS/metrics/graph_metrics.py" --repo "$REPO" "$SHA"
step 10-code-closure.json  $PY "$TOOLS/metrics/code_closure.py" --repo "$REPO" "$SHA"
step 11-god-objects.txt    $PY "$TOOLS/metrics/god_objects.py" --repo "$REPO" --top 30 "$SHA"
step 12-boundaries.txt     $PY "$TOOLS/metrics/boundaries_check.py" metadata.json "$REPO/crate-graph/rules/crates.json"
# Module level: where the structure of a 4-crate workspace lives.
# 13: every member's pub surface is an API root (the crates are libraries other repos link);
# 14: only bin targets are production roots, so it shows what the keeper binary needs.
step 13-modgraph.txt       $PY "$TOOLS/tools/modgraph.py" metadata.json $SCOPE $API_ROOTS --top 20 \
                               --rules "$REPO/crate-graph/rules/modules.json" --json 13-modgraph.json
step 14-modgraph-bins.txt  $PY "$TOOLS/tools/modgraph.py" metadata.json $SCOPE --json 14-modgraph-bins.json
step 15-deadmods.txt       $PY "$TOOLS/tools/deadmods.py" metadata.json $SCOPE --json 15-deadmods.json
# 16: dead private items (every pub item counts as API); 17: items no bin, test or harness reaches.
step 16-deaditems-api.txt  $PY "$TOOLS/tools/deaditems.py" metadata.json $SCOPE $API_ROOTS --json 16-deaditems-api.json
step 17-deaditems-bins.txt $PY "$TOOLS/tools/deaditems.py" metadata.json $SCOPE --json 17-deaditems-bins.json
echo "$SHA" > "$OUT/REVISION"
echo "outputs for $SHA in $OUT"
# The endgame scorecard: rules, target crates, waves and the module -> crate map of crate-graph/rules/endgame.json.
# Without --enforce it never fails the run; with it, the run's status is the gate's.
echo "== 18-endgame.txt"
GATE=0
$PY "$TOOLS/metrics/endgame.py" metadata.json 13-modgraph.json "$REPO/crate-graph/rules/endgame.json" $WAVE $ENFORCE \
    --json 18-endgame.json > 18-endgame.txt || GATE=$?
cat 18-endgame.txt
exit $GATE
