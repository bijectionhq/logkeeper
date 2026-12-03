# W6 proposer verification after the SPEC revision 3 cutover

- Commit: `2580f1fcf20ff8e91f0a0046f2df62b8b4f83dce`
- Observed `origin/main`: `2580f1fcf20ff8e91f0a0046f2df62b8b4f83dce`
- Worktree changes: none
- Host: `sachas-mini`
- Result: **failed**
- Logs: `verification/wave/.results/W6/2580f1fcf20ff8e91f0a0046f2df62b8b4f83dce/W6-machines-rust-hb9lerix/`

| Command | Exit | Duration | Outcome | Log |
| --- | ---: | ---: | --- | --- |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --workspace --features testing` | 101 | 1.24 s | expected exit 0, got 101 | `01.log` |
| `cd verification/lean && /Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.elan/bin/lake build` | 0 | 25.34 s | pass | `02.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/lean/audit_axioms.py` | 0 | 14.23 s | pass | `03.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus kernel_seal kernel_holder kernel_outcome stream_proposer stream_append_batch stream_append_wire stream_chain stream_keeper stream_wal stream_wal_replay stream_writer` | 1 | 14.44 s | expected exit 0, got 1 | `04.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh /Users/sachaichbiah/.local/share/mise/installs/python/3.13/bin/python3 verification/link/run.py --lake /Users/sachaichbiah/.elan/bin/lake` | 1 | 0.07 s | expected exit 0, got 1 | `05.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::seal` | 101 | 1.09 s | expected exit 0, got 101 | `06.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::holder` | 101 | 0.87 s | expected exit 0, got 101 | `07.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::observe` | 101 | 0.42 s | expected exit 0, got 101 | `08.log` |
| `/Users/sachaichbiah/code/lk-kernel-wave/heavy.sh cargo test --locked --features testing --lib -- stream::proposer::outcome` | 101 | 0.39 s | expected exit 0, got 101 | `09.log` |
| `git grep -nE '(^\|[^[:alnum:]_])(async\|tokio\|Arc)([^[:alnum:]_]\|$)' -- src/stream/proposer/seal.rs src/stream/proposer/holder.rs src/stream/proposer/observe.rs src/stream/proposer/outcome.rs` | 1 | 0.02 s | pass | `10.log` |


The workspace and four focused Cargo commands halted on the checked-in
lockfile before compilation. The bundled Verus command verified Seal and
Holder, then halted while type-checking the keeper and history ghost code
mounted by Outcome. The shared link registry still requires the retired
two-majority choice and learner barrier equivalences. The workspace Lean
build, axiom audit, and proposer thinness check passed.

The independent W6 Verus invocation passed `kernel_seal`, `kernel_holder`,
and `stream_proposer` and rejected 22 production mutants, including all
four Extend controls. The scoped link driver used the standard translator,
Lean kernel and axiom audit, and control runner for the four W6 areas. It
proved 11 equivalences and rejected 20 mutants at the same clean commit.
These scoped checks did not exercise the shared link registry.

A diagnostic build with the lockfile and six shared compile prerequisites
applied in a scratch copy passed all 10 proposer tests. The Outcome area
also verified and rejected nine mutants in scratch using the exact shipped
`Record` and `KReply` declarations without the surrounding transition
code. These scratch runs are diagnostic only.
