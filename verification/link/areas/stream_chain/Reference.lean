import Logkeeper.Attest.Keeper

set_option autoImplicit false

namespace Logkeeper.Generated.stream_chain

open Logkeeper.Attest Logkeeper.Kernel

variable {Payload Digest : Type}

/-- Project the durable certificate fact supplied by the published inventory. -/
def publishedCertificateEvidence (verified : Bool) : Bool := verified

/-- Root of a keeper's ledger through the requested record count. -/
def rootAt (hash : Hashing Digest) (history : History Payload Digest)
    (view : List (Entry Payload)) (size : Nat) : Digest :=
  Merkle.mth hash.records (((records view).take size).map history.leaf)

/-- The two coordinates determine an entry count. Check that the front of that
    length has exactly those coordinates. -/
def cutWitness (view : List (Entry Payload)) (size link : Nat) : Prop :=
  let front := view.take (size + link)
  (records front).length = size ∧ (links front).length = link

/-- Links in a keeper entry log carry the number of records preceding them. -/
def Positioned (view : List (Entry Payload)) : Prop :=
  ∀ i body, (links view)[i]? = some body →
    ∃ before after, view = before ++ Entry.link body :: after ∧
      (links before).length = i ∧ body.at = (records before).length

theorem count_entries (front : List (Entry Payload)) :
    (records front).length + (links front).length = front.length := by
  induction front with
  | nil => rfl
  | cons entry rest ih =>
      cases entry <;>
        simp [records, links, List.filterMap_cons, Entry.record?, Entry.link?] at * <;> omega

private theorem position_bounds {view front : List (Entry Payload)} (placed : Positioned view)
    (isFront : front <+: view) {i : Nat} {body : Link}
    (atIndex : (links view)[i]? = some body) :
    ((links front).length ≤ i → (records front).length ≤ body.at) ∧
      (i < (links front).length → body.at ≤ (records front).length) := by
  obtain ⟨before, after, entries, beforeLinks, bodyAt⟩ := placed i body atIndex
  have pre : before <+: view := ⟨Entry.link body :: after, entries.symm⟩
  have incl : before ++ [Entry.link body] <+: view :=
    ⟨after, by simpa [List.append_assoc] using entries.symm⟩
  have inclLinks : (links (before ++ [Entry.link body])).length = i + 1 := by
    simp only [links, List.filterMap_append, List.filterMap_cons, Entry.link?,
      List.filterMap_nil, List.length_append, List.length_cons, List.length_nil]
    change (links before).length + 1 = i + 1
    rw [beforeLinks]
  constructor
  · intro linkBound
    have len : front.length ≤ before.length := by
      by_cases within : front.length ≤ before.length
      · exact within
      · have includesLength : (before ++ [Entry.link body]).length ≤ front.length := by
          simp only [List.length_append, List.length_cons, List.length_nil]
          omega
        have includes := List.prefix_of_prefix_length_le incl isFront includesLength
        have includesLinks := (links_prefix includes).length_le
        omega
    rw [bodyAt]
    exact (records_prefix (List.prefix_of_prefix_length_le isFront pre len)).length_le
  · intro linkBound
    have len : before.length ≤ front.length := by
      by_cases includes : before.length ≤ front.length
      · exact includes
      · have precedes := List.prefix_of_prefix_length_le isFront pre (by omega)
        have precedesLinks := (links_prefix precedes).length_le
        omega
    rw [bodyAt]
    exact (records_prefix (List.prefix_of_prefix_length_le pre isFront len)).length_le

private theorem previous_at (ats : List Nat) {link : Nat} (positive : 0 < link)
    (within : link ≤ ats.length) :
    (ats.take link).getLast? = ats[link - 1]? := by
  rw [List.getLast?_eq_getElem?, List.length_take, Nat.min_eq_left within,
    List.getElem?_take_of_lt (by omega)]

/-- The kernel's adjacent link checks name exactly the entry front with the
    requested record and link counts in a positioned log. -/
theorem kernel_cut_iff {view : List (Entry Payload)} (placed : Positioned view) {size link : Nat}
    (sizeBound : size ≤ (records view).length) (linkBound : link ≤ (links view).length) :
    CutOK ((links view).map Link.at) size link ↔ cutWitness view size link := by
  let front := view.take (size + link)
  have isFront : front <+: view := List.take_prefix ..
  have total : size + link ≤ view.length := by
    have counts := count_entries view
    omega
  have frontLen : front.length = size + link := by
    simp [front, List.length_take, Nat.min_eq_left total]
  have countFront := count_entries front
  have frontLinks := (links_prefix isFront).length_le
  have mapBound : link ≤ ((links view).map Link.at).length := by simpa using linkBound
  change CutOK ((links view).map Link.at) size link ↔
    (records front).length = size ∧ (links front).length = link
  constructor
  · intro cut
    have enough : link ≤ (links front).length := by
      by_cases enough : link ≤ (links front).length
      · exact enough
      · have index : link - 1 < (links view).length := by omega
        let prior := (links view)[link - 1]'index
        have atIndex : (links view)[link - 1]? = some prior := List.getElem?_eq_getElem index
        have lo := cut.2.1
        rw [previous_at _ (by omega) mapBound, List.getElem?_map, atIndex] at lo
        have fits : prior.at ≤ size := by simpa using lo
        have exceeds := (position_bounds placed isFront atIndex).1 (by omega)
        omega
    have noExtra : (links front).length ≤ link := by
      by_cases bounded : (links front).length ≤ link
      · exact bounded
      · have index : link < (links view).length := by omega
        let next := (links view)[link]'index
        have atIndex : (links view)[link]? = some next := List.getElem?_eq_getElem index
        have hi := cut.2.2
        rw [List.getElem?_map, atIndex] at hi
        have fits : size ≤ next.at := by simpa using hi
        have exceeds := (position_bounds placed isFront atIndex).2 (by omega)
        omega
    exact ⟨by omega, by omega⟩
  · rintro ⟨rs, ls⟩
    refine ⟨mapBound, ?_, ?_⟩
    · by_cases first : link = 0
      · simp [first]
      · have index : link - 1 < (links view).length := by omega
        let prior := (links view)[link - 1]'index
        have atIndex : (links view)[link - 1]? = some prior := List.getElem?_eq_getElem index
        rw [previous_at _ (by omega) mapBound, List.getElem?_map, atIndex]
        have fits := (position_bounds placed isFront atIndex).2 (by omega)
        simpa [← rs] using fits
    · by_cases index : link < (links view).length
      · let next := (links view)[link]'index
        have atIndex : (links view)[link]? = some next := List.getElem?_eq_getElem index
        rw [List.getElem?_map, atIndex]
        have fits := (position_bounds placed isFront atIndex).1 (by omega)
        simpa [← rs] using fits
      · have noneAt : (links view)[link]? = none := List.getElem?_eq_none (by omega)
        simp [noneAt]

end Logkeeper.Generated.stream_chain
