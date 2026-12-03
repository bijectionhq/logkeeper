# W7-rust gate

- Commit: `2d3cf018a30393d730ad87fb4063ee27611d633f`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W7/2d3cf018a30393d730ad87fb4063ee27611d633f/W7-rust-jzm2ucim/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 1609.79 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 1.56 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 7.24 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_repair time_stamp kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 195.86 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 354.02 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::repair` | 0 | 10.70 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::placement` | 0 | 0.12 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::stamp` | 0 | 0.10 s | pass | `08.log` |
| `LK_DECIDE_TRACE=/Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/2d3cf018a30393d730ad87fb4063ee27611d633f/W7-rust-jzm2ucim/repair-decisions.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::simulation::repair --test-threads=1 --skip control_` | 0 | 15.93 s | pass | `09.log` |
| `LK_DECIDE_TRACE=/Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/2d3cf018a30393d730ad87fb4063ee27611d633f/W7-rust-jzm2ucim/repair-decisions.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::simulation::reconfigure --test-threads=1 --skip control_` | 0 | 12.18 s | pass | `10.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nr --test-threads=1` | 0 | 0.17 s | pass | `11.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nk --test-threads=1` | 0 | 1.02 s | pass | `12.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py` | 0 | 0.52 s | pass | `13.log` |
| `test -s /Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/2d3cf018a30393d730ad87fb4063ee27611d633f/W7-rust-jzm2ucim/repair-decisions.jsonl` | 0 | 0.00 s | pass | `14.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py /Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/2d3cf018a30393d730ad87fb4063ee27611d633f/W7-rust-jzm2ucim/repair-decisions.jsonl` | 0 | 0.23 s | pass | `15.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(Ballot\|idle_ms\|spare\|due\|majority)([^[:alnum:]_]\|$)\|(^\|[^[:alnum:]_])epoch(\(\))?[[:space:]]*(<\|>\|==\|!=\|\.(cmp\|partial_cmp)\()\|(<[[:space:]]+\|>[[:space:]]+\|==\|!=)[[:space:]]*([[:alnum:]_]+\.)?epoch([^[:alnum:]_]\|$)' -- src/stream/repair/pass.rs` | 1 | 0.01 s | pass | `16.log` |
| `git grep -nE 'JournalError::Fenced[[:space:]]*\{\|(^\|[^[:alnum:]_])(majority\|voters\|gov\|rank)[[:space:]]*\(\|(^\|[^[:alnum:]_])(Link\|KReply)::' -- src/stream/repair ':(exclude)src/stream/repair/decide.rs' ':(exclude)src/stream/repair/tests.rs'` | 1 | 0.01 s | pass | `17.log` |
| `git grep -nE 'match[[:space:]]+assessment\.decide\(' -- src/stream/repair/pass.rs` | 0 | 0.02 s | pass | `18.log` |

## Results

- Workspace Cargo passed 668 tests with one ignored. The Lean axiom audit checked 5,600 theorems.
- All 11 Verus areas passed. The runner rejected NR1–NR10, CS-S12, the required keeper controls, and NT1–NT3 at their declared proof checks.
- The linker accepted 110 equivalences and rejected 231 controls. Lean replay matched 24 model fixtures and 1,568 recorded Rust decisions and rejected the wrong-epoch control.
- Both policy scans and the verified decision dispatch check passed.

## Repair simulator mutation matrix

The Cargo library test binary at clean landed `2d3cf018` ran all eight tests covering scenarios 1–6. The baseline passed all eight. Separate runs selected each fault with `LK_REPAIR_MUTATION=NR1` through `NR10`. Each run completed all eight tests and failed at the assigned check. The registered `control_nr*` tests check the same failures.

| Mutation | Scenario | Observed failure |
| --- | --- | --- |
| NR1 `seal-before-spare` | 5 | Custody sent a Promise with no eligible spare. |
| NR2 `seal-at-max` | 6 | Restoration reported `Unknown` after the custody ballot collided with the Writer's epoch. |
| NR3 `silent-is-quiet` | 1 | Custody sent a Promise with one quiet Observe and a silent member. |
| NR4 `ignore-learners` | 1 | Custody sent a Promise while a learner was active. |
| NR5 `reseal-on-fenced` | 2 | Custody sent a second ballot after the Writer's certified seal fenced the first. |
| NR6 `fresh-epoch-on-unavailable` | 6 | Custody switched from epoch 2 to epoch 3 after losing installation replies. |
| NR7 `quorum-off-by-one` | 1 | Custody sent a Promise with only one quiet witness in a three-member ensemble. |
| NR8 `notfound-not-lost` | 6 | Repair reported the stream `Healthy` with a quarantined member. |
| NR9 `retired-not-lost` | 6 | Repair reported the stream `Healthy` with a retired member. |
| NR10 `domain-blind-spare` | 5 | Custody sent a Promise when the only spare shared a survivor's zone. |

Raw output is in `verification/wave/.results/W7/2d3cf018a30393d730ad87fb4063ee27611d633f/W7-rust-jzm2ucim/nr-sim/`.
