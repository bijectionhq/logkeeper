# W7 time_stamp gate

- Commit: `076363e30a4703eea251199fd1e9b9048cb19960`
- Result: **passed**
- Worktree changes: none
- Checklist: `J19`, `D1.time_stamp.accept_bound`
- Command: `python3 verification/verus/run.py --verus "$LK_TOOLS/verus" time_stamp` under the wave semaphore

The harness imports the production [`history/src/stamp.rs::accept_bound`](../../../history/src/stamp.rs#L28). The runner's input hashes match the files at the tested commit. The area and both production mutations landed in `17a2e7c6`.

| Verus case | Result | Diagnostic in `accept_bound` |
| --- | --- | --- |
| Baseline | 8 verified | Clean |
| `NT1-accept-f-stamps` | Rejected as declared | `invariant not satisfied before loop` at the outer loop's `members.len() > f` invariant |
| `NT1-count-duplicate-keeper` | Rejected as declared | `invariant not satisfied at end of loop body` at the inner loop's distinct-keeper invariant |

The `accept_bound` body had no async, runtime, clock, filesystem, or network references. The area and its production input had no `assume` or `external_body`. The tested SHA is an ancestor of `origin/main`, and the area, runner, and production inputs matched `origin/main` when this evidence was published.
