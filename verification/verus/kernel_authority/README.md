# Kernel authority

The harness loads the authority source used by `journal-history`. It checks strict
majorities, quorum intersection, the two ensembles required at a move, the zone
bound, the epoch and terminal rules, cut bounds, and the rank key.

| Control | Changed decision |
| --- | --- |
| NA1 | Drop the incoming ensemble from a move's voters. |
| NA2 | Permit an additional member in a zone. |
| NA3 | Permit another `End` and records after `End`. |

The `Prefix` and slice adapters supply the inputs used by the local rules. Chain
and payload agreement across keepers is the subject of the Lean system model.

The runner checks successful proof verification and the declared diagnostics for
each source mutation. The reported verification count is informational.
