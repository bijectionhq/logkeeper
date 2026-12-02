# W7-rust gate

- Commit: `142b918907eac526453744d410f9819b0212abd1`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W7/142b918907eac526453744d410f9819b0212abd1/W7-rust-nvy96pue/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `cargo test --locked --workspace --features testing` | 0 | 890.27 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/.elan/bin/lake build` | 0 | 53.82 s | pass | `02.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 8.17 s | pass | `03.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_repair time_stamp kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 431.13 s | pass | `04.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 563.17 s | pass | `05.log` |
| `cargo test --locked --features testing --lib -- stream::repair` | 0 | 23.13 s | pass | `06.log` |
| `cargo test --locked --features testing --lib -- stream::placement` | 0 | 0.16 s | pass | `07.log` |
| `cargo test --locked --features testing --lib -- stream::stamp` | 0 | 0.10 s | pass | `08.log` |
| `LK_DECIDE_TRACE=/private/tmp/logkeeper-w7-rust-closing.xKNhQx/source/verification/wave/.results/W7/142b918907eac526453744d410f9819b0212abd1/W7-rust-nvy96pue/repair-decisions.jsonl cargo test --locked --features testing --lib -- stream::keeper::simulation::repair --test-threads=1 --skip control_` | 0 | 30.13 s | pass | `09.log` |
| `LK_DECIDE_TRACE=/private/tmp/logkeeper-w7-rust-closing.xKNhQx/source/verification/wave/.results/W7/142b918907eac526453744d410f9819b0212abd1/W7-rust-nvy96pue/repair-decisions.jsonl cargo test --locked --features testing --lib -- stream::keeper::simulation::reconfigure --test-threads=1 --skip control_` | 0 | 31.80 s | pass | `10.log` |
| `cargo test --locked --features testing --lib -- control_nk1 --test-threads=1` | 0 | 1.67 s | pass | `11.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py` | 0 | 3.35 s | pass | `12.log` |
| `test -s /private/tmp/logkeeper-w7-rust-closing.xKNhQx/source/verification/wave/.results/W7/142b918907eac526453744d410f9819b0212abd1/W7-rust-nvy96pue/repair-decisions.jsonl` | 0 | 0.01 s | pass | `13.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py /private/tmp/logkeeper-w7-rust-closing.xKNhQx/source/verification/wave/.results/W7/142b918907eac526453744d410f9819b0212abd1/W7-rust-nvy96pue/repair-decisions.jsonl` | 0 | 0.26 s | pass | `14.log` |
| `/Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/wave/check_sources.py repair-size` | 0 | 0.04 s | pass | `15.log` |

## Closing verdicts

- All 15 registered commands passed from a clean checkout of the landed release. The commands held one wave semaphore slot. The launcher waited for 30 GiB free before starting each heavy command.
- Workspace Cargo passed 637 tests with one ignored, including both H3 cases and the native signed-keeper repair of a parked stream. The Lean axiom audit checked 5,579 theorems across 78 modules.
- Verus verified 28 repair functions, eight stamp functions, and 133 keeper functions. NR1–NR10, both NT1 mutations, NK10, and NK13 failed at their declared proof checks. The linker accepted 109 equivalences and rejected 229 controls at their declared theorems.
- Lean matched the 24 model fixtures and 1,549 decisions recorded by the two registered Rust simulation commands. It rejected the wrong-epoch control. The separate targeted trace also included the two topology controls, for 1,553 matched decisions.
- The repair pass delegates policy to `Assessment::decide`, which calls the verified `decide`. The pass contains no ballot, epoch comparison, idleness, spare, or quorum policy. The registered size check counted 139 nonblank, non-comment lines.
