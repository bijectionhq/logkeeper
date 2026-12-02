# Keeper transition

The harness loads the production ballot, request and reply representations and
checks `step` by request arm. It checks lifecycle routing, authorizations, replies,
and state deltas. The Join and Accept contracts are on the functions that return
those deltas. The verified step is parameterized by reads from `StepLog`. The
Cargo implementation obtains the read facts through `LogView`, including committed
ends, prefix interpretation and the validation of overlapping and new entries.
The focused Rust tests exercise that adapter and the leaf/body deltas.

The joint U3 Promise contract admits any tenure at the genesis quiet ceiling.
Before that ceiling, Custody waits and a Writer may proceed if its guard admits.
The controls cover early admission and a Writer request that waits beyond the
ceiling.

The production controls are NK1–NK17 from the unified design. Each changes the
executable source and must violate the affected function's contract under the
Verus runner. The caller supplies the authenticated identity class, idle duration,
and disk reserve status.

The runner checks successful proof verification and the declared diagnostics for
each source mutation. The reported verification count is informational.
