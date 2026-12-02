# Critique of the unified kernel design: minimality and consumer fit

2026-12-02. Reviewed: `verification/kernel/README.md`, with its inputs `00-guarantees.md` (GL),
`1-authority.md` (B1), `2-takeover.md` (B2), `4-durability.md` (B4) and `5-contract.md` (B5).
Logkeeper snapshot: `521ad12d` (worktree `HEAD`). RTDB: `origin/main`, as
`git -C ../rtdb show origin/main:<path>`. Nothing was built.

Lens: mechanisms in the kernel that no guarantee forces, RTDB needs the design drops or weakens,
and move-outs that only relocate complexity. Every finding below was checked against the files
cited. Severity: **blocking** means the wave must not start on this point as written.
**Important** means the design is wrong or incomplete for a consumer, and fixing it later costs a
second cut-over. **Minor** is a local correction.

Summary:

| # | Severity | Finding |
| --- | --- | --- |
| 1 | blocking | The design is based on a superseded `main`. RTDB already pins and calls managed writer grants, which the design does not mention. |
| 2 | blocking | As written, the custodian cannot restore a stream: `Join` is writers-only, and the guard refuses a fresh learner. |
| 3 | blocking | `Discard` and `Forget` remove votes outside the kernel step. Their only safety check was the signature check that X1 deletes. |
| 4 | blocking | G7 ("an ID is never reused") has no kernel law and is broken once `Join` stops checking the member key. |
| 5 | important | `Full` (and the other contract refusals) cannot be definite as specified. The outcome classifier has no class for them. |
| 6 | important | U7 misreads RTDB's replay bookmark. RTDB uses `mark_replay` to replay from a checkpoint *later* than the floor, not to find `B(F)`. |
| 7 | important | E9/E10 send `verified_failure_domains` and `verified_ensemble` to "ops", but RTDB runtime code calls them. G4 is weaker than RTDB's check. |
| 8 | important | U8(c) relocates keyed opening onto RTDB's root fence and loses RTDB's local address derivation. A smaller option exists. |
| 9 | important | G12 is an R-G2 (lease safety) need, not only a timed-original need. U2 couples them, and the verifier's output loses per-keeper bounds that RTDB's judgement uses. |
| 10 | important | RTDB's harness requirements H1–H9 are absent from the guarantees, the workstreams and G.5. |
| 11 | important | `stream_append_wire` is listed as "unchanged", but its subject, `Request::Append`, is deleted by W2. |
| 12 | minor | `Ballot.identity` is never checked against the transport identity. |
| 13 | minor | `View.quota` duplicates a genesis parameter the writer minted. |
| 14 | minor | G.5 omits `close_at`, and the `Deleted`→`ended` mapping at RTDB's disposal and seal sites. |
| 15 | minor | `attachment` (a G10 store slot) sits inside the kernel's `Accept`. |
| 16 | minor | The `Join` rule's cases overlap ("existing `Live` is idempotent" vs "ended returns `Ended`"). |
| 17 | minor | Keeper-enforced Custody confinement (KK8) is not forced by any guarantee under A-writers. It should be justified by LC2 or dropped. |

---

## 1. [blocking] The design is based on a superseded `main`, and RTDB already depends on the difference

**Evidence.**
- The design pins `521ad12d` (README line 3). `origin/main` in the same repository is now
  `60294046` ("fix(journal): retry adopted records under the same logical grant",
  2026-12-02 08:24), which is 18 commits ahead: `git log --oneline 521ad12d..origin/main`.
- `git diff --stat 521ad12d origin/main` shows 2,443 inserted lines. Among them:
  - `history/src/grant.rs` (new: `WriterGrant`, `GrantChange::{Renew, Release, Acquire{elapsed, expires, handoff}}`, `GrantTransition{operation, actor, expected, floor, bookmark, change}`);
  - `src/stream/writer/grants.rs` (new);
  - `verification/119-stream-journal/{OrderedGrants,RecoveryBallot}.tla` (new);
  - wire variants `Prepare` and `FinishPublication` (`git show origin/main:src/stream/wire.rs`, lines 121 and 176).
