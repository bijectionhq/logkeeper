# Soundness critique of the unified kernel design

2026-12-02. Reviewed: `verification/kernel/README.md` (the "README") and the boundary files it
unifies (`00-guarantees.md` = GL, `1-authority.md` = B1, `2-takeover.md` = B2,
`3-history.md` = B3, `4-durability.md` = B4, `5-contract.md` = B5), against Logkeeper
`origin/main` `521ad12d` (`/Users/sachaichbiah/code/lk-kernel-design`) and RTDB
`origin/main:dev/doc/rtdb-multi-writer-driven.md`. Nothing was built.

Lens: find a fault schedule, interleaving or adversary within the stated assumptions (README
§A.1) that violates a guarantee; a law that is false or unprovable as stated; or a guarantee
that no law covers. Every finding below was checked against the cited files.

Summary:

| # | Severity | Title |
| --- | --- | --- |
| S1 | **blocking** | `head`/`Observe` with a stale ensemble misses acknowledged records after a move (G5, LV9) |
| S2 | **blocking** | `Join` is "Writers only", but the Custodian's move must send `Join` (G14.2 impossible) |
| S3 | **blocking** | Kernel entries are leaves (digests), while the contract and CAP1 are over bytes. The proof chain needs HInj, which the import rule forbids |
| S4 | important | The ballot's `identity` is no longer bound to the transport identity, and only `Promise` checks the role (A-fresh, TQ3, G9) |
| S5 | important | Amnesia defense removed: `Join{genesis}` revives any `Absent` keeper as a voter. The "lost disk is a new identity" premise was dropped from A.1 |
| S6 | important | The Custody guard refuses the joiner's own promise. LV6/LV8 are false as stated, and the move can wedge |
| S7 | important | The disk reserve admits `Trim`/`End`/`Lose` but not the seal that `Trim` needs, so a full disk can deadlock after writer loss |
| S8 | important | The learner's floor is never set: `Accept` lost `Sync.floor` |
| S9 | important | `idle_ms` is outside `plan_round`'s state, so TQ1 does not hold for the concrete keeper and DUR does not transfer it |
| S10 | minor | `Join` and `Life` rules contradict KK7 and G7 (`Absent` cannot answer `Ended`; `Departed` is unspecified) |
| S11 | minor | Custody confinement is attributed to `valid_next`, which only sees links. `Trim` has no tenure check |
| S12 | minor | `spare` does not exclude keepers that hold a `Departed`/`Gone` copy of the stream |
| S13 | minor | A.1's rule ("G1–G9 use no A-crypto") contradicts A-crypto's own "Used by G7" |
| S14 | minor | G6 says `Full`, B4 says `Busy`; KK15 does not exempt `Seal`/`Reconfigure` links |

---

## S1 (blocking). A stale reader misses acknowledged records after a move

**Claim under test.** G5 (README:92): `head(Acknowledged)` "covers every prior
acknowledgement … never needs the writer". KL21 (README:378) and LV9 (README:430) assert the
same. RTDB needs it: "An ordinary hosted SQL read captures the verified acknowledged head"
(RTDB doc line 606). The same claim holds for a client's `head(Linearizable)`.

**What the design specifies.**
- B.2 `Observe` (README:213): "`head(Acknowledged)` takes the maximum committed `cut` over the
  replies with no confirmation". The README never says which ensemble is asked, and gives
  `Observe` no named-ensembles loop.
- `Observed{cut, floor, promised, ended, retained_bytes, idle_ms, share?}` (README:191)
  carries no chain information, so a reply cannot reveal a `Reconfigure`.
- Locate runs only when a majority answers `Gone` (B1 `1-authority.md:330-331`). `Stale` is
  deleted (X7, E21).
- B1 explicitly hands `Observe` to another boundary: "`Observe` belongs to G5 (boundary
  'observation'), not here" (`1-authority.md:120`). No boundary file owns it, and the README
  restates it in one line.
- A reader's ensemble is a `VerifiedChain`, which is a **lower bound** (G10, HV9, U16,
  README:97, I5 README:283).

