# Stream repair

The harness mounts the shipped repair policy in `src/stream/repair/decide.rs`
and the placement policy in `src/stream/placement.rs`.

- The trigger chooses the first due slot in governing order. Lost copies,
  retirement, rotation, and the lane timeout each have a separate status.
- A lost quorum or lack of a valid destination precludes sealing.
- Quiet evidence counts answering governing copies. Any active live copy
  vetoes the attempt, including a learner. The observation shell emits one
  probe per keeper from a verified ensemble and authenticated endpoints.
- A fresh epoch exceeds every observed promise. Only an existing attempt can
  be retried, and a fenced attempt never opens a new epoch.
- Placement proves that a returned spare comes from the current roster, changes
  the lost slot, preserves distinct keepers and keys at the other slots, and
  obeys the failure-domain cap. No keeper in the unavailable list can be
  returned. A spare in the incumbent's zone takes priority when available.

The NR controls change executable production logic with the Verus contracts
held fixed. The CS-S12 control bypasses the unavailable-list check in `fits`
and fails its loop invariant. The repair simulations separately exercise the same failures at
the observation, decision, and keeper-reply boundaries. The keeper controls
cover the quiet guard during a race, an identical retry after lost replies,
and holder confirmation during staged restore.
