# Study 119 · Stream journal

[Target journal](../target-journal.md) sections 4 to 7, 10 and 16 specify the chained
authority, reconfiguration, the keeper protocol, the contract and the refinement mapping. This study checks when a
keeper acknowledgement can become visible to a caller. The
[expected results](EXPECTED.md) give the bounds, witnesses and controls.

## Lean refinement (deleted)

The Lean refinement of this study (`StreamJournal.lean`, the `Stream*` I/O, writer, head,
WAL, replacement and reconfiguration models, and `WALBridge.lean`) modelled the rev-3
writer-driven journal. It was deleted on 2026-12-04 with the rev-3 Lean package and remains
in the git history before commit `7fadebb4`. The current Lean model is
[`Logkeeper.Ideal`](../lean/README.md). This study now runs TLC only.

## TLC model and bounds

[StreamJournal.tla](StreamJournal.tla) uses a shared keeper reducer in eight
scenarios. TLC explores each bounded program and its permitted interleavings.

| Scenario | Bounds |
| --- | --- |
| `rules` | One stream, one keeper, 25 requests, epochs 1 and 2 and two seal identities. Includes refused requests and retained retries. |
| `rank` | Three keepers, three epochs and one singleton suffix. An epoch-3 seal compares a stale nonempty history with a more recently synced empty history. |
| `protocol` | Two streams, three zones and one replacement identity. Two writer epochs, two records, one lost Append reply, one permanent AZ loss, one learner promotion, one delayed zombie request and one head invocation. The second append's voting pair, zombie recipient, invocation, round, samples, finish and optional shared-tail tear can vary. |
| `wal` | One keeper, two streams, at most four abstract frames and at most one pending frame per stream. A shared covering sync, replies and tears can interleave. |
| `handoff` | One stream, two epochs, three keepers and one record. The newer writer syncs the inherited suffix to two keepers before the older writer's delayed accept reaches the third. |
| `retention` | One stream, one epoch and three keepers. Two keepers trim the committed record. The third retains it and has one further accepted record. A read chooses one keeper and one of the two LSNs. |
| `capacity` | One stream, one epoch, three keepers, two assigned pending positions, and a one-byte record limit and quota. The first pending record can exceed the quota or the record limit. One unanswered request can arrive after trim. A retained duplicate is then sent at the same position. |
| `replacement` | One stream, three original identities, one learner, a permanent disk loss and three epochs. Two survivor installs can finish in either order. The model exercises stale Seal, a same-epoch retry on the installed route, delayed old Append, learner promotion, a second disk loss probe, and a new write and read. |
| `reconfigure` | Writer-driven endgame. Keepers 1 to 3, spare 4, one epoch-1 writer with two records. Join, catch-up Sync, learner lane, barrier, admission and `Reconfigure` interleave freely with sends to any lane. The writer signs and piggybacks certified heads, and it may publish a stale chain head. |
| `takeover` | The same writer with one record after the link, plus an epoch-2 proposer that starts from any committed chain index at any time. One Append or Seal reply may go missing. The proposer seals, ranks, adopts pending links, syncs, appends and can report `Fenced`. Heads are not certified. |

The protocol tear occurs at the keeper that later holds the only live copy
of the first choice after AZ loss. The later tail has a frame for each
stream. The covered frames and their reply evidence survive. The learner
can vote after receiving the chosen prefix. Study 117's EmptyRejoin control
covers reusing a blank voter identity. Its covering frontier and stream
projection inform the WAL actions here. The frames represent already
decoded decisions. Quota is exercised in the capacity scenario. CRCs,
authentication, runtime scheduling, liveness and long-poll deadlines are
outside these bounds.

## Writer-driven endgame

The endgame section of [StreamJournal.tla](StreamJournal.tla) has its own
variables. It covers the keeper accept, publication and signing rules, the
writer's lanes and per-entry commit, the spare's learner lane, the barrier and
admission, the epoch-2 seal, adoption of pending links, and Fenced. `takeover`
publishes no heads, so `Stale` never fires there. Safety does not rest on it.
Each send carries every assigned entry, the publication cut and the newest
certified head. Its reply carries the keeper's share. The attacker holds a
minority of every ensemble's keys. So one genuine share from a member already
completes a certificate, and `HeadsConsistent` covers every head a member ever
signs. A lost keeper needs no action of its own, since every behaviour with a
lost keeper is one in which it is never reached again.

