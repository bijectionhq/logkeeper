#!/bin/sh
# land.sh: put this worktree's commits on origin/main, retrying until they land.
#
# usage (from inside a worktree, with your commits made):
#   sh /Users/sachaichbiah/code/logkeeper/tools/land.sh <gate command...>
# e.g. Logkeeper: sh .../tools/land.sh sh .githooks/pre-push
#      RTDB:      sh .../tools/land.sh dev/lint-vocabulary.sh
#
# Loop: fetch; rebase onto origin/main; the append-only VERIFY-DEBT.md is merged by keeping both sides automatically
# (PROOF-TASKS.md and CODEX-TASKS.md are edited in place, e.g. status lines, so their conflicts stop for a human); refuse conflict markers; run the gate; push. A push rejected because
# main moved is normal: it loops and tries again. It never force-pushes and never skips the gate.
#
# Exit 0: landed. Exit 2: a real code conflict needs you; resolve the listed files, `git add` them,
# `git rebase --continue`, then run land.sh again. Exit 3: the gate failed; fix and run again.
set -u
# RTDB's lint needs ripgrep; use the shared copy when it is not on PATH.
command -v rg >/dev/null 2>&1 || PATH=/private/tmp/claude-501/w4/bin:$PATH
gate="$*"
[ -n "$gate" ] || { echo "land.sh: give the gate command" >&2; exit 64; }
ledger() { case "$1" in VERIFY-DEBT.md|*/VERIFY-DEBT.md) return 0;; esac; return 1; }

union_resolve() {
  # Resolve every conflicted append-only ledger by keeping both sides; report anything else.
  rest=""
  for f in $(git diff --name-only --diff-filter=U); do
    if ledger "$f"; then
      base=$(mktemp); ours=$(mktemp); theirs=$(mktemp)
      git show ":1:$f" >"$base" 2>/dev/null || : >"$base"
      git show ":2:$f" >"$ours"
      git show ":3:$f" >"$theirs"
      git merge-file --union "$ours" "$base" "$theirs"
      cp "$ours" "$f"; rm -f "$base" "$ours" "$theirs"
      git add "$f"
    else
      rest="$rest $f"
    fi
  done
  [ -z "$rest" ] || { echo "land.sh: code conflict in:$rest" >&2; echo "resolve, git add, git rebase --continue, then rerun land.sh" >&2; exit 2; }
}

i=0
while [ $i -lt 30 ]; do
  i=$((i + 1))
  git fetch -q origin || { sleep 5; continue; }
  if ! git rebase -q origin/main >/dev/null 2>&1; then
    while [ -d "$(git rev-parse --git-path rebase-merge)" ] || [ -d "$(git rev-parse --git-path rebase-apply)" ]; do
      union_resolve
      GIT_EDITOR=true git rebase --continue >/dev/null 2>&1 || true
      # a rebase --continue that stops again leaves new conflicts: loop resolves ledgers or exits 2
      [ -n "$(git diff --name-only --diff-filter=U)" ] || [ -d "$(git rev-parse --git-path rebase-merge)" ] || [ -d "$(git rev-parse --git-path rebase-apply)" ] || break
    done
  fi
  if git grep -nE '^(<<<<<<<|=======|>>>>>>>)( |$)' HEAD -- ':!*.md' ':!*.markdown'; then
    echo "land.sh: conflict markers committed; fix them and rerun" >&2; exit 2
  fi
  if ! sh -c "$gate"; then echo "land.sh: gate failed: $gate" >&2; exit 3; fi
  if git push -q origin HEAD:main 2>/dev/null; then
    echo "land.sh: landed $(git log --oneline -1)"; exit 0
  fi
  echo "land.sh: main moved; retrying ($i)" >&2
  sleep 2
done
echo "land.sh: gave up after 30 attempts" >&2; exit 1
