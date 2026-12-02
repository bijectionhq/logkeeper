# Keeper transition

The harness loads the production ballot, request and reply representations and
checks `step` by request arm. It checks lifecycle routing, authorizations, replies,
and state deltas. The Join and Accept contracts are on the functions that return
those deltas. `KeeperView` implements `StepLog` in the same source that runs
under Cargo. Verus checks the slice `LogView`, the adapter's log reads, and
its Accept scan. A successful Accept establishes the shared authority
`spec_valid_next` predicate for every added link against the prefix that
precedes it. The scan also checks that no record follows `End`. The storage
boundary supplies the contiguous entry view and the payload byte reads.

The joint U3 Promise contract admits any tenure at the genesis quiet ceiling.
Before that ceiling, Custody waits and a Writer may proceed if its guard admits.
The controls cover early admission and a Writer request that waits beyond the
ceiling.

The production controls include NK1–NK17 from the unified design and individual
mutations for KK5, KK6, KK9, KK13, KK14 and KK15. Each changes executable source.
The Verus runner checks the diagnostic at the affected function. The caller supplies the authenticated identity class, idle duration,
and disk reserve status.

The runner checks successful proof verification and the declared diagnostics for
each source mutation. The reported verification count is informational.
