# Kernel authority

The harness loads the authority source used by `journal-history`. It checks strict
majorities, quorum intersection, the two ensembles required at a move, the zone
bound, the epoch and terminal rules, cut bounds, and the rank key.

| Control | Changed decision |
| --- | --- |
| NA1 | Drop the incoming ensemble from a move's voters. |
| NA2 | Permit an additional member in a zone. |
| NA3 | Permit another `End` and records after `End`. |
| `majorities-intersect` | Treat a tie as a quorum, allowing disjoint quorums. |
| `exactly-one-slot` | Write the replacement to another slot. |
| `seal-epoch-increases` | Admit a Seal at the current epoch. |
| `reconfigure-keeps-epoch` | Admit a Reconfigure that advances the epoch. |
| `end-keeps-epoch` | Admit an End that advances the epoch. |
| `cut-of-valid` | Swap a prefix’s record count and link count. |
| `rank-prefix-order` | Rank histories without their entry count. |
| `named-ensembles-complete` | Drop the first possible move from a reply. |

The cut composition law takes a log whose links sit at their record heads and
proves that the shipped cut calculation passes the shipped bounds check. The
rank law takes two comparable prefixes at the same ballot. Each reply fold
starts at the known ensemble and emits every incoming ensemble in order.

The runner checks successful proof verification and the declared diagnostics for
each source mutation. The reported verification count is informational.
