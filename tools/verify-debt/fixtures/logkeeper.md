| SHA | Change | Checks run | Checks owed |

|---|---|---|---|
| `d7c84aeb` | refactor(stream): node certificate identity below kwire and transport | none recorded in the commit; the full gates of waves 1–4 ran over this code | nothing |
| `ec241d43` | docs(crate-graph): boundary fixes 1, 3 and 4 done, new metrics | crate-graph docs, rules and tests | nothing |
| `c8f23f46` | docs(crate-graph): the endgame crate graph as a measured target | crate-graph docs, rules and tests | nothing |
| `0b4db883` | wave 5: net facade; `Transport` leaves `kwire` | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo check -p logkeeper-net --no-default-features`; `cargo test -p logkeeper-net -p logkeeper-server -p logkeeper --all-features` |
| `859266e5` | wave 5: crate-graph R7b namespaces and R8c declared API | `run.py --static`; `run.sh --enforce endgame` (runs the new code on the real tree). Built: no | `python3 -I tools/crate-graph/tools/test_endgame.py` and the other `tools/crate-graph` tests |
| `d993ef68` | wave 5: proto facade with `wire` and `kwire` namespaces; hint re-exports removed | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p logkeeper-proto -p logkeeper-net -p logkeeper-server --all-features`; `cargo fuzz build segment_wire` |
| `c0dbc8e8` | wave 5: keeper, server, history, law and test kit facades | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test --workspace --all-features`; `cargo build --manifest-path contract/replay/Cargo.toml`; `cargo fuzz build`; `python3 verification/verus/run.py` (full Verus: law's modules are private now) |
| `8ee42e2d` | wave 5: keyhome cycle broken, metrics at the root, R5b exemption | `run.py --static`; `run.sh --enforce endgame`. Built: no | `cargo check --workspace --all-targets --all-features`; `cargo test -p keyhome --all-features` |
## Lean final pass: `K_S` lifecycle and TERM-v1

Written without running Lean (owner directive). From `verification/lean`, run:

1. `lake build` (it must also build `Logkeeper.Streams.Ideal`, which runs with `warningAsError`);
2. `python3 audit_axioms.py`: no `sorry`, `admit` or `axiom`; every theorem depends only on `propext`,
   `Classical.choice` and `Quot.sound`;
3. `python3 audit_axioms.py --selftest`: prints the NX1 rejection;
4. `python3 Logkeeper/Streams/run_ideal_controls.py`: the cross-database control still fails where it should.