| Invariant | Meaning |
| --- | --- |
| `NoFork` | Every two entry sequences that the per-entry commit rule chooses from durable votes, at any epochs, are prefixes of one another. |
| `HeadsConsistent` | Every head statement a member signs passes the verifier's checks against the committed chain (section 4.6 step 4) and has the committed root. |
| `SurvivorCertifiedCommitted` | A keeper's stored certified head never exceeds the committed prefix. |
| `NoCommittedFenced` | No entry reported `Fenced` is ever committed. |
| `TwoCopiesAfterChange` | Once `Reconfigure` commits, every earlier committed entry lies on two members of the new ensemble. |
| `JoinerHoldsHistory` | When `Reconfigure` enters the writer's log, the joiner holds every earlier entry. |

The negative controls break one rule each, as section 16 asks: no barrier, sign
the tail instead of the head, a head under an old link with `size > next.at`
(the keeper skips the cut check while the writer publishes a stale chain head),
and a seal that ranks without `chain_tail`.

Two specification probes found faults in the spec as first written. The spec now
carries both fixes.
- **`link-outgoing-only`.** A `Reconfigure` link governed by the old ensemble
  alone forks. The link commits on `{1, 3}` while keeper 2 lags. An epoch-2 seal
  that knows the link reaches keepers 2 and 4, neither of which holds it, and a
  promise landing at keeper 1 lets its `Seal` link take the same chain index.
  The link now needs a majority of both ensembles. With the outgoing member lost,
  the two survivors are a majority of both, so the rule costs nothing on the
  usual path.
- **`seal-chain-head-only`.** A seal promised only by its chain-head ensemble
  loses a record committed after a link it did not know. The seal must also hold
  a majority of every ensemble that a link in the winner names, re-ranking as it
  goes.

With the joint rule, a new-ensemble majority holds the committed link, and so
holds everything before it. `TwoCopiesAfterChange` then holds even without the
barrier. The barrier keeps the admission true (`JoinerHoldsHistory`), and that
matters for leaves below the floor, which this model leaves out.

## Specification probes

- **D03.** Loss of one of the two acknowledging zones leaves one survivor
  with the record. Both surviving keepers have it after recovery Sync.
  Immediate two-survivor coverage requires three copies before the reply.
- **Writer head after lost replies.** If the durable quorum is the commit
  point, a fresh same-epoch Check alone cannot justify returning a lower
  locally known index. The writer needs a certified cut that covers the
  observations, or can return `Unavailable`. If reply delivery defines
  the commit point, the design needs to reconcile that point with recovery
  from durable accepts.
- **Seal with an inherited speculative suffix.** The adopted cut must
  count as committed when seal returns. Reporting only the old advertised
  watermark can let a delayed lower-epoch accept extend the committed cut
  after the seal.
- **Trim and read routing.** A single keeper may return a retained record
  that a trim quorum already discarded. The retention witness exercises this
  read at the third keeper. `RetentionReadCommitted` compares returned records
  with the chosen history and rejects a read that exposes the accepted tail.

Open details include below-floor retries after the comparison bytes are
discarded, propagation of floor and tombstones across keeper changes, and
reconstruction of inherited epoch runs from Sync's opaque payloads.
S07's deployment ACL and consumer takeover policy are outside this model.

## Run

```sh
python3 verification/119-stream-journal/run.py
```

The runner checks the wire tables and runs the pinned TLC 1.7.4 jar. Use
`--scenario protocol` for a subset. The runner writes logs and generated TLC
configurations to the ignored `.results/` directory. A control must fail at its
designated invariant.

## Unified kernel scenarios

The rev-3 kernel design (`verification/kernel`, deleted on 2026-12-04) has its own `KernelSpec` in
[StreamJournal.tla](StreamJournal.tla). The default Study 119 run includes it.
Use `python3 verification/119-stream-journal/run.py --kernel-only` for the
kernel baselines, witnesses, and controls, or pass `--scenario` with a name
from the table. The default run also discovers `Theft.tla` and `Custody.tla`
when their lanes add them. Invoke them directly with `--scenario theft` or
`--scenario custody`.