- The new TJ text (`git diff 521ad12d origin/main -- verification/target-journal.md`) adds:
  - "Managed writer grants": `Stabilize` and `Grant` links ordered "in the same chain as data and membership";
  - a "logical writer generation" separate from the physical ballot ("A record takes the logical writer generation that governs its position. Legacy records derive it from `Seal`; managed records derive it from ordered grants");
  - `FinishPublication` (split-publication repair under an unchanged proposal);
  - historical published cuts read "across mismatched current promises".
- RTDB `origin/main` pins exactly this revision (`rust/Cargo.toml:59-60`, `rust/crates/journal-logkeeper/Cargo.toml:14`: `rev = "6029404645…"`) and adopted it at 08:33 today (`8db5bf9f38 feat(multi): use ordered writer grants for managed journal streams`).
- RTDB calls `stabilize`, `grant_cut`, `change_grant`, `verified_grant`, `grant_actor`, `historical_published_cut`, `recover_published_prefix` and `read_historical_record` (`rust/crates/journal-logkeeper/src/lib.rs:148-240`), from `db/src/multi/ordered_writer.rs` and `db/src/replay.rs:574-604`.
- The design has no guarantee, kernel element, deletion or owner decision for any of these. `grep -n "Grant\|Stabilize\|Prepare\|FinishPublication\|generation" verification/kernel/README.md` finds nothing relevant.

**Why it matters for minimality.** Managed grants and the design's Custody tenure (U14,
LC1–LC3) solve the same consumer problem: "a repair seal must not change writer authority".
Grants solve it by moving RTDB's lease (expiry, release tokens, a clock-bound `Acquire`) into
journal links and splitting the epoch into a physical ballot and a logical generation. The
design solves it with a `tenure` bit and `Fenced.tenure`.

The two cannot both ship:
- the grant design breaks the kernel's invariant that a record's epoch is the epoch of the last `Seal` before it (G10 "epoch derived from `Seal` intervals", I-E `epochAt`);
- it reintroduces the RTDB lease into the journal, which RTDB §1 and §4.2 ("Takeover stays RTDB's lease rule") and GL's root need ("sequences bytes, fences writers and signs prefixes. Nothing else") exclude;
- it adds a bookmark to every grant transition (`GrantTransition.bookmark`), which U7 deletes.

**Fix.** OWNER DECISION **U0 (new, decide before W1 starts).**
- (a) Re-baseline the design on `60294046` and absorb a logical generation into the kernel: a second ordering field in `Ballot`, a `Grant` link in `valid_next`, and an expiry clock premise in G2.
- (b) Re-baseline on `60294046`, delete managed grants, and keep the lease as RTDB records. A conditional append at `head + 1` under the sealed ballot already orders a `Lease`/`WriterRelease` record with data. The custody tenure covers "repair changes no writer authority" (LC2), at the cost of one `Fenced` per custody move. RTDB A7 already accepts that cost: "may fence a quiet live writer".
- (c) Proceed on `521ad12d` and treat grants as a regression to revert. This is not viable, because RTDB already pins them.

**Recommend (b).** It is the smaller kernel, with no clock in any G1–G9 premise, and it keeps
the consumer's lease in the consumer. The gain RTDB loses is "the repaired writer keeps its
generation without re-sealing". Its cost is one re-seal per custody move, which `Fenced.tenure`
already makes cheap (no lease wait).

Either way, add these to section E with explicit verdicts:
- `FinishPublication` and historical published cuts (both read paths RTDB now calls);
- per-residence proposer identities (`447e03e9`, which bears on A-fresh).

Re-run GL's call-site census against RTDB `origin/main`. GL section 0 counts 14 calls and
misses all eight grant and historical calls. Until this is decided, every workstream's file
ownership is computed against the wrong tree (G.2 rows W2, W3, W4 and W6 all own files that
changed: `keeper/{state,mod,ledger,timed}.rs`, `wire.rs`, `writer/{mod,head,history}.rs`).

---

## 2. [blocking] As written, the custodian cannot restore a stream (G14)

