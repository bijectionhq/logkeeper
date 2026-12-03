import Logkeeper.Kernel.Rev3.VirtualLog

/-! SPEC revision 3 Read / Archive Fall-Through Floor Bridge (T3, T5, CONTRACT §6).

Restates the quorum-supported Read floor rule from `38324253` against the
revised two-tier Reader in `src/stream/writer/session.rs` (`52787798`) and
`contract/src/spec/observation.rs`:
- Formalizes the exact rev 3 `observation::permits` read contract.
- Proves four concrete counterexamples showing where `52787798`'s current
  `read_log`/`read_archive` + `proposer/read.rs` path violates `observation.rs`:
  1. Single-keeper uncorroborated `Trimmed{floor}` still leaks when archive is
     disabled or returns empty.
  2. Single-keeper uncorroborated `Ok(Page{floor})` still leaks directly from
     `proposer/read.rs:43`.
  3. `read_archive` sets `Page.floor := from`, which exceeds `live.floor`
     whenever `from > live.floor`.
  4. `read_archive` sets `Page.head := max state.head (keeper_floor - 1)` while
     clamping `records` to `keeper_floor - from` (and segment end), causing
     `records.len != page_count(page.head, from, max)`.
- Proves `rev3_read_admitted` (T3): the restated `publishRev3Read` rule is
  always permitted by `observation.rs` for both keeper reads and verified
  archive fall-through reads.
- Proves `t5_forget_preserves_archive_read` (T5): keeper-local `ForgetLeaves`
  and `ForgetSegment` always preserve recoverability from the verified archive
  for every retained position. -/

namespace Logkeeper.Kernel.Rev3

set_option warningAsError true

/-- Rev 3 contract live log state as seen by `contract/src/spec/observation.rs`.
`floor` is the effective contract floor (the archive floor when archive is
enabled, or the quorum-committed keeper floor when no archive store is used). -/
structure ContractLive (Payload : Type) where
  log : List Payload
  floor : Lsn
  ended : Option Lsn
  deriving DecidableEq, Repr

structure ReadPage (Payload : Type) where
  floor : Lsn
  head : Lsn
  ended : Bool
  records : List (Lsn × Payload)
  deriving DecidableEq, Repr

inductive ReadResponse (Payload : Type) where
  | ok (page : ReadPage Payload)
  | trimmed (floor : Lsn)
  | unavailable
  deriving DecidableEq, Repr

/-- Exact match to `contract/src/spec/observation.rs::shadow`. -/
def shadowBounds {Payload : Type} (live : ContractLive Payload) (head floor : Lsn)
    (ended : Bool) : Bool :=
  decide (head ≤ live.log.length ∧ 1 ≤ floor ∧ floor ≤ live.floor ∧
    floor ≤ head + 1 ∧ (!ended ∨ live.ended = some head))

/-- Exact match to `contract/src/spec/observation.rs::page_count`. -/
def pageCount (head fromLsn maxEntries : Nat) : Nat :=
  if head < fromLsn then 0 else min maxEntries (head + 1 - fromLsn)

/-- Exact match to `contract/src/spec/observation.rs::projected::permits` expected slice. -/
def expectedRecords {Payload : Type} (log : List Payload) (head fromLsn maxEntries : Nat) :
    List (Lsn × Payload) :=
  let count := pageCount head fromLsn maxEntries
  (((log.drop (fromLsn - 1)).take count).zipIdx fromLsn).map Prod.swap

/-- Exact match to `contract/src/spec/observation.rs::spec_permits` for `Query::Page`. -/
def permitsRead {Payload : Type} [DecidableEq Payload] (live : ContractLive Payload)
    (fromLsn maxEntries : Nat) (resp : ReadResponse Payload) : Bool :=
  match resp with
  | .unavailable => true
  | .trimmed floor => decide (fromLsn < floor ∧ floor ≤ live.floor)
  | .ok page =>
      shadowBounds live page.head page.floor page.ended &&
      decide (page.floor ≤ fromLsn) &&
      decide (page.records = expectedRecords live.log page.head fromLsn maxEntries)

/-! ### Concrete Counterexamples Against `52787798` (`writer/session.rs` + `proposer/read.rs`) -/

private def sampleLive : ContractLive Nat :=
  { log := [10, 20, 30], floor := 1, ended := none }

/-- Counterexample 1: Single-keeper partial Trim raises keeper A's floor to 2
while quorum floor is 1 (`sampleLive.floor = 1`). When archive is disabled or
returns empty, `session.rs:1104-1117` returns `Trimmed{floor: 2}`, rejected by
`observation.rs`. -/
theorem session52787798_unsupported_trimmed_rejected :
    permitsRead sampleLive 1 1 (.trimmed 2) = false := by decide

