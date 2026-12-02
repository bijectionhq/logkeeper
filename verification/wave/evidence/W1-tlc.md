# W1-tlc gate

- Commit: `4e5cd401430c57e417c78dd2f209e1e9f88a5d66`
- Host: `sachas-mini`
- Result: **passed**
- Logs: `verification/wave/.results/W1/4e5cd401430c57e417c78dd2f209e1e9f88a5d66/W1-tlc-us0fjwe2/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 1208.84 s | pass | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 0.23 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 16.44 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 366.64 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 123.47 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/119-stream-journal/run.py` | 0 | 1394.94 s | pass | `06.log` |

## Landing rebase verification

Study 119 reproduced all 10 legacy TLC baseline counts, including 2,116,120
distinct takeover states. The kernel run passed 12 baselines, reached 20
witnesses, and found the designated violations for 28 safety and two temporal
controls. The landing checkout's model, runner, shared WAL source, and Legacy
models match the full gate inputs.

The workspace and Lean checks were rerun on
`e6c05e6bb026a6fc5eeeb55db223dbae61f1a2e2` with Rust 1.94.1 and
`RUST_TEST_THREADS=1`. Rebase logs are in
`verification/wave/.results/W1/e6c05e6bb026a6fc5eeeb55db223dbae61f1a2e2/W1-tlc-final-rebase/`.

| Check | Result | Log |
| --- | --- | --- |
| `cargo test --locked --workspace --features testing` | 448 passed, 1 ignored | `10-cargo.log` |
| `lake build` | 51 jobs completed | `06-lake.log` |
| `python3 verification/lean/audit_axioms.py` | 3,618 theorems across 49 modules | `07-audit.log` |
| `python3 verification/link/run.py` | 44 equivalences, 49 controls | `08-link.log` |
| `python3 verification/119-stream-journal/run.py --lean-only` | 126 theorem reports, 10 controls, and the wire check passed | `09-study-lean.log` |

The eight legacy Verus areas and 108 controls were rerun on
`bd15280971d5e83cabc9bcdcb9dc7f9fa243b6d6`. The declared control
configurations and all archived source digests match the landing checkout.
The rerun log and manifests are in
`verification/wave/.results/W1/bd15280971d5e83cabc9bcdcb9dc7f9fa243b6d6/W1-tlc-rebase/`.

The landing rebase also includes the W2 authority and keeper additions. The
Rust workspace, Lean, link, and Verus inputs at `2d34b636` match source
commit `1c446bd918b7301ea96d4b20f7001f395d69806e`. Its workspace suite
and new authority and keeper checks passed. [W2 integrated gate](W2-types-keeper.md)

The source-matched W2 logs show that both file and memory reference activation
conformance cases passed. The split link registry passed 66 equivalences and
93 controls. The captured logs are in
`verification/wave/.results/W1/1c446bd918b7301ea96d4b20f7001f395d69806e/W2-shared-inputs/`.
