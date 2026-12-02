# Applied owner decisions and launch overrides

2026-12-02. The owner asked the coordinator to apply its recommendation on every open decision
and to launch the implementation wave without waiting for approval. This file records what
was applied. It supersedes the "Owner decisions" and "launch checkpoint" wording in
`README.md` sections F and G: every checkpoint listed there is cleared.

## Decisions (all as recommended in README.md section F)

| ID | Applied |
| --- | --- |
| U0 | (b) Re-base on `60294046`, delete managed writer grants at R, and fold historical-cut reads into `head(Acknowledged)` plus `verify_cut`. |
| U1 | (b) Authentication out of acceptance; one `Committed` statement; slim leaf. |
| U2a | (d) Timed originals become RTDB records (effect at c+1, Evidence or Refuse at c+2). Deleting the timed code happens at R. Bijection's acceptance of the f+1 attested-clock premise is recorded as an RTDB/Bijection follow-up and does not block the wave. |
| U2b | Stamp with per-member bounds is in this wave. |
| U3 | Generic n = 2f+1 kernel. Deploy n = 5 for the journal stream and the RTDB root and activation control streams, n = 3 for application streams. |
| U4 | (c) No zone may hold more than f members, checked by keepers and verifiers, with the roster binding. |
| U5 | (c) One `End` link; `end(s, e, size)`; seal and trim are still allowed after `End`. |
| U6 | (d) `View` drops quota; `retained_bytes` is exact for the holding session and advisory for readers. |
| U7 | (c) Delete the replay bookmark; RTDB carries `replay_from` in its record envelope. |
| U8 | (d) Keyed opening becomes a deterministic keyed genesis, a pure function in RTDB's adapter. |
| U9 | (b) Salvage wording plus a page check. |
| U10 | (b) Per-stream `Params` in the genesis. |
| U11 | (b) Seal contract statement: `Fenced` is a witnessed hint, refusals are a set. |
| U12 | (c) Delete `Stale`. |
| U13 | (b) Four-field ballot, checked locally and bound to the transport identity. |
| U14 | (d) Custody tenure plus the keeper-enforced quiet guard; KK8 justified by LC2. |
| U15 | Delete `rebalance`. |
| U16 | Accept all RTDB doc and API corrections. |
| U17 | (c) Roster as journal-stream records. |
| U18 | (b) The keeper destroys unreferenced history keys. |
| U19 | (b) Full sync only, exit on I/O error, free-space reserve. |
| U20 | (b) Unrecoverable damage makes the stream `Gone`; `Lose` is a WAL entry. |
| U21 | (b) The Lean contract is the single source of truth; one handle is one session. |
| U22 | (c) Settlement independence through `trust_base()`. |
| U23 | (b) Strangler on `main` with one switch step S and one retirement step R. |
| U24 | (c) A W9 RTDB adapter that starts against the Phase 2 types. |

## Launch overrides of README.md section G

- **Host.** The owner asked for every Codex lane to run on the design host (`sachas-mini-2`),
  which now has enough free disk. Section G.0's host sheet (M1, M4, mac-mini-1) does not apply.
  The 10,000-seed shards of G.4a and G.4b run sequentially on this host.
- **Lanes.** The workstreams are split into finer lanes with disjoint ownership. The lane
  briefs live in the coordinator's wave directory, and each lane names its parent
  workstream.
- **Registration lines.** To avoid round trips between more than 20 agents, the owner of a
  new child may add its own registration line (`mod x;`, an aggregator `import`, a
  `[[lean_exe]]`, a `run.py` scenario entry, or a Verus area in the CI matrix) to the parent
  file, rebasing to resolve conflicts. All other cross-owner edits still go through requests.

## Coordinator rulings (2026-12-02, from the completion-checklist audit)

