# Study 119 · Stream journal

[Target journal](../target-journal.md) sections 4 to 7, 10 and 16 specify the chained
authority, reconfiguration, the keeper protocol, the contract and the refinement mapping. This study checks when a
keeper acknowledgement can become visible to a caller. The
[expected results](EXPECTED.md) give the bounds, witnesses and controls.

## Lean refinement

[StreamJournal.lean](../lean/Logkeeper/StreamJournal.lean) uses arbitrary payloads
and histories, natural-number event indices and exactly three keepers. Its
ledger follows [PrefixAgreement](../lean/Logkeeper/PrefixAgreement.lean) and
[DurableAcceptor](../lean/Logkeeper/DurableAcceptor.lean).

| Ledger | Stream journal |
| --- | --- |
| Ballot | Epoch. Zero is an abstract bootstrap sentinel. Concrete epochs are embedded in the positive naturals. |
| Prepared | The two durable first seals selected for an election. |
| Report | The immutable snapshot from each of those seals. A same-identity retry preserves the election snapshot. |
| Vote | The durable history image at a complete Sync or a successful Append. |
| RankLE | Lexicographic order on the history's synced epoch and tail. Original entry epochs are ghost metadata. |
| Chosen | An exact history prefix covered by two durable votes at one epoch. |

Create, Seal, incomplete and complete Sync, synced floor installation,
Append of one or more records, publication, Trim, Check, Read and Delete
each have a keeper transition, matching the shipped keeper rules. An
incomplete Sync stages durable data and a floor; the keeper's view does not
change. Complete Sync publishes the history, its floor and a certified head.
A staged floor can skip positions the writer already trimmed; their ghost
records come from the seed. A delayed same-epoch complete Sync preserves the
published history. Publication raises the head to a certified cut within
the tail, with or without a retained record of the current epoch. Floor
installation advances a synced keeper over a trimmed prefix it never
received. Trim advances the floor and removes records from the retained
view. Delete can tombstone a stream the keeper never created. The proof
keeps trimmed records as ghost data for comparing histories across cuts.

1. A chosen cut extends the previous chosen prefix as the head
   advances. Taking the retained slice preserves contiguity and agreement
   on the positions still retained.
2. The seal winner contains every lower-epoch quorum choice, including a
   choice whose second old vote arrives later. When complete Sync certifies
   and publishes the adopted cut, a late lower-epoch quorum cannot extend
   beyond the seal result.
3. A fresh quorum Check samples a ready epoch. The earlier durable votes
   remain visible at the eligible observations. Quorum overlap and
   [Study 29](../29-read-index/ReadIndexProof.lean)'s cut argument put the
   returned LSN inside the invocation window and above all prior
   acknowledgements. The writer path covers the sampled tails with a certified
   result. The non-writer path takes their maximum and requires quorum
   head coverage. The cut argument uses observable single-record commit
   cuts, including the logical cuts within a pipelined write.
4. The append decision admits a fresh write at the next LSN for the sealed
   identity. An identical retained retry reports success without adding a
   record.
5. The serving keeper's head covers a certified prefix. A read at or above
   its floor returns exactly the requested slice of that prefix, including
   records below another keeper's floor.

The Lean execution supplies captured seal snapshots and quorum certificates
for advertised cuts. The proof derives the ledger rules from those
certificates and the keeper traces. A concrete witness creates, seals and
syncs two keepers, then chooses a record while the third keeper is empty.

[WALBridge.lean](WALBridge.lean) imports Study 117's SharedWAL source at
`../117-shared-wal/SharedWAL.lean`. It specializes the
reply-survival theorem to stream keeper images. A covered frame survives
in the correct stream's recovered projection. The runner compiles Study
117's source into Study 119's results directory.

[StreamReconfiguration.lean](../lean/Logkeeper/StreamReconfiguration.lean)
models the writer-driven endgame over entries
([spec](../writer-driven-endgame.md) sections 3 to 5 and 4.8). Records and links
are entries, and links take no LSN. Ranking by `(tail, chain_tail)` is prefix
order within an epoch. Each configuration's execution refines
[PrefixAgreement](../lean/Logkeeper/PrefixAgreement.lean) over entries, so a
configuration has one record per LSN and one link per chain index. A
`Reconfigure` link that commits on a majority of the outgoing and of the
incoming ensemble composes the two executions, so every two commits are
prefixes of one another across the link. The incoming execution only needs
PrefixAgreement's rules for the ballots after the link's epoch. The module also
proves these properties:
- the publication cut bounds a head under link `k` by `at(k+1)`;
- a certificate holds a genuine share when fewer than a majority of keys are
  stolen;
- the admission leaves two incoming copies of every earlier commit and transfers
  the committed prefix to the incoming ensemble.

Stream IDs are content-addressed. Their uniqueness, and the fact that a deleted
ID is never recreated, rest on the hypothesis `CollisionResistant digest`. It is
an explicit premise of each theorem, never an axiom.

[StreamReplacement.lean](../lean/Logkeeper/StreamReplacement.lean) still
describes the keeper's `Replace` request, which the Rust rules and
`verification/link` bind to. It goes when `Replace` is deleted. It models one
lost identity, two surviving identities, and one fresh learner. It proves fresh
Seal quorum exclusion across both split orders, and preservation of an arbitrary
acknowledged history when both survivors and the learner acquire the recovery
seed. Composing the old and new fixed-ensemble executions requires a quorum
certificate for that seed in the new execution.

[StreamWAL.lean](../lean/Logkeeper/StreamWAL.lean) models arbitrary streams and
decoded image entries within one checkpoint boundary. It verifies per-stream
fragment completion, continuation across physical segments, and torn-tail replay.
It models publishing the keeper-wide index after the extent pack is durable, then
retiring the old files while newer entries keep arriving. Stream images can contain
any retained and staged state.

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
  The Lean proof derives the exact slice from that keeper's certified head.

Open details include below-floor retries after the comparison bytes are
discarded, propagation of floor and tombstones across keeper changes, and
reconstruction of inherited epoch runs from Sync's opaque payloads.
S07's deployment ACL and consumer takeover policy are outside this model.

## Run

```sh
python3 verification/119-stream-journal/run.py
```

The runner uses the existing Lean 4.35.0 package and the pinned TLC 1.7.4
jar. Use `--lean-only` or `--scenario protocol` for a subset. Pass
`--shared-wal /path/to/117-shared-wal` when Study 117 is in a different
checkout. The runner writes logs, generated TLC configurations and mutation
sources to the ignored `.results/` directory. A control must fail at its
designated theorem or invariant.

## Unified kernel scenarios

The [kernel design](../kernel/README.md) has its own `KernelSpec` in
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
returns `Busy` and preserves its promise. See the [joint RTDB decision](../kernel/DECISIONS.md#joint-decisions-with-rtdb-2026-12-02-rtdb-kernel-design-b9-applied-as-recommended).


## Shared checkpoint boundary and append latency

The keeper's shared index changes the file-level representation of the
durable WAL prefix. The model's durable image and the WAL bridge's
per-stream projection still describe the same keeper effects. Study 119's
WAL actions model record and reply durability. The Lean WAL projection models
pack durability, index publication and retirement. The Rust keeper regressions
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
