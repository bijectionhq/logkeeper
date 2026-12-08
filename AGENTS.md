# Agents

**Before doing any task, pull and sync your tree to upstream `main`: run `git fetch origin`, then rebase your branch onto `origin/main` (or create your worktree from freshly fetched `origin/main`). Never read, audit or change a stale checkout.**

## When disk space runs low

When local free disk space drops below 10 GB, do not stop or wait: launch a
subagent whose only job is to make space aggressively on the local disk, then
continue. It deletes regenerable output first (build `target/` directories,
`.lake` builds, caches, `node_modules`, stale logs), then clean worktrees whose
commits are already on `origin/main`. It never deletes source, unpushed
commits, uncommitted work, or another session's running worktree.