**Evidence.**
- README B.2: "**Join.** … Writers only." The custodian runs under the `repairers` identity
  class (B.3 "`Custodian` … runs `Seal(Custody)`, then `Holder(Custody).StartMove`"; G9 "Only
  `repairers` open Custody tenures").
- The move starts with `Join` to the spare: B1 §2.3 step 1, "`StartMove(slot, d)` sends `Join`
  to `d`, then `Promise b` to `d`" (`1-authority.md:363`). So `Join` from a repairer is refused,
  and no Custody move can begin.
- Even if `Join` were admitted, the guard (README B.2 Promise, KK1) admits a Custody promise
  only if `promised = b ∨ b.tenure = Writer ∨ idle_ms ≥ quiet_ms`.
  - A freshly joined learner has `promised = none`.
  - Its `touched` is "now" in both places: B2 resets `touched` on every admitted WAL entry
    except "`Join` to an *existing* copy" (`2-takeover.md:162-165`), and a new copy is built
    with `touched: Instant::now()` (`src/stream/keeper/state.rs:829`).
  - So the learner answers `Active` for `quiet_ms` (60 s for RTDB, A7). An identical retry is
    exempt only once `promised = b`, which never happens.
  - Under LV6 every custody move would stall for at least `quiet_ms`, and with B2's
    `RetrySame` budget it fails `Unknown`.
- The intent is stated in B1: "A learner's promise fences nothing, because `d` holds no other
  ballot" (`1-authority.md:363-364`).

**Fix.**
- `Join` is admitted for `Writer | Repairer`. A `Join` commits nothing and fences nothing, so G9 loses nothing.
- Add `promised = none` to the guard's exemptions: `promised = none ∨ promised = b ∨ b.tenure = Writer ∨ idle ≥ quiet`.
  - TQ1 is unaffected. Its witness `k ∈ A ∩ Q` accepted at `e < e'`, so `promised_k ≠ none`.
  - State this as a KK12 extension, with a Verus `ensures`.
- Add negative control NK10, "guard refuses `promised = none`", which must fail on a sim scenario "custodian restores an idle stream".
- Add to LV6's premises that the custodian's `Join` and `Promise` to the spare are never refused.

---

## 3. [blocking] Vote-removing transitions (`Discard`, `Forget`) sit outside the kernel, and X1 deletes their only safety check

**Evidence.**
- Today `Discard` is safe only because the keeper verifies a signed authority:
  - `src/stream/keeper/state.rs:692-737` calls `verify_authority` and requires `may_discard(!member_of_tip, authority_links ≥ committed)` (`rules.rs:19-26`);
  - TJ:799 says "the keeper verifies the authority".
- X1 removes every signature from keeper acceptance, and P3 asserts "No keeper step reads a signature".
- Yet the W2 wire keeps `Discard` (README line 783), and section E lists it as "maintenance … kept outside the kernel laws" (README line 701). B1 says "Their only kernel footprint is `live = false`" (`1-authority.md:434`).
- No rule says what admits a `Discard` now. `Discard` is not one of the six `KRequest`s, `Departed` is reachable by no `step`, and KL23 covers only `lose`.
- `offline::forget` becomes a `Forget(s)` WAL entry, also outside the kernel. It turns a *current* member into `Departed` ("the copy is lost when its records are dropped while its chain still names the keeper", TJ:1417; `offline.rs:453-475`).

**Failure.** A stale repairer works from a chain in which keeper `x` is an orphan learner.
Meanwhile a writer's move makes `x` a member, and `x` counts in the majority behind an `Ok`.
The stale `Discard` reaches `x`, and `x` becomes `Departed`. A seal on the remaining member
plus the new one can then miss the acknowledged entry, which breaks G1 and G4.

This cannot be caught by the proof, because the transition is not in `System`. A-loss does not
cover it, because nothing was lost: the protocol itself removed the vote.

**Fix.** Make departure a kernel transition, crypto-free, in `Kernel.Keeper.step`:
- `Discard{b}`: admitted iff `Life = Live`, `b` passes the ordinary promise check (so it fences older ballots, like `Promise`), **and** one of:
  - `log[..cut]` holds a `Reconfigure` that removes this keeper, with no later one re-adding it; or
  - this keeper is not in `gov(log[..cut])` and has never been `synced` at a ballot whose `issued` named it (the orphan-learner case: fencing with `b` makes the barrier of any in-flight older move fail on it).
- After admission, `Live → Departed{chain}`.
- `Forget` is modelled as `lose` (the vote is gone, the chain is kept). Every theorem that assumes A-loss counts it.
- Allow `Join` on `Departed` (back to `Live`, with `Accept` from 0), or have `spare()` exclude departed copies. Pick one. Today `Join` on a departed copy is refused (`state.rs:707-711`), which silently shrinks the spare pool.
- Add KK16 `discard_sound` and NK11 "`Discard` of a member named by the committed prefix", which must fail in V `kernel_keeper`, L KL1 and TLC `stale-discard`.
- This keeps the X1 claim honest: no signature, but a rule.

---

## 4. [blocking] G7 "an ID is never reused" has no kernel law, and the new `Join` breaks it

**Evidence.**
- Today `Create` is admitted only by "a genesis member under a history key it holds" (`rules.rs:11-17` `may_create(named, key_held, …)`; `state.rs:678-689`). TJ §4.2 bases "Never recreated" on the genesis members holding the chain through `Delete`.
- X1 and B.2 replace this with `Join{genesis}`: "`H(genesis) = stream`, and `Life ∈ {Absent}`, gives `Live`". No membership or key check remains.
- The evidence map lists G7 → HV14 and CS15 only (README line 113): a verifier theorem and a contract theorem. No KK or KL law covers it.
- Assumptions allow the failure:
  - A-loss bounds loss only within a *governing* ensemble.
  - G14 and TR8 restore "members that are wiped … or re-keyed". A wiped keeper is `Absent` for every stream.
- RTDB relies on G7:
  - `rtdb.md` §3 Failures: "`create` returns `Deleted` for a bound stream … fails closed";
  - §4.4 Abandon: "A candidate that was never created is created and deleted, so its ID stays taken (I1) and a straggling installer cannot revive it".

**Failure.**
1. A stream moves off its genesis members, is ended and trimmed.
2. Over time a majority of its genesis keepers are wiped and re-enrolled. That is legal, since they no longer govern it.
3. A straggling installer calls `create(genesis)`.
4. The wiped keepers accept `Join`, promise an empty view, and the writer commits a second history under the same `StreamId`.

A second failure needs no wipe at all. If the genesis members are `Departed` (their chain predates
`End`), `create` cannot return `Ended` as G7 requires, because B.2 gives no `Join` rule for
`Departed`.

**Fix.**
- `Join{genesis}` on `Absent` is admitted iff `(self, current_key) ∈ genesis.members`. This is a byte equality on a public key, not a signature, so HK4 still holds.
- A reconfigure joiner is admitted iff the `Join` names the `Reconfigure` it is joining for, and its `member` field equals `(self, current_key)`.
- A re-keyed or wiped keeper then refuses every genesis that predates its key, as today. With U18 (key destruction) this is also permanent.
- `create` of an ID whose genesis members answer `Departed`/`Unauthorized` goes through locate. It returns `Ended` when the located chain's verified tip holds `End`.
- Add KL24 `id_not_reused` over `System` with wipes (a `wipe k` action that sets `Absent` and re-keys `k`): no two `Committed` histories share a genesis.
- Add a TLC scenario, `wipe-then-recreate`, whose control drops the key check and must fork.

---

## 5. [important] `Full` (and the other contract refusals) cannot be definite as specified

**Evidence.**
- G3 lists `Full`, `TooLarge`, `Conflict` and `Trimmed` as definite: "nothing committed".
- The one classifier (X9, README line 43; D.3 `kernel_outcome`) maps replies only to `Ok, Fenced, Unauthorized, Ended, Active, Unavailable`. None of the four has a class or a law. KL9 covers `Fenced` and KL17b covers `Ended`; nothing covers `Full`.
- The keeper decides `Full` locally: "Quota and size checks against `params` give `Full`/`TooLarge`" (B.2 Accept).
- B5 defines `Full` as `retained l floor head + Σ(added) > quota` over the *contract* floor (`5-contract.md:242`).
- Floors are per-keeper, not log entries. `Trim` changes each keeper separately (B.2), so a keeper that missed a `Trim` keeps a lower floor and a larger retained size.

**Failure.**
1. Keepers A and B (lagging floor) reply `Full`, and C accepts.
2. The holder reports `Full`.
3. A later seal elects C's longer log by `rank` and adopts the entry, which commits it (KL14).

A "definite" refusal has then committed, which violates G3 and B5 S-laws and breaks CR1's
backward construction.

**Fix (minimal).** Contract refusals that depend only on the holder's own state should be
decided by the holder, before anything is sent:
- `TooLarge` from `Params`;
- `Conflict` and `Trimmed` from `issued` and the sealed floor;
- `Full` from `Σ bytes(issued records ≥ floor)` against `Params.quota_bytes`.

The holder knows each of these exactly: it owns `issued`, and it set the floor under its ballot.
A refusal decided this way is definite trivially (KL "nothing sent").

The keepers keep the same checks only as backstops. A backstop reply is classified `Unavailable`
(add this to CR2), and `Full` leaves `KReply`. Keeper disk exhaustion is already U19
backpressure. As a consequence, `View.retained_bytes` is exact for the writer (the holder
computes it) and advisory for readers. This is U6(b), not U6(c).

OWNER DECISION: this changes U6's recommendation from (c) to "(c) for the session that holds
the stream, (b) for readers". RTDB fits this: the writer predicts `Full`
(`db/src/multi.rs:321-330`), and a reader tolerates `None` (`db/src/replay.rs:787-792`,
`retained_bytes_complete`).

---

## 6. [important] U7 misreads RTDB's replay bookmark

**Evidence.**
- GL OD-6 and E5 say: "RTDB finds `B(F)` by reading forward from `F` … an RTDB envelope field is optional" (`00-guarantees.md:729-737`; README E5). That covers only the *trim* bookmark (`trim_with_bookmark`).
- RTDB's other use is `mark_replay`. `db/src/multi.rs:1573-1584` (`index_replay_checkpoint`) marks a clean checkpoint **later than the floor**, without trimming, because a `Hold` blocks the trim (`rtdb.md` §4.4: "No trim may reach `from` while the hold is active").
- `db/src/replay.rs:783-830` (`bookmarked`) then starts a cold replay at that checkpoint.
- `rtdb.md` §4.3 bounds retained records at 262,144 "measured from the journal's retained floor even when replay starts from a later clean checkpoint".
- "Reading forward from the floor" therefore turns a one-record jump into a scan of up to 262,144 encrypted records on every cold start while a hold is active.

**Fix.** Keep U7(b) deletion, which is correct for minimality: it is consumer metadata in the
keeper. But state the move-out precisely, and make it an RTDB obligation in G.5:
- every RTDB record envelope (or at least `Lease` and `Checkpoint`) carries `replay_from: Option<Lsn>`, the newest clean checkpoint announcement;
- a cold reader reads the head record, follows the pointer, and verifies the announcement as `bookmarked` does now;
- forward reading stays the fallback only.

Without this, U7 trades a keeper field for an unbounded RTDB replay cost, which is relocation
plus regression.

---

## 7. [important] E9/E10 send RTDB runtime calls to "ops", and G4 is weaker than RTDB's check

**Evidence.**
- The snapshot commit itself (`521ad12d`, "Expose verified journal failure domains for protected replay") adds `Writer::verified_failure_domains`. That returns three *distinct* zones of the newest verified ensemble, and `Unavailable` if they are not distinct (`git show 521ad12d -- src/stream/writer/authority.rs`).
- RTDB calls it at runtime:
  - `db/src/journal.rs:226-234` (`require_protected_journal`: "Replicated replay requires signed journal placement");
  - `crates/multi/src/main.rs:251` (`commission-replay-replicas`).
- RTDB calls `verified_ensemble` in server code: `server/src/multi/portable_backup/recovery_lag.rs:52`.
- The design deletes the first ("invariant G4; the ops CLI reads the authority", E9) and moves the second to "ops tooling" (E10).
- G4/U4(c) guarantees only "no domain holds more than `f` members". That admits a `Degraded` 2-member ensemble, which RTDB's check rejects (OD-3 itself notes streams "stay at 2 members" after a zone outage).

**Fix.**
- The replacement is the I5 interface: a public `journal_history::verify_authority(anchor, chain) -> VerifiedChain{ensemble, zones, params, …}` that RTDB calls with its anchor. RTDB computes "three distinct zones" and the ensemble itself.
- Record both call sites in G.5.
- Change E9's and E10's destination from "ops" to "RTDB over `VerifiedChain`".
- Make W4's acceptance include a public-API test returning zones.

---

## 8. [important] U8(c) relocates keyed opening and loses an RTDB property

**Evidence.**
- RTDB §4.6 Bootstrap: "Readers and reapers derive the address locally and read the selected stream directly".
- Activation shards each have their own namespace and independent anchors ("Commission an opening namespace for each shard", `rtdb.md` §4.6).
- Option (c) folds this into RTDB root bindings. The root binding protocol "seals the root and checks that the sealed head equals the inspected head" (`rtdb.md` §3), with the root "serialized by the root fence".
- So under (c):
  - every first open of a control stream fences the root's other binders;
  - every reader needs the root to be readable before it can address a control stream;
  - each activation shard needs its own root stream, under its own anchor.
- GL concedes "addressing needs a root read rather than pure derivation" (OD-7).
- The address is derived from the key alone today (`contract/src/key.rs:49` `StreamKey::stream_id`). The namespace stream exists only to certify the first placement (`writer/opening.rs:20-60`).

**Fix.** OWNER DECISION, refining U8. Add:

**(d) Deterministic keyed genesis.** `genesis(key) = {journal, creator: namespace, nonce: H(key), roster_at: namespace.roster_at, params, members: rendezvous(H(key), roster(roster_at), one per zone)}`, which is pure. Then:
- `StreamId = H(genesis(key))` keeps the content-address rule;
- readers derive it locally, and no namespace stream, claim, split or freeze exists;
- the keeper has no namespace code: `Request::Trim if opening_namespace` disappears (`state.rs:764`);
- a member down at first open is handled by the live writer's reconfiguration (TJ §4.2 "starts degraded").

The cost: if a majority of the pinned placement is retired, `create` is `Unavailable`, and the
namespace must be re-commissioned (a new authority UUID in RTDB's terms).

**Recommend (d), else (b).** Both keep RTDB's local derivation with zero kernel footprint. (c)
moves the protocol into RTDB and adds a global serialization point.

---

## 9. [important] G12 is a lease-safety need (R-G2), and U2 couples it to timed originals

**Evidence.**
- RTDB §4.2 "Clock agreement" uses `sample_clock` for the lease rule: "A candidate needs a majority to attest before it picks an epoch and seals, so a fast clock cannot end a live lease early. A writer needs the same before each renewal."
- Code:
  - `db/src/multi/keeper_clock.rs:1-80` (`judge` counts *per-keeper* attestations against `quorum`);
  - `server/src/multi/activation/clock.rs:28-36` (`GrantExpiry::elapsed` requires `bounds.len() ≥ quorum` and every `lower ≥ expiry`).
- README G12 gives the RTDB need as "clock agreement, R-G5". U2 makes the whole of G12 wait on the timed-original decision, and G.3 defers it "to the end of the wave, or to a follow-up wave".
- TM1/`accept_bound` returns only `[min lower, max upper]`.

**Fix.**
- Split U2 into **U2a**, the timed-original protocol becoming RTDB records (an owner decision, needing Bijection), and **U2b**, the keeper clock attestation primitive.
- U2b is not optional: R-G2 depends on it today.
- Schedule `stamp` inside the wave, independent of U2a.
- Have the verifier return the verified per-member bounds as well as the aggregate (`Vec<(KeeperId, lower, upper)>` with `f + 1` distinct verified members), so that RTDB's `judge` and `GrantExpiry` keep their semantics. TM1 stays the aggregate theorem.
- Add R-G2 to G12's need column.

On minimality: `stamp` touches no stream state (TM3), so it belongs beside the kernel, not in
it. The design's placement (C.2: `Kernel/*` cannot import `Time.*`) is right. Only the coupling
and the API shape are wrong.

---

## 10. [important] RTDB's harness requirements H1–H9 are absent

**Evidence.**
- `rtdb.md` §2.2 lists "H1–H9 | section 13 | section 4.14" as a requirement on the same footing as A1–A9.
- TJ and the endgame define them (`verification/writer-driven-endgame.md:1236-1252`).
- The README never mentions H1–H9. G.5 does not list harness changes, and no workstream's acceptance gate tests them. W6 owns `src/stream/testing/{cluster,faults,pki,clock,fault_journal}.rs` with no deliverable for them.
- Several H items change meaning under this design:
  - H3 `move_stream` "seals with a second identity … so the active writer sees one `Fenced`". Under U14 a `repairers` identity is refused `Active` on an active stream, so H3 must state whether it uses a second `writers` identity (unguarded) or Custody (guarded, after `quiet_ms`). RTDB's DST relies on it: "A successor that observes a repairer's competing seal…" (`rtdb.md` §4.14).
  - H4 `Options::timed()`, `shift_timed_clock` and `late_sample` depend on U2a/U2b.
  - H6 `FaultJournal` must be able to inject the new definite errors `Ended`, `Unauthorized` and `Fenced{tenure}`.
  - H9 `uncertified_tail` and `forge_certified_head` depend on U1's store slot (`attachment`/`certified`).
  - H1 `Options.limits` becomes genesis `Params`.

**Fix.** Add a section A.4, "Harness (H1–H9)", mapping each H item to its new form. Give W6
the deliverable "every H self-test passes" (the endgame already asks for "a self-test per
H1–H9 item", `writer-driven-endgame.md:1569`). List the H changes in G.5 as RTDB adapter work.

---

## 11. [important] `stream_append_wire` is listed "unchanged", but its subject is deleted

**Evidence.**
- D.1 and D.3: "`stream_append_wire` | unchanged".
- The area verifies "the canonical protobuf bytes used by the WAL **Append** writer and decoder", taking "the fields directly from `Request::Append`" (`verification/verus/stream_append_wire/README.md`). Its controls mutate `prefix[18] != APPEND` (`area.json`).
- W2 deletes the `Append` request ("Delete `Seal`/`Sync`/`Append`/…", README line 783) and owns `src/stream/codec/**`. W3 owns the area (`verification/verus/{…,stream_append_wire}/**`) and must keep it green.
- The two gates contradict each other.

**Fix.** Rename and restate the area as `stream_accept_wire` (the `Accept{b, start, entries, cut, attachment}` canonical bytes and their WAL replay decoder), owned by W2 with its codec. Count it in the 18. Retire `stream_append_wire` in the D.3 "Retired" list.

---

## 12. [minor] `Ballot.identity` is never checked

**Evidence.**
- `Ctx{ class: Client|Writer|Repairer, idle_ms }` (B.2) carries no identity, and B.1 says "Identity is not stored" in links.
- KK2 compares all four ballot fields, so `identity` takes part in equality but is never bound to the authenticated transport identity.
- A-fresh ("no two sessions share `(identity, proposal)`") is then enforced only by the 128-bit proposal.

**Fix.** Either add `identity` to `Ctx` and require `b.identity = ctx.identity` in `Promise`/`Accept`/`Trim`/`Observe{b}` (one conjunct, and NK12), or drop `identity` from `Ballot`. B1 D9 recommended `{epoch, proposal}` (`1-authority.md:128`). **Recommend the check.** B2's holder confirmation already compares "epoch and transport identity" (`2-takeover.md:164`), so the field is needed and should be bound.

---

## 13. [minor] `View.quota` duplicates a genesis parameter

`quota = Params.quota_bytes` is fixed in the genesis (X14). The writer that minted the genesis,
and every verifier through `VerifiedChain.params` (I5), already knows it. Drop `quota` from
`View` (B5 row 8), or mark it derived. This leaves one source of truth and one less field in
`contract_spec`.

---

## 14. [minor] G.5 omits `close_at`, and the `ended` mapping at RTDB's disposal and seal sites

**Evidence.**
- `server/src/multi/activation/recovery.rs:1271-1283` calls `close_at(stream, cut.through, floor)` and verifies the returned certified cut. Under U5, `end(s, e, size) -> ()` needs a prior `seal`, returns no cut, and drops the floor condition (GL OD-4: "RTDB W5 keeps that obligation").
- `multi/src/application/disposal.rs:428-440` accepts `Ok | Deleted | Unavailable` from `delete`, then requires `head(stream)` to return `Err(Deleted)`. Under X10, `head` returns `Ok(View{ended: true})`, and `seal` returns `Ok(size)` with `ended`.

**Fix.** Add to G.5: `close_at` → `seal(e)` + `end(s, e, size)` + `cut(stream, size)`, with RTDB
W5 (no trim after a permanent close) restated as an RTDB invariant. Also add that every RTDB
`seal` and `head` site maps `ended` to its old `Deleted` handling (fail closed, R-G7).

---

## 15. [minor] `attachment` (a G10 store slot) sits in the kernel's `Accept`

B1 X16 placed certificates "beside `Accept`" (`1-authority.md:428`). The README puts
`attachment` inside `KRequest::Accept`, and `certified: Opaque` inside `σ`. HK3 (store stutters)
then has to be proved about the kernel step.

**Fix.** Use a separate non-kernel request (`Store{stream, certified}`, or a field of the shell
envelope) handled by `keeper/chain.rs`. `σ` keeps only kernel fields, and the `certified` slot
moves to the store image (B4's `Images`). This also simplifies `link_keeper_step`.

---

## 16. [minor] The `Join` rule's cases overlap

B.2: "Joining an existing `Live` copy is idempotent. Joining an `Ended` stream returns `Ended`."
A `Live` copy whose committed prefix holds `End` matches both cases.

**Fix.** Order the cases:
1. `Gone` → `Gone`;
2. `Departed` → per finding 3;
3. `Live` with `End` in `log[..cut]` → `Ended{size}`;
4. `Live` → `Joined`;
5. `Absent` → per finding 4.

State this as KK7's `Join` arm.

---

## 17. [minor] KK8 (keeper-enforced Custody confinement) is not forced by any guarantee under A-writers

A-writers makes repairers honest, and `Custodian` admits only `StartMove` (B.3). So G9's "Custody
… commits only `Seal` and `Reconfigure`" is already code-level in the custodian. The
keeper-side check (KK8, NK7) and the `tenure` conjunct in `valid_next` are defence in depth.

The one consumer need they serve is LC2 (`custody_epoch_holds_no_rtdb_state`). That is what lets
RTDB skip the competing-seal wait on `Fenced{tenure: Custody}` (G.5).

**Fix.** Keep KK8, but cite LC2 and RTDB §4.2 ("the lease rule decides the next writer") as its
reason in A.2 G9. If the owner chooses U0(a) (managed grants), KK8 and the tenure become
redundant with the grant generation and should be deleted. The design must not carry both.

---

## Points checked and found sound (not findings)

- **E7/U5 `End`.** It replaces `delete` without losing RTDB semantics. RTDB never reads a deleted stream (`rtdb.md:793`, "mapped to `rtdb/unknown-database`"), and it needs a closed source to stay readable (`recovery.rs:1271`). `End` keeps records until a `trim`, so both hold.
- **E12 `History::consistency`.** It has 0 RTDB call sites (GL section 0), so deleting it is correct.
- **X14 `Params` in the genesis.** This fits RTDB better than today's binding lower bound (`rtdb.md` §4.3 "lower bound on the configured per-stream quota across all keepers").
- **`Fenced.tenure`.** It has a real RTDB use: the competing-seal wait in `rtdb.md` §4.2 and §4.14.
