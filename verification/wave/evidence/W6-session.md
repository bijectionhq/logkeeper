# W6-session gate

- Commit: `4a3fbf0fc22839a592379965bbb1f3edf35e20cb`
- Observed `origin/main` at gate start: `2ecb9356296a03260a5e7ccdedfa693f71d7ce3a`
- Worktree changes: none
- Host: `sachas-mini-2`
- Result: **passed for the landed source slice**
- Logs: `verification/wave/.results/W6/4a3fbf0fc22839a592379965bbb1f3edf35e20cb/W6-session-1_r_9iph/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | — | pass on clean same-commit retry | `01-retry.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 1138.69 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 7.33 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 270.45 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 390.09 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::writer::session` | 0 | 17.86 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::selftest` | 0 | 88.04 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::testing::next::conformance` | 0 | 63.87 s | pass | `08.log` |
| `git grep -nE 'JournalError::Fenced[[:space:]]*\{\|(^\|[^[:alnum:]_])(majority\|voters\|gov\|rank)[[:space:]]*\(\|(^\|[^[:alnum:]_])(Link\|KReply)::' -- src/stream/writer/session.rs` | 1 | 0.01 s | pass | `09.log` |

The full workspace retry passed 665 tests with 1 ignored, including the seeded End race. It started with `Worktree changes: none` while `origin/main` was `c16996524a5cf731e81cfef682b804ffb307ebb8`. The initial workspace run and its End-race failure remain in `01.log`. The other eight rows are from the registered run on the same clean landed commit.

This evidence covers the landed writer and harness, including positive certificate recovery after majority loss. H9’s certificate-store suppression and persisted-forgery cases await the keeper hooks.
