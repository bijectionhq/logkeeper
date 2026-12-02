# W7-lean gate

- Commit: `b7420d3de505e2d36d07f435fbd3622672e67a31`
- Host: `sachas-mini`
- Result: **passed** after the Custody retry
- Worktree changes: none
- Logs: `verification/wave/.results/W7/b7420d3de505e2d36d07f435fbd3622672e67a31/W7-lean-la8ppiis/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 370.84 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 2.86 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 19.22 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 699.39 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 465.64 s | pass | `05.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build Logkeeper.Takeover Logkeeper.Liveness Logkeeper.Time` | 0 | 0.29 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_w7_lean_controls.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 40.53 s | pass | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/run_decide_replay.py` | 0 | 0.65 s | pass | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py --scenario custody` | 1 | 120.47 s | writer baseline timed out | `09.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py --scenario custody` | 1 | 150.73 s | writer baseline timed out | `09-retry.log` |
| `JAVA_BIN=/Users/sachaichbiah/.local/share/mise/installs/java/temurin-21/bin/java /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py --scenario custody` | 0 | 478.57 s | pass | `09-native.log` |

## Closing verdicts

The registered gate and both Custody retries ran from the same clean commit after it landed on `origin/main`. The first two Custody attempts reached TLC’s 120-second writer-case timeout with the x86 Java runtime. The passing retry used the existing `JAVA_BIN` override for the ARM-native Temurin 21 runtime. It checked the same model with the same constants, properties, and time limits.

- Both NT1/L variants, accepting `f` stamps and accepting duplicate keepers, failed first at TM1 `stamp_bound_sound`. NK10/L and NK13/L both failed first at the LV6 witness `fresh_spare_admits_custody`.
- `run_decide_replay.py` invoked `lake exe decide_replay`, matched all 24 fixtures, and rejected the wrong epoch.
- Custody passed the writer, idle restoration, no-spare, and fair-writer restoration baselines. Its five controls reached the intended quiet fencing, confinement, no-duel, chain bound, and eventual restoration violations.
- Workspace Cargo passed 508 tests with one ignored, including H4 and both H8 cases. The full Lean audit checked 5,570 theorems across 78 modules. The eight legacy Verus area verdicts matched the pre-push run. The link gate passed all 82 registered equivalences and rejected 175 controls.
