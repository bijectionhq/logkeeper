# Contract decisions

The harness imports the shipped contract decisions, committed delta dispatch,
observation checks and uncertain append fold from `contract/src/spec.rs`
and its kernel modules. The memory reference, file reference and Rust
history checker share these operations.

- `decision.rs` returns the ordered refusals and the optional successful
  change. Its inputs describe the committed state, overlap and record sizes.
- `delta.rs` checks the resulting update against the exact projected next
  state. It preserves the committed prefix and the strict seal order.
- `observation.rs` checks the reported cut, seal, retained byte count and
  borrowed page records for each observation mode.
- `effects.rs` computes the successive admissible append positions by folding
  the same one-record decisions. A refusal terminates the fold.

The Rust adapter forms these inputs from `Bytes` and the public contract types.
It borrows full record bytes for content equality and materializes each
approved change from the original records. The seven scalar equivalences
link to `Logkeeper.Contract.Spec.Scalar`. The whole definitions use explicit
representations for byte projections and journal deltas.

The laws cover same-epoch ownership, byte equality with the original epoch,
single-record limits, termination, the monotone floor and genesis reuse.
They prove that a successful log append adds a contiguous suffix, an ended
log keeps its prefix, and a refusal prevents a success effect. A page
matches the committed positions and bytes for its reported cut. An
acknowledged view reports an epoch and tenure witnessed by its seal
history, or omits both. Seal installation preserves strict epoch order,
so a witnessed epoch also meets the Lean model's latest-seal bound. The
quota fold relates the batch byte total to every successive prefix.
The reference read refuses strictly below its committed floor and returns
that floor. A competing Writer's quiet refusal returns the requested guard
duration while both the request and genesis quiet thresholds remain unmet.

```sh
python3 verification/verus/run.py --verus "$LK_TOOLS/verus" contract_spec
```

Run `python3 verification/verus/contract_spec/reference_controls.py` from a
committed snapshot to apply R1–R6 in a scratch checkout. Each of these
mutations must reach and fail the named reference test. The additional
controls cover session ownership, the End size, ended genesis reuse, the quiet
and read boundaries, and the composed paths at their declared Verus obligations.

The gate requires a successful Verus baseline and the declared diagnostic
for each source mutation. The runner schema still requires a proof-count
field, so this area sets it to zero.