**Schedule** (n = 3, f = 1; every step is within A-crash, A-loss and A-writers):
1. Ensemble `E1 = {A,B,C}`, writer W at epoch 5.
2. C becomes unreachable. W's `due` fires and moves C to D. `Reconfigure` at position `p` is
   chosen on `{A,B}` (a majority of both `E1` and `E2 = {A,B,D}`). C never receives it. C
   stays `Live`: nothing makes it `Departed` (no `step` rule does so, and `Discard` is
   maintenance, README:701).
3. B stalls. W appends `r` at `p+1…q`, governed by `E2`, and commits and publishes on
   `{A,D}`. RTDB gets `Ok(q)`.
4. W crashes. A fresh reader holds a `VerifiedChain` that ends before `p`. Any certificate
   older than the move is valid, and lower bounds are allowed. It sends `Observe` to `E1`.
   A is slow. B and C answer `Observed`, with `cut ≤ p+1`. Neither answers `Gone`.
5. `head(Acknowledged)` returns a head below `q`, which violates G5. The same schedule with
   `Observe{b?}` breaks a client's `Linearizable` result.

The `Seal` survives this schedule only because of B1's named-ensembles loop
(`1-authority.md:322-325`), which inspects the winner's **accepted** log, not just `cut`.
`Observe` has no equivalent. If the `Reconfigure` sits in B's log above B's `cut`, even a
cut-based loop misses it. So the loop has to look at accepted links, as `Seal` does.

**Fix.**
1. `Observed` gains `links: Vec<(index, Link)>`: the links in `log[known_links..]`, accepted
   ones included, above an index the request supplies (`Observe{b?, after_link}`).
2. `Observe` runs the same named-ensembles loop as `Seal`, read-only. When any reply holds a
   `Reconfigure` after `known`, it adds a majority of every named ensemble, and the result is
   the maximum committed `cut` over those majorities. Put the loop in one pure function
   shared with `Seal` (`authority::named_ensembles`), so it cannot drift (X4's rationale).
3. Restate KL21 with the hypothesis `known ⊑ C(s)` rather than "the reader knows
   `gov(C(s))`".
4. Add TLC scenario `stale-reader-after-move` (W1), and control `observe-no-named-loop`, which
   must break KL21.

Owner: W1 (Lean, TLC) and W6 (`proposer/head.rs`, `outcome.rs`), with W2 for the wire field.
This is not an owner decision: it restores G5 as already stated.

---

## S2 (blocking). The Custodian cannot `Join` a spare

**Evidence.**
- README:197 (B.2 `Join`): "… Joining an `Ended` stream returns `Ended`. **Writers only.**"
- The Custodian has a repairers identity (G9 README:96; `role_allows`; NK9).
- B.3 (README:230): "`Custodian` … runs `Seal(Custody)`, then `Holder(Custody).StartMove`".
- B1's move (`1-authority.md:363`): "`StartMove(slot, d)` sends `Join` to `d`, then
  `Promise b` to `d`". A spare has no state and answers `Gone` to `Promise`
  (`1-authority.md:120`), so `Join` cannot be skipped.

Under the B.2 text, a custodian's `Join` returns `Unauthorized`, which is definite (G9). The
Custody holder can then never add a member, so G14.2 ("The custodian restores idle streams",
README:101), LV6 and LV7 are false, and so is the RTDB need R-G1/A7 that G14 serves. The
deploy runbook depends on this path: "The repairer handles the idle streams: it seals each
one, copies it to a spare as a learner…" (`deploy/README.md:110`).

**Fix.**
- `Join` requires `class ∈ {Writer, Repairer}`. Equivalently, `role_allows(class, tenure)`
  for some tenure. `Join` creates no promise and fences nothing (`1-authority.md:364`), so
  admitting repairers weakens no law.
- Add KK16 `join_roles` and control `NK10 custodian-join-unauthorized`, which must break
  LV6's Lean witness and sim scenario "idle stream, member lost".

---

## S3 (blocking). The kernel is over digests, but the contract and CAP1 are over bytes

**Evidence.**
- README:155: `Entry = Record(LeafDigest) | Link(Link) // a record entry is its leaf; bytes
  are storage`. B1 D12 (`1-authority.md:131`): "A kernel record entry is its leaf (payload
  digest)".
- `σ` (README:177-179) has no payload field. DUR (README:403) refines `Kernel.System` with
  that `σ`.
- B4 decided the opposite for retries (`4-durability.md:116`): "Comparing digests would put
  A-crypto into G3, which GL §1 forbids for the kernel." It keeps byte comparison through
  `PackView`.
