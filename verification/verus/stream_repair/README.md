# Stream repair

The harness includes the shipped repair policy in `src/stream/repair/decide.rs`.

- The trigger chooses the first due slot in governing order. Lost copies,
  retirement, rotation, and the lane timeout each have a separate status.
- A lost quorum or lack of a valid destination precludes sealing.
- Quiet evidence counts answering governing copies. Any active live copy
  vetoes the attempt, including a learner. The observation shell emits one
  probe per keeper from a verified ensemble and authenticated endpoints.
- A fresh epoch exceeds every observed promise. Only an existing attempt can
  be retried, and a fenced attempt never opens a new epoch.
- Placement checks roster membership and keys before calling shared
  `authority::domain_ok` on the replacement ensemble. Its eligibility
  predicate excludes permanently unavailable keepers.

The ten NR controls change executable production logic with the Verus
contracts held fixed. The same-ballot retry and keeper-side quiet guard
are also exercised by the repair simulations.
