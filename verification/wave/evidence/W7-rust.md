# W7-rust gate

- Commit: `ddbd06c088e665b240e659668b6fa37fdd79bfd7`
- Host: `sachas-mini-2`
- Result: **passed**
- Worktree changes: none
- Logs: `verification/wave/.results/W7/ddbd06c088e665b240e659668b6fa37fdd79bfd7/W7-rust-ijjpj6ge/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 2555.66 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 10.54 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 7.53 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_repair time_stamp kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 268.82 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 394.04 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::repair` | 0 | 11.80 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::placement` | 0 | 0.17 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::stamp` | 0 | 0.12 s | pass | `08.log` |
| `LK_DECIDE_TRACE=/Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/ddbd06c088e665b240e659668b6fa37fdd79bfd7/W7-rust-ijjpj6ge/repair-decisions.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::simulation::repair --test-threads=1 --skip control_` | 0 | 87.53 s | pass | `09.log` |
| `LK_DECIDE_TRACE=/Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/ddbd06c088e665b240e659668b6fa37fdd79bfd7/W7-rust-ijjpj6ge/repair-decisions.jsonl /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::simulation::reconfigure --test-threads=1 --skip control_` | 0 | 15.26 s | pass | `10.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nr --test-threads=1` | 0 | 0.18 s | pass | `11.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- control_nk --test-threads=1` | 0 | 1.07 s | pass | `12.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py` | 0 | 2.61 s | pass | `13.log` |
| `test -s /Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/ddbd06c088e665b240e659668b6fa37fdd79bfd7/W7-rust-ijjpj6ge/repair-decisions.jsonl` | 0 | 0.01 s | pass | `14.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py /Users/sachaichbiah/code/kernel-wave/w7-repair/verification/wave/.results/W7/ddbd06c088e665b240e659668b6fa37fdd79bfd7/W7-rust-ijjpj6ge/repair-decisions.jsonl` | 0 | 2.78 s | pass | `15.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(Ballot\|idle_ms\|spare\|due\|majority)([^[:alnum:]_]\|$)\|(^\|[^[:alnum:]_])epoch(\(\))?[[:space:]]*(<\|>\|==\|!=\|\.(cmp\|partial_cmp)\()\|(<[[:space:]]+\|>[[:space:]]+\|==\|!=)[[:space:]]*([[:alnum:]_]+\.)?epoch([^[:alnum:]_]\|$)' -- src/stream/repair/pass.rs` | 1 | 0.01 s | pass | `16.log` |
| `git grep -nE 'JournalError::Fenced[[:space:]]*\{\|(^\|[^[:alnum:]_])(majority\|voters\|gov\|rank)[[:space:]]*\(\|(^\|[^[:alnum:]_])(Link\|KReply)::' -- src/stream/repair ':(exclude)src/stream/repair/decide.rs' ':(exclude)src/stream/repair/tests.rs'` | 1 | 0.02 s | pass | `17.log` |
| `git grep -nE 'match[[:space:]]+assessment\.decide\(' -- src/stream/repair/pass.rs` | 0 | 0.01 s | pass | `18.log` |

## Audit results

- Workspace Cargo passed 664 tests with one ignored. The Lean axiom audit checked 5,579 theorems. The linker accepted 110 equivalences and rejected 231 controls at their declared theorems.
- `stream_repair` verified the shipped `spare` and `fits`. NR1–NR10 and the CS-S12 mutation failed at their declared proof checks. The simulator also excluded both Departed and Gone keeper rows.
- `time_stamp` verified canonical statement encoding, exact authenticated members, and the interval extrema. Both NT1 controls, both NT2 bounds mutations, and the NT3 member-substitution mutation failed at their declared checks.
- The simulator controls NR1–NR10, NK5, NK6, NK8, NK10, and NK13 observed the expected failures. Lean matched 24 model fixtures and 1,549 decisions recorded from the Rust simulations, and rejected the wrong-epoch control.
- Both policy scans returned no matches. The dispatch scan found `Repairer::act` matching `Assessment::decide`.