| Scenario | Bounded execution |
| --- | --- |
| `stale-proposer` | An epoch-2 writer starts from genesis after two slot moves. One starting state has only a bridge keeper and two departed keepers on the original ensemble. A second starts with an old promise majority and a chosen record on the final ensemble whose publication is still pending. TLC varies the order of the promise replies, locate, and election. |
| `departed-promises` | The old ensemble has one live, one departed, and one gone keeper. The retired copies refuse promises, and the departed chain supplies a verified locate route. Granting empty promises to the retired copies restores an empty old majority and forks the history. |
| `end-then-repair` | A writer tries to end a one-record stream at its head or at a wrong size. A custody seal and move repair the ended stream, a later Writer seal preserves the terminal size, and trim removes the body. The probe tries a new record and a second `End`. A separate append with a gap on the ended stream exercises both legal refusals. |
| `five-keeper-2-2-1` | A learner can replace one slot in a five-voter ensemble. TLC tests a valid 2-2-1 assignment, a 1-3-1 proposal, every single-zone outage, and every set of up to two individual voter losses. The valid assignment can commit a further record after any of these outages. |
| `ballot-promises` | Three keepers hold different promises. The model varies same-epoch changes to proposal, tenure, and identity, followed by accept probes and a fencing quorum. It also checks the custody quiet threshold, a retry, a fresh learner's promise, and a custody record attempt. |
| `guarded-seal` | A contender observes a quiet quorum, then the holder publishes on an intersecting quorum. The intersecting keeper refuses the contender until its requested Writer interval elapses. TLC uses intervals on both sides of the Custody threshold and checks that the eventual seal preserves the intervening record. |
| `withhold-fenced` | A higher promise fences the old Writer at two keepers. With no send in flight, it reports `Fenced` and withholds the span from the third keeper. An unanswered send makes the outcome `Unavailable` and can leave a minority suffix for the next seal to adopt. |
| `leaves-below-floor` | A Writer trims one record to a leaf and sends floor and history to a learner. TLC explores complete material and a missing leaf. Only the complete transfer can release an admission acknowledgement and permit the move. |
| `stale-reader-after-move` | Linearizable and Acknowledged reads start on the original ensemble after two moves. Any observed accepted link can name another majority. Views use publication cuts, and the Acknowledged view can be verified by a current quorum using its retained leaves. |
| `stale-discard` | A removed member has accepted its re-admission, with its published cut still showing the earlier removal. The delayed discard is refused. A discard of the member actually removed by the accepted log succeeds. |
| `wipe-then-recreate` | One or two named keeper slots lose their durable state and receive new keys. Recreating the original genesis can reuse the surviving quorum after one loss. After two losses, it cannot choose a new history. |
| `weak-fairness` | With a responsive majority and an uncontended seal, a writer seals, encounters a silent learner, aborts the move, and appends under the same ballot. Weak fairness covers promise delivery, seal completion, the move, abort, and the resumed append. |

These are finite kernel probes. Each post-move snapshot fixes a witnessed
prefix and per-keeper publication cuts. The subsequent quorum rounds explore
response order where it affects the outcome. The smaller keeper probes batch
durable deliveries to a declared recipient set and check choice per entry,
using both majorities for a reconfiguration. A chosen prefix remains
available as historical vote evidence after a keeper leaves. The model
represents a leaf by its LSN and payload token, and verifies a cut by finding a
quorum with the matching published prefix and leaves. The fairness model starts
after GST and abstracts the learner timeout as a continuously enabled expiry
action. Each temporal control removes fairness from one action and checks one
temporal property.

A guarded Writer promise uses the requested quiet interval. Custody uses the
genesis interval. A fresh keeper and an identical ballot retry pass the
quiet check. While the Writer guard blocks a higher ballot, the keeper
returns `Busy` and preserves its promise. See the joint RTDB decision of 2026-12-02 (B9) in the deleted `verification/kernel/DECISIONS.md` (git history).


## Shared checkpoint boundary and append latency

The keeper's shared index changes the file-level representation of the
durable WAL prefix. The model's durable image and the WAL bridge's
per-stream projection still describe the same keeper effects. Study 119's
WAL actions model record and reply durability. The (deleted) Lean WAL projection
modelled pack durability, index publication and retirement. The Rust keeper regressions
exercise the file syncs, directory syncs, rename and unlink.

An isolated append still accepts before publishing. In the bounded schedule
of three original keepers, two epochs and one position, epoch 1 delivers
the append to one keeper. A read from that keeper cannot return the record.
The other two keepers seal epoch 2 with an empty history and choose another
payload at the same position. The Rust witness reaches each step. Its
negative control publishes the append's tail on the first accept and the
read-visibility check rejects it.


## Independent recovery ballot prototype

Run `python3 run.py --recovery-ballot` to check two protocol prototypes for a
fixed ensemble of three voters. [RecoveryBallot](RecoveryBallot.tla) checks one
slot. The surviving voter with the record and a voter without it can recover
and publish after the sole publisher disappears. A conditional seal preserves
the incumbent when its inspected cut omits a chosen renewal.

[OrderedGrants](OrderedGrants.tla) checks up to three ordered commands across two
ballots. It witnesses the incumbent writing after a rejected stale acquisition,
a named successor claiming after an outsider's refusal, and one applied write
when the same operation is submitted in two ballots. The model retains a stable
outcome for each operation. Refusals occupy an internal position and leave the
visible application cut untouched. Mutation controls bypass the cut comparison,
the destination check, or lookup of the recorded outcome.

Both models represent durable promises and accepted history as state. The bounds
omit WAL framing, network encoding, time proofs, membership changes and retention.
The runtime currently uses the original keeper protocol for writer acquisition.