- **Conformance case C6.** After `End`, `seal` returns `Ok(size)` with `View.ended`, as X10 and U5(c) say. B1's "seal returns `Ended`" is superseded. Applies to w5-contract-rust, w5-contract-lean and w6-session.
- **Acceptor and Prefix.** C.1 wins: they become `Kernel/Acceptor.lean` and `Kernel/Prefix.lean` (w1-kernel). The top-level `DurableAcceptor.lean` and `PrefixAgreement.lean` move to `Legacy/` and are deleted at R. C.4's end state is corrected to match.
- **KL21–KL22.** w1-kernel owns the theorems and proves them in `Kernel/Laws.lean` over the Observe definitions that w6-machines-lean publishes in `Kernel/Observe.lean`. w6-machines-lean does not state them.
- **`history/src/stamp.rs`.** w4-history owns the file, including `accept_bound` and its `verus_spec` attributes. w7-repair owns the Verus area `time_stamp` and its controls, and asks w4-history for attribute changes.
- **Contract controls.** D.5's NC1–NC30 is superseded by the 43 controls listed in the checklist (`NC.F/H/K/L/R/W.*`), all owned by w5 lanes except the two simulator `Writer` controls (w5-contract-rust).
- **Stretch link `link_gate_advance`.** If it is not attempted, deleting `RoundPublicationOrder` (C.4, E39) rests on `link_gate_release` and `link_gate_halt`.

The completion checklist lives in the coordinator's wave directory. A lane reporting DONE ticks nothing by itself: the coordinator ticks items only against evidence on `origin/main`.

## Joint decisions with RTDB (2026-12-02, RTDB kernel design B.9, applied as recommended)

- **U3 (joint, RTDB) reopens LK U14: Writer seals carry a keeper quiet guard.** `seal` and the
  `Promise` request gain `guard: Guard` with `enum Guard { None, Quiet { ms: u64 } }`. The keeper
  rule becomes: accept a promise for ballot `b` iff `promised = none ∨ promised = b ∨
  (b.tenure = Writer ∧ (guard = None ∨ idle_ms ≥ guard.ms)) ∨ idle_ms ≥ quiet_ms`. The Custody
  rule of U14(d) is unchanged. A Writer seal with `Quiet{ms}` is refused as `Busy`/`Fenced` while
  the stream committed within the last `ms`. That lets RTDB state its Multi takeover bound
  (G14.2) as a theorem instead of a measurement. Safety (G2) is unaffected. This must be in
  the Phase 2 kernel types: w2-types-keeper (`types.rs`, `kernel.rs` rule), w2-kwire (the
  `Promise` field), w1-kernel (KK rules over the guard), w1-tlc (a guarded-seal scenario),
  w6-machines-lean and w6-machines-rust (the `Seal` machine takes the guard), w7-takeover-lean
  and w7-repair (liveness with the guard; the repairer always uses Custody), and
  w5-contract-lean and w5-contract-rust (the `seal` signature).
- **U15 (joint, RTDB) contract alignment.** (1) README G.5's line "Managed grants → `Lease`/`WriterRelease`
  records" becomes "**`Release` records; no `Lease`**": RTDB keeps one `Release{to?, retire}`
  record kind, and retirement is LK `End`. (2) RTDB adopts `replay_from` in its record envelope
  (agrees with U7(c)). (3) Timed originals are ordinary RTDB batches authored by Bijection's
  adapter, not an engine record kind. (4) **LK W9 owns only RTDB `rust/crates/journal-logkeeper/**`**
  and exposes the adapter API. RTDB's W8 (the Codex Multi lane) owns every RTDB call site
  listed in G.5.

## Unified Lean model with RTDB (2026-12-02)

The owner asked for one Lean model of Logkeeper + RTDB. The inventory and its decisions UL1–UL12 are in RTDB `verification/kernel/UNIFIED-LEAN.md` (RTDB `main` `94a0b93e8a`). RTDB composes through Logkeeper's contract (`Contract.Spec`, CAP1), never through kernel internals. Two Logkeeper items are new:

- **K7, stream projection (new lane w10-streams).** `Logkeeper/Streams.lean` and `Logkeeper/Streams/**`: a multi-stream keeper execution (shared WAL, shared identity, the roster on the journal stream) projects to one single-stream `System` execution per stream (`Streams.project_run`), and an action on one stream leaves every other stream's projection unchanged (`Streams.independent`). w10-streams owns these files and adds its registration line to `Logkeeper.lean`.
- **K8, A-writers as a hypothesis structure (w1-kernel).** `Kernel/System.lean` states A-fresh and A-issue as a `WriterDiscipline` structure taken as a hypothesis, so RTDB can discharge it from its tenure theorems instead of assuming it.

