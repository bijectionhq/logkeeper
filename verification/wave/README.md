# Kernel wave gates

> **Status.** These gates belong to the kernel wave that preceded the endgame hard cutover.
> Their workstreams (`W1` to `W10`, `S`, `R`, `Phase3`) and absent-name lists predate
> `docs/endgame/SPEC.md` revision 3, so several still name the pool manager, the custodian,
> `Guard` and single archive `root`/`hints/` objects. They are not restated yet and do not
> gate the endgame code, whose compile pass has only begun. The endgame milestones and their
> status are in [`docs/endgame/README.md`](../../docs/endgame/README.md) §H.

Run the host probe from a wave worktree and set the Cargo environment from the lane brief.
The probe checks for at least 30 GiB free under `$HOME`. `LK_TOOLS` defaults to
`$HOME/code/codesign-agents/tools` on sachas-mini-2. Set `LK_TOOLS`, `LAKE`, `VERUS_Z3_PATH`,
and `JAVA_BIN` or `JAVA_HOME` when the tools live elsewhere.

```sh
bash verification/wave/probe.sh
python3 verification/wave/gate.py W8.0
python3 verification/wave/gate.py W8.0 legacy
python3 verification/wave/gate.py W3 engine --list
```

Omit the step to run a workstream's combined gate. The registration in `gates.py` contains
standalone steps for split lanes. `S` runs the switch gate, `R` runs retirement, and `Phase3`
runs the evidence-complete gate. Each gate includes the G.1 global checks. Use `W8.0 global`
for the W8.0 global checks alone. W8.0 runs Study 119's Lean theorem and mutation checks at
launch and selects `audit_axioms.py` once it lands.

Heavy commands, including runners that invoke Cargo, Lake, Verus or TLC internally, go through
`$HOME/code/lk-kernel-wave/heavy.sh` when that semaphore exists. A runner that acquires its own
slot, such as the contract history replay, runs directly. On the shared Mac, `RUST_TEST_THREADS=1`
serializes the workspace harness and avoids overlapping durable-keeper tests within a run.
The runner checks Cargo's
actual test summaries and requires at least one executed test per invocation. Empty bins and
doctest suites can accompany a suite that executed tests. Named Rust controls must pass their
specific tests, which assert the expected rejection. Verus, Lean and TLC control runners
validate each mutation at its declared diagnostic, theorem or invariant. The gate uses their
exit status.

The switch and retirement gates run the two simulation shards sequentially. The evidence-complete
gate runs replay shards `1/3`, `2/3` and `3/3` sequentially. Those gates require the workstreams'
new verification runners, including the Phase 3 inventory check at
`verification/wave/check_inventory.py`. The retirement check in `absent_names.py` scans the
tracked paths and scoped source names in E1–E45. W9 uses its adapter checkout through `RTDB_ROOT` and
`LOGKEEPER_RTDB_GATE`. The adapter's runner receives the exact Logkeeper SHA and owns its Cargo
and DST commands. The power-cut qualification is performed separately by a human.

## Evidence

The summary is `verification/wave/evidence/<W>-<step>.md`, or `<W>.md` when the step is omitted.
It records the tested HEAD and host, the actual command, exit code, elapsed time and verdict for
each command. A gate measured after the implementation commit can be landed in a follow-up evidence
commit that names the tested source SHA. Full command output is saved in
`verification/wave/.results/<W>/<sha>/<run>/` on the host. A retry gets a fresh log directory.
Commit the passing summary and retain the full logs locally.
