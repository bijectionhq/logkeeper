# W2-types-keeper gate

- Commit: `1882406e646db898253148f6a87b4debc22e252a`
- Host: `sachas-mini`
- Result: **passed**
- Worktree changes: none
- `origin/main` at gate start: `781acf227207e6ed827a17f088aff0779e9c2e64`
- `origin/main` at gate completion check: `87ffcf1df8f3466a72cf4dca92a47f1e72db8199`
- Logs: `verification/wave/.results/W2/1882406e646db898253148f6a87b4debc22e252a/W2-types-keeper-gwts5v5o/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 649.96 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.24 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 14.81 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_authority kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 957.04 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 227.95 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | 0.27 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | 0 | 0.38 s | pass | `07.log` |
| `git grep -nE 'verify\|Signature\|ed25519\|sha2\|Sha256' -- src/stream/keeper/kernel.rs history/src/kernel` | 1 | 0.03 s | pass | `08.log` |

## Clean post-land verification

A detached checkout at `1882406e` contained the landed W2 code and final Verus
manifests. `git status --porcelain=v1 --untracked-files=all` was empty at gate
start. The tested commit was verified as an ancestor of `origin/main` before
and after the run. The gate used Rust 1.94.1 with `RUST_TEST_THREADS=1`.

The workspace passed 461 tests with one ignored. The focused filters passed
5 authority and type tests and 8 keeper tests. The Lean audit checked 5,490
theorems across 77 modules. Verus passed the baselines and rejected every
required mutation at its declared diagnostic. The linker passed 73
equivalences and rejected 107 mutations at their named proofs, including all
40 W2 mutations. The kernel cryptography grep returned no matches.

The first clean attempt hit a legacy timed-original test that returned
`Unavailable`. All other checks passed on that attempt. The reported passing
run reran all eight commands from the same commit after the checkout was reset
and checked clean. Both attempts and their preflight records are archived
beside the passing logs.
