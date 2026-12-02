import Logkeeper.Generated.Verus
import Logkeeper.Legacy.StreamIO

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated

open Logkeeper.Legacy

private theorem indexed_members {T : Type} [Nonempty T] (xs : List T) (p : T → Prop) :
    (∀ i : Int, (0 ≤ i ∧ i < (↑xs.length : Int)) → p (seqIndex xs i)) ↔
      ∀ x ∈ xs, p x := by
  constructor
  · intro all x mem
    obtain ⟨i, hi⟩ := List.mem_iff_getElem?.mp mem
    have within := List.getElem?_eq_some_iff.mp hi
    obtain ⟨bounds, _⟩ := within
    simpa [seqIndex, hi] using all (i : Int) ⟨by omega, by omega⟩
  · intro all i ⟨nonnegative, bounds⟩
    have hi : i.toNat < xs.length := by omega
    have mem := List.getElem_mem (l := xs) hi
    simpa [seqIndex, nonnegative, List.getElem?_eq_getElem hi] using all _ mem

private theorem indexed_pairs {T : Type} [Nonempty T] (xs : List T) (p : T → T → Prop) :
    (∀ i j : Int, (0 ≤ i ∧ i < j ∧ j < (xs.length : Int)) → p (seqIndex xs i) (seqIndex xs j)) ↔
      xs.Pairwise p := by
  rw [List.pairwise_iff_getElem]
  constructor
  · intro all i j hi hj order
    simpa [seqIndex, List.getElem?_eq_getElem hi, List.getElem?_eq_getElem hj] using
      all (i : Int) (j : Int) ⟨by omega, by omega, by omega⟩
  · intro all i j ⟨lower, order, upper⟩
    have hi : i.toNat < xs.length := by omega
    have hj : j.toNat < xs.length := by omega
    have nonneg : 0 ≤ j := by omega
    simpa [seqIndex, lower, nonneg, List.getElem?_eq_getElem hi, List.getElem?_eq_getElem hj] using
      all i.toNat j.toNat hi hj (by omega)

namespace stream_keeper

open StreamJournal

theorem link_live {P : Type} (k : Keeper P) (created : k.created = true) :
    live k.deleted ↔ k.live := by
  simp [live, Keeper.live, created]

theorem link_seal_matches (sameOwner : Bool) (stored requested : Nat) :
    seal_matches sameOwner stored requested ↔ StreamIO.SealMatches sameOwner stored requested :=
  Iff.rfl

theorem link_record_charge (len : Nat) (within : len < 2 ^ 64) :
    record_charge len = StreamIO.RecordCharge len := by
  unfold record_charge StreamIO.RecordCharge
  split
  · omega
  · rw [clipUnsigned_nat 64 len within]
    omega

-- Model epoch zero is the initial sentinel. Real epochs, including wire epoch
-- zero, are shifted by one in the model.
theorem link_may_seal {P : Type} (k : Keeper P) (promise : Option Nat)
    (epoch holder : Nat) (projected : k.promised = (promise.map (· + 1)).getD 0) :
    may_seal promise.isSome (promise.getD 0) epoch (decide (k.identity = holder)) ↔
      SealAllowed k (epoch + 1) holder := by
  cases promise <;> simp [may_seal, SealAllowed, projected]

theorem link_preserves_head {P : Type} [DecidableEq P] (k : Keeper P) (next : History P) (start : Nat)
    (enough : k.head ≤ next.length) (unchanged : next.take (start - 1) = k.history.take (start - 1)) :
    preserves_head start k.head (decide
      (next.take k.head = k.history.take k.head)) ↔ SameCommitted k next := by
  simp only [preserves_head, decide_eq_true_eq, SameCommitted, enough, true_and]
  constructor
  · rintro (beyond | same)
    · have h : k.head ≤ start - 1 := by omega
      have cut := congrArg (List.take k.head) unchanged
      simpa [List.take_take, Nat.min_eq_left h] using cut
    · exact same
  · exact Or.inr

theorem link_may_append {P : Type} (k : Keeper P) (epoch : Nat) :
    may_append (decide (k.promised = epoch)) (decide (k.synced = epoch)) ↔ MayAppend k epoch := by
  simp [may_append, MayAppend, Synced]

theorem link_may_trim {P : Type} (k : Keeper P) (epoch through : Nat) (synced : Synced k epoch) :
    may_trim through k.head ↔ MayTrim k epoch through := by
  simp [may_trim, MayTrim, synced]

theorem link_checked_tail {P : Type} (k : Keeper P) (requested : Nat) :
    checked_tail k.tail requested = (check k).tail := rfl

theorem link_read_head {P : Type} (k : Keeper P) (start max : Nat) (page : Page P)
    (returned : readPage k start max = some page) :
    read_head k.head k.tail = page.head := by
  unfold readPage at returned
  split at returned
  · contradiction
  · cases returned
    rfl

theorem link_tombstone {P : Type} (k : Keeper P) (deleting : Bool) :
    tombstone k.deleted deleting ↔ (deleteKeeper k deleting).deleted = true := by
  cases deleting <;> simp [tombstone, deleteKeeper]

theorem link_append_retry {P : Type} [DecidableEq P] (history : History P)
    (floor holder epoch lsn : Nat) (payload : P) (retained : floor ≤ lsn) (old : lsn ≤ history.length) :
    append_retry true lsn history.length (decide (history[lsn - 1]? = some ⟨epoch, payload⟩)) ↔
      appendAt history floor holder epoch holder epoch lsn payload = .retry := by
  have notNext : lsn ≠ history.length + 1 := by omega
  simp [append_retry, appendAt, retained, Nat.not_lt_of_ge retained, old, notNext]

theorem link_may_read {P : Type} (k : Keeper P) (start max : Nat) :
    may_read k.floor start ↔ (readPage k start max).isSome = true := by
  simp only [may_read, readPage]
  split <;> simp_all <;> omega

theorem link_sync_head_valid (current head tail floor : Nat) :
    sync_head_valid current head tail floor ↔ StreamIO.SyncHeadAdmitted current head tail floor := by
  unfold sync_head_valid StreamIO.SyncHeadAdmitted
  omega

end stream_keeper

end Logkeeper.Generated
