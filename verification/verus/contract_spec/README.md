# Contract decisions

The harness imports the executable decision functions and committed log
from `contract/src/spec.rs`. Both reference journals and the Rust history
checker use those functions.

The laws cover same-epoch ownership, byte equality with the original epoch,
single-record limits, termination, the monotone floor and genesis reuse.
They prove that a successful log append adds a contiguous suffix, an ended
log keeps its prefix, and a refusal prevents a success effect. A page
matches the committed positions and bytes for its reported cut. An
acknowledged view reports an epoch and tenure witnessed by its seal
history, or omits both. Seal installation preserves strict epoch order,
so a witnessed epoch also meets the Lean model's latest-seal bound. The
quota fold relates the batch byte total to every successive prefix.

```sh
python3 verification/verus/run.py --verus "$LK_TOOLS/verus" contract_spec
```

Run `python3 verification/verus/contract_spec/reference_controls.py` from a
committed snapshot to apply the same source mutations in a scratch checkout.
Each mutation must reach and fail the named reference test.

The gate requires a successful Verus baseline and the declared diagnostic
for each source mutation. The runner schema still requires a proof-count
field, so this area sets it to zero.