- B5's contract state holds bytes: `Live { log: Vec<(Epoch, Bytes)>, … }`
  (`5-contract.md:492`). CAP1 (README:468) claims "the shipped keeper protocol, with WAL and
  crashes, refines the contract".
- C.2 (README:331): `Kernel/*` imports no `Attest.Crypto`. A.1's rule (README:79): G1–G9 use
  no A-crypto.

**Why the claimed chain is unprovable.**
- **BR1/CR1.** To build a `KernelLaws` instance whose `committed` history equals the
  contract's byte history, BR1 needs a map from leaves to bytes. That map exists only under
  HInj, which is A-crypto. So either CAP1 imports A-crypto, which contradicts C.2 and the A.1
  rule, or CAP1 proves linearizability over digests only, which is weaker than G3's "all of
  `rs` committed" and G5's `read`.
- **G4 for bytes.** DUR is over `σ`, which has no bytes. A concrete keeper that loses record
  bytes but keeps their leaves still refines `Kernel.System`. So no law covers "every record
  through `last` is durable on a majority" (G4) for payloads, or `read` returning the
  committed bytes (G5, KL22).
- **Unresolved disagreement.** The README's X-table never names this conflict between B1
  D12 and B4 row 12, so W1 (Lean, leaves) and W3 (Rust, byte comparison) will implement
  different equalities.

**Fix** (design, not an owner decision).
- Parameterize the kernel over an abstract `Payload` with decidable equality:
  `Entry = Record(Payload) | Link`. The keeper compares payloads, which is B4's pack read.
- `leaf : Payload → Digest` appears only at I2 (`Kernel/Interface.lean`). HInj is used only
  under `Attest/*`.
- Below the floor, the abstraction keeps the payload as a ghost. Concretely, a keeper holds
  `leaf(payload)`, and the refinement relation is `concrete.leaf i = leaf (abstract.payload i)`
  for `i < floor`, and byte equality at and above it. DUR then covers bytes above the floor,
  and `read` (KL22) is about bytes.
- Add DU20 `bytes_above_floor_durable`, and the negative control
  `drop-bytes-keep-leaf breaks DU20`.

---

## S4 (important). Ballot identity is unbound, and only `Promise` checks the role

**Evidence.**
- B1 binds the identity: `Ballot = { epoch, identity, proposal } // identity from the
  transport` (`1-authority.md:201`). A-fresh relies on "the keeper also binds the transport
  identity" (`1-authority.md:184-186`).
- Today a mutation requires `owner == identity`, where `identity` is the authenticated
  transport identity (`src/stream/keeper/rules.rs:364-369`, `view.identity`).
- The README's step input is `Ctx{ class, idle_ms }` (README:187), which has **no identity**.
  KK14 (README:354) says `step` is a function of `(Life, req, ctx)` only, so the shell cannot
  add the check without breaking KK14.
- `Observed` and `Fenced` return the full `promised` ballot (README:191-192), so anyone who
  can observe learns `b`.
- B2's holder confirmation requires "`epoch` and transport identity equal the current
  promise" (`2-takeover.md:165`). README `Observe` (README:208) only compares `b = promised`.
- `role_allows` appears only in the `Promise` rule (README:200). `Accept`, `Trim` and `Fetch`
  check `promised = b` and nothing else. KK1 is the only G9 law in A.3 (README:115).