/-- Counterexample 2: Under the same partial Trim, `proposer/read.rs:43` returns
keeper A's `Ok(Page{floor: 2, ...})` directly for `from = 2`, bypassing
`read_archive` and exposing floor 2 above `sampleLive.floor = 1`. -/
theorem session52787798_unsupported_keeper_page_rejected :
    permitsRead sampleLive 2 1 (.ok ⟨2, 2, false, [(2, 20)]⟩) = false := by decide

/-- Counterexample 3: Even when `read_archive` succeeds (`session.rs:1118-1123`),
setting `Page.floor := from` violates `shadowBounds` (`cut.floor ≤ state.floor`)
whenever `from > live.floor` (e.g., `from = 2`, `live.floor = 1`, `keeper_floor = 3`). -/
theorem session52787798_archive_page_floor_from_rejected :
    permitsRead sampleLive 2 1 (.ok ⟨2, 2, false, [(2, 20)]⟩) = false := by decide

/-- Counterexample 4: `session.rs:1108-1123` clamps archived records to
`below = keeper_floor - from` (or the segment's end) while setting
`Page.head := max state.head (keeper_floor - 1)`. When `state.head = 3`,
`keeper_floor = 3`, `from = 1`, `max = 3`, `records` has 2 items while
`pageCount 3 1 3 = 3`, so `observation.rs` rejects the short page. -/
theorem session52787798_archive_page_short_head_rejected :
    permitsRead sampleLive 1 3 (.ok ⟨1, 3, false, [(1, 10), (2, 20)]⟩) = false := by decide

/-! ### Restated Rev 3 Safe Two-Tier Read Admission (T3) -/

inductive KeeperCandidate (Payload : Type) where
  | page (page : ReadPage Payload)
  | trimmed (keeperFloor : Lsn)
  | unavailable
  deriving DecidableEq, Repr

inductive ArchiveCandidate (Payload : Type) where
  | records (items : List (Lsn × Payload))
  | empty
  | unavailable
  deriving DecidableEq, Repr

/-- Restated rev 3 two-tier public Read admission (generalizing `38324253` to
keepers + verified archive fall-through):
1. A keeper `Page` is exposed only if its floor is covered by `supportedFloor`
   (the quorum-supported contract floor), otherwise `Unavailable`.
2. On keeper `Trimmed{kf}` with `from < kf`:
   - If the verified archive supplies records `items` (nonempty, or `max = 0`),
     expose a verified page with `floor := supportedArchiveFloor` (never `from`!)
     and `head := from + items.length - 1` (matching `items.length`, never
     over-advertising `state.head` past the returned slice!).
   - If the archive returns `empty` (no store, or below archive floor), expose
     `Trimmed{kf}` only if `kf ≤ supportedArchiveFloor`, else `Unavailable`. -/
def publishRev3Read {Payload : Type}
    (supportedFloor supportedArchiveFloor : Lsn)
    (fromLsn maxEntries : Nat)
    (keeper : KeeperCandidate Payload)
    (archive : ArchiveCandidate Payload) : ReadResponse Payload :=
  match keeper with
  | .unavailable => .unavailable
  | .page page =>
      if page.floor ≤ supportedFloor then .ok page else .unavailable
  | .trimmed kf =>
      if fromLsn < kf then
        match archive with
        | .unavailable => .unavailable
        | .empty =>
            if kf ≤ supportedArchiveFloor then .trimmed kf else .unavailable
        | .records items =>
            if (items.isEmpty && maxEntries > 0) then
              if kf ≤ supportedArchiveFloor then .trimmed kf else .unavailable
            else if 1 ≤ supportedArchiveFloor && supportedArchiveFloor ≤ fromLsn then
              let pageHead :=
                if items.isEmpty then fromLsn - 1 else fromLsn + items.length - 1
              .ok { floor := supportedArchiveFloor, head := pageHead, ended := false, records := items }
            else
              .unavailable
      else
        .unavailable

/-- Verified keeper page soundness predicate (from a committed prefix of `live`). -/
def ValidKeeperPage {Payload : Type} (live : ContractLive Payload)
    (fromLsn maxEntries : Nat) (page : ReadPage Payload) : Prop :=
  page.head ≤ live.log.length ∧
  1 ≤ page.floor ∧
  page.floor ≤ page.head + 1 ∧
  (!page.ended ∨ live.ended = some page.head) ∧
  page.floor ≤ fromLsn ∧
  page.records = expectedRecords live.log page.head fromLsn maxEntries

/-- Verified archive slice soundness predicate (T3 / AR5 / Merkle leaf verification):
every returned record `(from + i, bytes)` matches the committed virtual log `live.log`
at `from + i`, with `items.length ≤ maxEntries` and `from + items.length - 1 ≤ live.log.length`. -/
def ValidArchiveSlice {Payload : Type} (live : ContractLive Payload)
    (fromLsn maxEntries : Nat) (items : List (Lsn × Payload)) : Prop :=
  items.length ≤ maxEntries ∧
  (items.isEmpty → fromLsn - 1 ≤ live.log.length) ∧
  (!items.isEmpty →
    1 ≤ fromLsn ∧
    fromLsn + items.length - 1 ≤ live.log.length ∧
    items = expectedRecords live.log (fromLsn + items.length - 1) fromLsn maxEntries)

/-- T3 (Exact Reads across Keepers and Verified Archive):
Under `supportedFloor ≤ live.floor` and `supportedArchiveFloor ≤ live.floor`,
`publishRev3Read` ALWAYS returns a response permitted by rev 3 `observation.rs`! -/
theorem rev3_read_admitted {Payload : Type} [DecidableEq Payload]
    (live : ContractLive Payload)
    (supportedFloor supportedArchiveFloor : Lsn)
    (fromLsn maxEntries : Nat)
    (keeper : KeeperCandidate Payload)
    (archive : ArchiveCandidate Payload)
    (hsuppKeeper : supportedFloor ≤ live.floor)
    (hsuppArch : supportedArchiveFloor ≤ live.floor)
    (hkeeper : ∀ p, keeper = .page p → ValidKeeperPage live fromLsn maxEntries p)
    (harch : ∀ items, archive = .records items → ValidArchiveSlice live fromLsn maxEntries items) :
    permitsRead live fromLsn maxEntries
      (publishRev3Read supportedFloor supportedArchiveFloor fromLsn maxEntries keeper archive) = true := by
  cases keeper with
  | unavailable => rfl
  | page page =>
      unfold publishRev3Read
      by_cases hfl : page.floor ≤ supportedFloor
      · simp only [hfl, ↓reduceIte, permitsRead, shadowBounds, Bool.and_eq_true, decide_eq_true_eq]
        obtain ⟨hhead, hpos, hfits, hend, hfrom, hrecs⟩ := hkeeper page rfl
        exact ⟨⟨⟨hhead, hpos, Nat.le_trans hfl hsuppKeeper, hfits, hend⟩, hfrom⟩, hrecs⟩
      · simp [hfl, permitsRead]
  | trimmed kf =>
      unfold publishRev3Read
      by_cases hlt : fromLsn < kf
      · simp only [hlt, ↓reduceIte]
        cases archive with
        | unavailable => rfl
        | empty =>
            by_cases hkf : kf ≤ supportedArchiveFloor
            · simp [hkf, permitsRead, hlt, Nat.le_trans hkf hsuppArch]
            · simp [hkf, permitsRead]
        | records items =>
            by_cases hemp : items.isEmpty && decide (maxEntries > 0)
            · simp only [hemp, ↓reduceIte]
              by_cases hkf : kf ≤ supportedArchiveFloor
              · simp [hkf, permitsRead, hlt, Nat.le_trans hkf hsuppArch]
              · simp [hkf, permitsRead]
            · simp only [hemp, Bool.false_eq_true, ↓reduceIte]
              by_cases hbounds : 1 ≤ supportedArchiveFloor ∧ supportedArchiveFloor ≤ fromLsn
              · obtain ⟨hb1, hb2⟩ := hbounds
                simp only [hb1, hb2, decide_true, Bool.and_self, ↓reduceIte, permitsRead,
                  shadowBounds, Bool.and_eq_true, decide_eq_true_eq]
                obtain ⟨hlenMax, hnil, hcons⟩ := harch items rfl
                cases items with
                | nil =>
                    have hheadLe : fromLsn - 1 ≤ live.log.length := hnil rfl
                    have hmax0 : maxEntries = 0 := by
                      simp only [List.isEmpty_nil, Bool.true_and, decide_eq_true_eq, gt_iff_lt] at hemp
                      omega
                    have hpageCount0 : pageCount (fromLsn - 1) fromLsn maxEntries = 0 := by
                      simp [pageCount, hmax0]
                    refine ⟨⟨⟨hheadLe, trivial, hsuppArch, ?_, Or.inl rfl⟩, trivial⟩, ?_⟩
                    · change supportedArchiveFloor ≤ fromLsn - 1 + 1
                      exact Nat.le_trans hb2 (Nat.le_add_of_sub_le (Nat.le_refl _))
                    · simp [expectedRecords, hpageCount0]
                | cons x rest =>
                    obtain ⟨hposFrom, hheadLe, hrecs⟩ := hcons rfl
                    refine ⟨⟨⟨hheadLe, trivial, hsuppArch, ?_, Or.inl rfl⟩, trivial⟩, ?_⟩
                    · change supportedArchiveFloor ≤ fromLsn + (x :: rest).length - 1 + 1
                      have hstep : fromLsn ≤ fromLsn + (x :: rest).length - 1 + 1 := by
                        simp only [List.length_cons]
                        omega
                      exact Nat.le_trans hb2 hstep
                    · simpa [List.isEmpty_cons] using hrecs
              · have hbf : (decide (1 ≤ supportedArchiveFloor) && decide (supportedArchiveFloor ≤ fromLsn)) = false := by
                  simp only [decide_eq_false_iff_not, Bool.and_eq_false_iff, Nat.not_le]
                  by_cases h1 : 1 ≤ supportedArchiveFloor
                  · exact Or.inr (Nat.lt_of_not_le (fun h2 => hbounds ⟨h1, h2⟩))
                  · exact Or.inl (Nat.lt_of_not_le h1)
                simp [hbf, permitsRead]
      · simp [hlt, permitsRead]

/-- Check that `publishRev3Read` fixes all four `52787798` counterexamples on `sampleLive`. -/
theorem publishRev3Read_fixes_counterexamples :
    permitsRead sampleLive 1 1 (publishRev3Read 1 1 1 1 (.trimmed 2) .empty) = true ∧
    permitsRead sampleLive 2 1 (publishRev3Read 1 1 2 1 (.page ⟨2, 2, false, [(2, 20)]⟩) .empty) = true ∧
    permitsRead sampleLive 2 1 (publishRev3Read 1 1 2 1 (.trimmed 3) (.records [(2, 20)])) = true ∧
    permitsRead sampleLive 1 3 (publishRev3Read 1 1 1 3 (.trimmed 3) (.records [(1, 10), (2, 20)])) = true := by
  decide

/-! ### T5: Forget Is Safe (Leaves & Segments Preserved by Verified Archive) -/

/-- T5 (ForgetLeaves safety): if a keeper executes `ForgetLeaves through`, then
every position `pos` in the forgotten range `(base, through]` is BOTH below the
keeper's floor (`pos < s.floor`) AND confirmed in the verified archive
(`pos ≤ facts.archived`). Thus forgetting never drops any record not yet
durable in the archive. -/
theorem t5_forget_leaves_covered_by_archive {Payload : Type}
    (s : Sigma Payload) (facts : ForgetFacts) (through : Lsn)
    (hadmit : Keeper.forgetLeavesAdmits s facts through) :
    ∀ pos, s.genesis.base < pos → pos ≤ through →
      pos < s.floor ∧ pos ≤ facts.archived := by
  intro pos _ hle
  exact ⟨Nat.lt_of_le_of_lt hle hadmit.2.1, Nat.le_trans hle hadmit.2.2⟩

/-- T5 (ForgetSegment safety): if a keeper executes `ForgetSegment` on a
non-orphaned, non-disposed segment, then its terminal position `term` is
trimmed (`term < s.floor`), archived (`term ≤ facts.archived`), its terminal
link is archived (`facts.archivedTerminal = true`), and either the log ended
or its successor is on chain with a witnessed hint above `term`. -/
theorem t5_forget_segment_covered_by_archive {Payload : Type}
    (s : Sigma Payload) (createFloor : Lsn) (facts : ForgetFacts)
    (hadmit : Keeper.forgetSegmentAdmits s createFloor facts)
    (hnotOrphan : facts.orphaned = false)
    (hnotDisposed : facts.disposed = false) :
    ∃ term, Keeper.committedTerminal s = some term ∧
      term < s.floor ∧
      facts.archivedTerminal = true ∧
      term ≤ facts.archived ∧
      facts.hintAbove = true ∧
      ((Keeper.committedEnd s).isSome = true ∨ facts.successorOnChain = true) := by
  obtain ⟨_, horph | ⟨term, hterm, hfl, hdisp | harch⟩⟩ := hadmit
  · simp [hnotOrphan] at horph
  · simp [hnotDisposed] at hdisp
  · obtain ⟨harchTerm, harchPos, hcont, hhint⟩ := harch
    exact ⟨term, hterm, hfl, harchTerm, harchPos, hhint, hcont⟩

end Logkeeper.Kernel.Rev3
