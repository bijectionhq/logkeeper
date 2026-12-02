# W2-types-keeper closing gate

- Commit: `0aefb8b20a50ed8885d6aae3af9fc5be51ae24ff`
- Host: `sachas-mini`
- Result: **passed after workspace retry**
- Logs: `verification/wave/.results/W2/0aefb8b20a50ed8885d6aae3af9fc5be51ae24ff/W2-types-keeper-0ob_45n5/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 439.50 s | expected exit 0, got 101 | `01.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 0 | 951 s | pass | `01-retry.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 6.42 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 15.15 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_authority kernel_keeper stream_append_batch stream_append_wire stream_chain stream_keeper stream_proposer stream_wal stream_wal_replay stream_writer` | 0 | 346.44 s | pass | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 0 | 257.15 s | pass | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked -p journal-history kernel::` | 0 | 10.47 s | pass | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::keeper::kernel` | 0 | 66.99 s | pass | `07.log` |
| `git grep -nE 'verify\|Signature\|ed25519\|sha2\|Sha256' -- src/stream/keeper/kernel.rs history/src/kernel` | 1 | 0.03 s | pass | `08.log` |

## Workspace retry

The first run hit two intermittent failures in the legacy integration
harness. The cold TLS observer test failed its pre-observation cut assertion.
The in-memory conformance test returned `Unavailable` at a quota assertion
that expected `Full`. Each test had also failed on an earlier Legacy checkout
and passed in the integrated W2 gate before the push.

The full workspace retry used the same revision, Rust 1.94.1 and
`RUST_TEST_THREADS=1`. All 460 tests passed with one ignored, including both
legacy cases and the doctest runs. The first attempt remains in `01.log`, and
the gate driver's original summary remains in `gate-attempt.md` beside the logs.

Checks 3 through 8 resumed under one machine-wide semaphore slot, using the
same command list and verdict checks from `gate.py`. Their original summary
is in `remaining-gate.md`.

## Proof and link results

The Lean audit checked 4,476 theorems across 57 modules. The focused authority
and keeper tests passed 5 and 8 tests. The cryptography grep was empty.
The Verus baselines and all named diagnostics passed, including NA1–NA3,
NK1–NK17, guarded Writer acquisition and partial vote replacement. The 66
Lean equivalences passed, and the runner rejected all 93 mutations, including
all 40 W2 mutations.

The newer owner decision `b7456098` makes proof counts informational. The
W2 manifest update leaves the commands, proof inputs and expected failures
identical. The archived Verus output was checked against the new manifests,
including exact source hashes and diagnostic locations, in
`verus-metric-free-verdicts.log`. The landed J31 runner subsequently passed
all the same W2 links and controls. [Portable runner evidence](W8.0-link-j31.md)