K6: w4-attest-lean exports the U18 key-destruction theorem under a stable name RTDB's G12 can cite.

## Joint decisions with Bijection (2026-12-02, Bijection `verification/kernel/README.md` B.8, applied as recommended)

- **J19 (w4-history, w5-contract-rust):** Bijection is a Logkeeper `clients` principal. `stamp` returns its `Stamp` to clients. Logkeeper ships a verifier for `accept_bound` (in `history`, w4-history) that Bijection vendors.
- **J20 / U2a follow-up (closed):** Bijection accepts the f+1 attested-clock premise for its B3 (funded acts) in Multi only. Logkeeper G12's text names Bijection as G12's only safety consumer (w4-history docs).
- **J31 (w80-link):** parameterize `verification/link/run.py` with `--package`, `--namespace`, `--root-import` and `--generators`, and add `--selftest`, at a pushed Logkeeper `main` SHA. RTDB and Bijection vendor the tool at that SHA.
- **J35:** the position-equality theorem lives in RTDB (`r-w10-agreement`), over Logkeeper TM2.

## Metric-free revisions (owner, 2026-12-02)

The owner said: "dont make numbers as targets ... what we want is to have a system that make sense, we dont care about numbers", and asked to revise every choice made to chase a metric. Counts are never gates or reasons. Changes:

1. **`src/stream/repair/pass.rs` line cap withdrawn** (G.2 W7 gate, H.3 CE-I-8, `2-takeover.md` "under 300 lines"). It is replaced by a structural gate: `pass.rs` contains no `Ballot`/epoch comparison, no `idle_ms`, `spare`/`due` or `majority` logic, and every decision goes through `Takeover::decide`; `run_decide_replay.py` agreement stays the behavioural check. Before W7 lands, w7-repair reviews `pass.rs` for code compressed only to fit the old cap and expands it where clarity suffers.
2. **"18 Verus areas" withdrawn as an end state** (X19, D.3, G.4a). The rule is one area per kernel module where shipped code needs verifying. The CI and FI checks list every `verification/verus/*/area.json` with its laws and guarantee, never "exactly 18". Retiring `stream_keeper`, `stream_writer`, `stream_append_batch` and `stream_append_wire` at R requires a law-by-law carry-over table showing where each law now lives, for example `stream_keeper`'s `read_cannot_expose_the_accepted_tail` in a KK law or a `kernel_keeper` `ensures`.
3. **D.4 link list is a floor, not a closed list.** The check is "includes every D.4 gate link, and every registered link has a failing Verus-side and Lean-side control". A stretch link becomes a gate once it lands.
4. **Wording.** U0's "the kernel stays smaller", the `Damaged`/`Restore` deletion's "smaller", and the bookmark deletion's "smaller entries" are struck; their merit reasons (no clock premise in G1–G9 and one authority mechanism; one loss mechanism under G14; U7(c) `replay_from` in RTDB's envelope) carry the decisions. "The 43 controls" and "seven scalar links" now read "the listed controls/links". "Minimal" means guarantee-forced, never fewer lines or files.
5. **Merit gap: frame-size laws.** `stream_accept_wire` must carry `measured_scalar_size_matches_emission` and `measured_record_size_matches_emission` (today in `verification/verus/stream_append_wire/laws.rs`) before `stream_append_wire` is retired.
6. **Merit gap: `RoundPublicationOrder`.** The stretch ruling above is revised. `RoundEvent`, `RoundPublicationOrder` and `reply_has_a_synced_segment_and_published_end` stay until the whole-step link `link_gate_advance` lands; they are not deleted on the strength of `link_gate_release` and `link_gate_halt` alone. Before R deletes `Legacy/**`, confirm that the codec content C.4 keeps from `StreamWAL.lean` is present in the new top-level `Logkeeper/StreamWAL.lean`.
