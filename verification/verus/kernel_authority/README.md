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
| `exactly-one-slot` | Drop another slot during replacement. |
| `seal-epoch-increases` | Admit a Seal at the current epoch. |
| `reconfigure-keeps-epoch` | Admit a Reconfigure that advances the epoch. |
| `end-keeps-epoch` | Admit an End that advances the epoch. |
| `cut-of-valid` | Swap a prefix’s record count and link count. |
| `rank-prefix-order` | Rank histories without their entry count. |
| `named-ensembles-complete` | Drop the first possible move from a reply. |

The history audit checks the shared authority behavior through these controls.

| Control | Named Verus law |
| --- | --- |
| NV6 | `a_seal_raises_the_epoch` |
| `reconfigure-keeps-epoch`, `end-keeps-epoch` | `reconfigure_and_end_keep_the_epoch` |
| NV7 | `a_reconfigure_changes_exactly_one_slot` |
| NV9 | `no_zone_holds_more_than_f` |
| `after-end-accepts-a-second-end` | `after_end_only_seal_or_reconfigure_at_its_size` |
| NV11 | `the_epoch_of_a_record_is_the_last_link_strictly_before_it` |

The epoch lookup proof characterizes the last link strictly before a record,
including repeated link positions. The executable law applies that result to
`epoch_at`. The authenticated enrollment rule and its NV7 control live in
`history_rules`.

The cut composition law takes a log whose links sit at their record heads and
proves that the shipped cut calculation passes the shipped bounds check. The
rank law takes two comparable prefixes at the same ballot. Each reply fold
starts at the known ensemble and emits every incoming ensemble in order.

The runner checks successful proof verification and the declared diagnostics for
each source mutation. The reported verification count is informational.
