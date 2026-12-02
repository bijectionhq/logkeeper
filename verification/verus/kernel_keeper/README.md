# Keeper transition

The harness loads the production ballot, request and reply representations and the
decision functions called by the keeper transition. It can exercise the rules
without I/O or transport state. The contracts cover the Promise effect, the Accept
span, cut, floor and vote installation checks, exact byte equality, and the monotone
Trim result. Cargo tests exercise those rules with `LogView` and the retained-prefix
and leaf/body deltas.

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
