# W2-types-keeper gate

- Commit: `1c446bd918b7301ea96d4b20f7001f395d69806e`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W2/1c446bd918b7301ea96d4b20f7001f395d69806e/W2-types-keeper-zr_bd4p5/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 243.83 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 9.12 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 8.22 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_authority kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 190.24 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 151.64 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | 3.44 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | 0 | 0.22 s | pass | `07.log` |
| `git grep -nE 'verify\|Signature\|ed25519\|sha2\|Sha256' -- src/stream/keeper/kernel.rs history/src/kernel` | 1 | 0.02 s | pass | `08.log` |

## Coverage and landing

- Workspace Cargo passed 460 tests with one ignored. The focused authority and keeper filters passed 5 and 8 tests respectively.
- Lean audited 3,618 theorems across 49 modules. The link gate passed all 66 equivalences and rejected 93 controls at their named proofs, including all 40 W2 controls.
- Verus passed the 21-function authority and 41-function keeper baselines. It rejected NA1–NA3, NK1–NK17, the guarded-Writer control, and the partial vote replacement control at their expected diagnostics.
- The rebase to `8f46590447f6c628d11e64f7fd54cc48286ee6c6` added only upstream gate evidence. All checked source files are byte-identical to the gated commit.