**Consequences.**
- *Under A-writers this is not yet a fork.* But A-fresh ("no two sessions share
  `(identity, proposal)`", README:71) no longer means anything at the keeper: any writer or
  repairer session can issue under another's ballot.
- TQ3 (`holder_confirmation_counts`) is proved for "the holder". In the step as written, a
  repairer's or another writer's `Observe{b}` also resets `touched`. That direction is safe,
  but it is a different law.
- A Custody ballot can `Trim` (README:207 has no tenure check). This contradicts B2's K4
  corollary that "every record, floor move and `End` was proposed under a Writer tenure"
  (`2-takeover.md:357-359`) and RTDB composition C2.
- G9's "`clients` only observe" rests only on the transport ACL
  (`src/stream/transport.rs:315-331`), outside every verified area.

**Fix.**
- `Ctx = { identity, class, idle_ms }`.
- `Promise`, `Accept`, `Fetch` and `Trim` require `b.identity = ctx.identity ∧
  role_allows(ctx.class, b.tenure)`. `Trim` also requires `b.tenure = Writer`. `Observe{b}`
  counts as activity only if `b.identity = ctx.identity`.
- Add KK16 `mutation_authorized`, plus controls `NK11 foreign-identity-accept` and
  `NK12 custody-trim`.
- This is not an owner decision: it restores B1's binding and U13(b)'s "checked locally".

---

## S5 (important). Amnesia defense removed from the keeper; its premise dropped from A.1

**Evidence.**
- Today `Create` admits only a keeper that is named at genesis **and holds the named history
  key**: `may_create = named && key_held && !deleted && !departed`
  (`src/stream/keeper/rules.rs:10-17`, `keeper/state.rs:666-690`). `Join` requires a verified
  authority (`state.rs:692-695`).
- The README's `Join{genesis}` checks only `H(genesis) = stream` and `Life = Absent`
  (README:197, X1 README:35). It does not check membership, and it compares no key.
- GL's A-store premise contained "a lost disk is a new identity" (`00-guarantees.md:68`).
  README A.1's A-store (README:67) drops that clause. Deployment enforces it
  (`deploy/README.md:106`: UUID, certificate and history key live on the instance store, and
  "a keeper that loses its disk is a new keeper"). No law and no kernel check does.
- The Lean `System` has no wipe action (README:305: deliver, lose, dup, crash, …), so
  KL1–KL23 are proved in a model in which amnesia cannot happen.

**Schedule (if the premise fails).** Suppose the identity directory survives a journal wipe,
for example a host restored from an image or a mis-mounted data directory. With n = 3:
1. `x` is committed on `{A,B}`.
2. B is wiped. This is one loss, within f.
3. Any writer's idempotent `create(g)` (G7) sends `Join{genesis}` to B, which becomes
   `Live` with an empty log.
4. A is partitioned. A new seal elects over `{B,C}`. C never got `x`, so the seal adopts a
   history without `x`. G1 and G2.1 are broken.

Today's `key_held` check would refuse step 3.

**Fix.**
- Restore the clause in A.1 as **A-identity**: "a keeper that loses durable state answers only
  under a new `KeeperId`".
- Keep a crypto-free syntactic check: `Join` on `Absent` requires
  `ctx.keeper ∈ genesis.members` (or the joiner slot of a pending move), and that keeper's
  `Member.key` must equal the history public key the keeper currently holds. This is an
  equality on bytes, not a signature verification, so HK4 is preserved.
- Add a `wipe k` action to `Kernel.System` that retires `k`'s identity, and prove KL23 with
  it.

---

## S6 (important). The Custody guard refuses the joiner's promise

**Evidence.**
- The guard (README:202) refuses Custody with `Active` unless `promised = b` or
  `idle_ms ≥ quiet_ms`.
- B1's move sends `Join` and then `Promise b` to `d` (`1-authority.md:363`).
- Today a new copy starts with `touched: Instant::now()` (`src/stream/keeper/state.rs:829`),
  and a fresh `Join` resets `touched` (`state.rs:1676-1677`). B2 keeps "every admitted WAL
  entry except `Create`, `Join` to an existing copy and `Discard`" as activity
  (`2-takeover.md:162-163`). A fresh `Join` is therefore activity, and A-mono sets a new
  copy's `touched` to now.

**Effect.**
- A Custody move's `Promise` to the joiner gets `Active` for `quiet_ms` after the `Join`.
  `kernel_holder` has no rule for `Active` from a learner.
- If the holder treats it as a refusal, R6 (`2-takeover.md:378`, "`last ∈ {Fenced, Active}`
  never yields `Seal`") makes the custodian stop, and a later pass has to open a **second**
  Custody epoch.
- LV6's bound (README:426; `2-takeover.md:403-404`) has no term for this, and LV8's "a
  completed move adds at most one Custody `Seal`" is false.

**Fix.** Use the guard `promised = none ∨ promised = b ∨ b.tenure = Writer ∨ idle ≥ quiet`.
- This is sound: TQ1's proof (`2-takeover.md:330-334`) needs a `k ∈ A ∩ Q` that accepted the
  writer's entry. A keeper with `promised = none` has accepted nothing, so it is never in `A`.
- KK13 and TQ1/TQ2 are unchanged.
- Add control `guard-on-fresh-learner`: the LV6 witness must fail.

---

## S7 (important). Disk-reserve deadlock after writer loss

**Evidence.**
- B4: "Below `reserve_bytes`, new mutations other than `Trim`, `End` and `Lose` get `Busy`"
  (`4-durability.md:532-533`). G6 repeats this (README:93).
- `Trim` requires `promised = b = synced` (README:207), so it needs a completed seal: a
  durable `Promise` plus an `Accept` of the `Seal` link. Neither is admitted from the reserve.

**Schedule.**
1. The keepers fall below the reserve.
2. The only writer that holds a sealed ballot crashes.
3. Every new writer's `Promise` is refused with `Busy`, so no seal completes and no `Trim` can
   ever run. The disk never frees.

This violates G6 ("trim … never returns `Full`"), G13.2 (seal is obstruction-free) and
G14.2, since the Custodian's seal is blocked too. In the case the reserve exists for, the
stream is permanently stuck.

**Fix.**
- Admit every record-free mutation from the reserve: `Promise`, and `Accept` whose new
  entries are only `Seal`/`Reconfigure`/`End` links or empty (publication), plus `Trim` and
  `Lose`.
- The reserve is bounded because LV8 bounds links per contention period and a promise
  overwrites in place.
- State it as KK15' `reserve_admits_record_free`, with controls `reserve-blocks-promise` and
  `reserve-blocks-seal-link`.

---

## S8 (important). The learner's floor is never set

**Evidence.**
- Today's `Sync` carries `floor` (`src/stream/wire.rs:122-133`).
- The README's `Accept{b, start, entries, cut, attachment}` (README:188) does not. `Join`
  creates `cut 0`, and its floor is unspecified (README:197).
- B1 says the learner receives "leaves below the floor and bodies above it"
  (`1-authority.md:265-266`).
- The only operation that moves a floor is `Trim`, and the Holder's move sub-state
  (README:212) issues none.

**Effect.**
- After the move, the new member holds leaves without bytes for `[1, floor)` while its own
  floor is 1. A `read` that falls back to it (README:213) cannot return `Trimmed{floor}`
  (G5, GC8), so it returns nothing or reports damage.
- B4's rule "an admitted copy that loses leaves below its floor is `Gone`"
  (`4-durability.md:112`) and DU18's "gap below the floor" are defined against a floor the
  learner does not have.

**Fix.** Pick one:
- (a) `Accept` carries `floor`, and the keeper sets `floor := max(floor, f)` on a
  replacement/sync `Accept`. `floor ≤` the first byte-carrying position is a precondition.
- (b) The Holder sends `Trim{b, floor−1}` to the learner before the barrier.

(a) is one rule and keeps G6's "the floor moves only under the sealed ballot". Update KK10
and DU18 to match.

---

## S9 (important). `idle_ms` is computed outside the planner, so TQ1 does not transfer

**Evidence.**
- X16 (README:50): `step` takes `idle_ms` as an input and returns `activity`. The shell keeps
  `touched` in a volatile table.
- `plan_round(img: &mut Images, queue, budget, packs, leaves)` (`4-durability.md:247-248`)
  plans a whole round in one pure call, "decide and apply in arrival order". `Activity` is
  not among its inputs or outputs.
- DUR (README:403) refines over `σ`, which deliberately excludes `touched` (DU9).

**Interleaving.**
1. In one round, the writer's `Accept` (activity) and a custodian's `Promise` for the same
   stream are planned back to back.
2. The shell sampled `idle_ms` before planning, so the `Promise` sees `idle_ms ≥ quiet_ms`
   and is granted right after the `Accept` was admitted.
3. TQ1 ("some `k ∈ A ∩ Q` accepted at a local time at least `quiet_ms` before its grant") is
   false for the concrete keeper.

The Lean proof over the atomic step still passes, because no law covers the concrete guard.

**Fix.**
- Thread `Activity` through `plan_round` as a volatile image. The `idle_ms` passed to step
  `i` is computed after the `activity` outputs of steps `< i` for the same stream.
- Add DU20' `guard_sees_prior_activity` in `stream_durable`, and extend DUR's relation to
  `(σ, touched)` with `touched` monotone (A-mono).
- Add control `round-sampled-idle`, which must break TQ1 replay (S scenario "race").

---

## S10 (minor). `Join` and `Life` inconsistencies

- KK7 (README:347): "`Life ≠ Live` leaves the state unchanged and replies `Gone`". `Join` on
  `Absent` creates `Live` (README:197). Restrict KK7 to non-`Join` requests.
- "Joining an `Ended` stream returns `Ended`" (README:197) cannot be decided from `Absent`.
  G7's "`create` of an ended genesis returns `Ended`" (README:94) therefore holds only if some
  genesis member is still `Live` with the `End`. Once every genesis member is `Departed`,
  `create` gets no `Joined` and no `Ended`, which breaks G7's idempotence.
  Fix: `Departed{chain}` answers `Join` with `Ended{size}` when its chain holds `End`, and
  with `Joined`-equivalent "exists elsewhere" otherwise. `create` maps that answer to `Ok`.
- An idempotent re-`Join` of a learner whose log already holds `End` returns `Ended`, which a
  Custody move on an ended-but-untrimmed stream would read as failure. Return `Joined` when
  `Live`.

## S11 (minor). The custody rule is in the wrong function

- B.1's last `valid_next` bullet (README:169) says "a Custody ballot adds no link other than
  `Reconfigure`". `valid_next` sees only links, so it cannot refuse a **record** under
  Custody.
- KK8 and NK7 rely on `tenure_admits` (README:504), which the B.2 `Accept` text (README:205)
  never mentions. Write `tenure_admits` into the `Accept` rule explicitly.
- See also S4 for `Trim`.

## S12 (minor). `spare` and departed copies

- A `Departed` copy refuses `Join` (only `Absent` joins), and `Gone` is absorbing.
- TR2 (`2-takeover.md:366-368`) requires `sp ∉ governing`, enrolled and not quarantined. It
  does not require that the spare holds no `Departed` or `Gone` copy of `s`.
- Today's `spare` takes an `unavailable` list (`src/stream/placement.rs:60-86`). Its unified
  replacement must keep that list, with the probe's `Departed`/`Gone` answers in it.
  Otherwise a deterministic `spare` can choose the same refusing keeper on every pass, which
  breaks LV5/LV6.

## S13 (minor). The assumption rule is self-contradictory

- A.1's rule (README:79) says G1–G9 use no A-crypto.
- A-crypto's own row (README:74) says "Used by G7", and G7 needs `TruncInj` for "an ID is
  never reused".
- State G7's uniqueness clause under A-crypto, or exempt G7 from the rule. With S3 fixed,
  G7 is the only kernel guarantee that touches A-crypto.

## S14 (minor). Reserve naming and link exemptions

- G6 (README:93) promises "never return `Full`". B4 returns `Busy` below the reserve. Pick
  one name in the contract mapping.
- KK15 (README:355) exempts `Trim`, `End` and `Lose` from `Full`. It should also exempt the
  record-free `Accept`s of S7, or a stream at quota cannot be sealed by a new writer. Today's
  quota charge counts records only (`rules.rs:352-353`), so links pass today. The README rule
  "Quota and size checks against `params` give `Full`/`TooLarge`" (README:205) does not say
  so.

---

## Checked and found sound (no finding)

- **Same-epoch ballots across stale `known` chains.** Accepts are sent only after the
  named-ensembles loop (`1-authority.md:318-327`), and promise majorities intersect per
  ensemble, so KL8 holds.
- **Reconfigure chains `E1 → E2 → E3` seen from a seal that only knows `E1`.** Each
  `Reconfigure` is chosen on a majority of its old ensemble, and the loop inspects accepted
  logs. This is exactly what S1 asks `Observe` to copy.
- **`Definite(Fenced)` for a span that crosses a `Reconfigure`.** The first-position rule,
  together with prefix-closed `chosen` and the withhold rule (`1-authority.md:357-359`),
  prevents later adoption.
- **TQ1 with keeper restarts.** A-mono, and a restart setting `touched := now`, are
  conservative (`2-takeover.md:330-334`), apart from S9.
- **Discard and forget.** Both keep the chain and set `departed`, never `Absent`
  (`src/stream/keeper/offline.rs:453-478`, TJ §5.7). No zombie re-creation path exists there.
