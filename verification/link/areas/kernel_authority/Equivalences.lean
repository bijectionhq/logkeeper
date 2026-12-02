import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.kernel_authority.Projection
import Logkeeper.Kernel.Entry
import Logkeeper.Kernel.Quorum

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.kernel_authority

open Classical

private instance : Nonempty Kernel.Ensemble := ⟨[]⟩
private instance : Nonempty (Kernel.Member × Kernel.Zone) := ⟨(⟨0, 0⟩, 0)⟩

theorem link_majority (n : UInt8) (count : Nat) :
    majority n count ↔ Kernel.majority (ensembleSize n) count := by
  unfold majority Kernel.majority ensembleSize
  omega

private def afterLink (replace : Kernel.Ensemble → Nat → Kernel.Member × Kernel.Zone → Kernel.Ensemble)
    (ensemble : Kernel.Ensemble) : Kernel.Link → Kernel.Ensemble
  | .reconfigure _ _ slot member zone _ => replace ensemble slot (member, zone)
  | _ => ensemble

theorem link_gov {Payload : Type} (g : Kernel.Genesis) (log : List (Kernel.Entry Payload))
    (i : Nat) :
    (Kernel.links (log.take i)).foldl (afterLink spec_govern_slot) g.members = Kernel.gov g log i := by
  have replace_eq {A : Type} [Nonempty A] (old : List A) (slot : Nat) (item : A) :
      spec_govern_slot old slot item = old.set slot item := by
    apply List.ext_getElem
    · simp [spec_govern_slot, seqNew]
    · intro j _ hj
      have bound : j < old.length := by simpa using hj
      by_cases atSlot : j = slot
      · simp [spec_govern_slot, seqNew, List.getElem_set, atSlot]
      · have h : (j : Int) ≠ (slot : Int) := by omega
        simp [spec_govern_slot, seqNew, List.getElem_set, h, Ne.symm atSlot, seqIndex,
          List.getElem?_eq_getElem bound]
  have afterLink_eq : afterLink spec_govern_slot = Kernel.applyLink := by
    funext ensemble link
    cases link <;> simp [afterLink, Kernel.applyLink, replace_eq]
  rw [afterLink_eq]
  rfl

theorem link_voters {Payload : Type} (g : Kernel.Genesis) (log : List (Kernel.Entry Payload))
    (i : Nat) :
    spec_voter_ensembles (Kernel.gov g log i) (match log[i]? with
      | some (.link (.reconfigure ..)) => some (Kernel.gov g log (i + 1))
      | _ => none) = Kernel.voters g log i := by
  cases atEntry : log[i]? with
  | none => simp [Kernel.voters, atEntry, spec_voter_ensembles, seqNew]
  | some entry =>
    cases entry with
    | record _ => simp [Kernel.voters, atEntry, spec_voter_ensembles, seqNew]
    | link link => cases link <;> simp [Kernel.voters, atEntry, spec_voter_ensembles, seqNew]

theorem link_epoch_at (ats epochs : List Nat) (atLsn : Nat) :
    spec_epoch_at (ats.map Lsn.mk) epochs ⟨atLsn⟩ = Kernel.epochAt ats epochs atLsn := by
  induction ats generalizing epochs with
  | nil => simp [spec_epoch_at, Kernel.epochAt]
  | cons position rest ih =>
    cases epochs with
    | nil => simp [spec_epoch_at, Kernel.epochAt]
    | cons epoch tail =>
      rw [List.map_cons, spec_epoch_at]
      by_cases before : position < atLsn
      · have after : ¬ atLsn ≤ position := by omega
        simp [seqIndex, after, ih, Kernel.epochAt, before, List.getLast?_cons]
        cases ((rest.zip tail).takeWhile (fun link => decide (link.1 < atLsn))).getLast? <;> rfl
      · have after : atLsn ≤ position := by omega
        simp [seqIndex, after, Kernel.epochAt, before]

private def linkClass : Kernel.Link → LinkClass
  | .seal .. => .Seal
  | .reconfigure .. => .Reconfigure
  | .end_ .. => .End

private noncomputable def moved (genesis : Kernel.Genesis) (before : Kernel.Ensemble) : Kernel.Link → Bool
  | link@(.reconfigure _ _ slot member zone _) => decide
      (slot < before.length ∧ before[slot]? ≠ some (member, zone) ∧
        Kernel.Distinct (Kernel.applyLink before link) ∧
        Kernel.DomainOK (Kernel.applyLink before link) genesis.params.f)
  | _ => false

theorem link_valid_next {Payload : Type} (g : Kernel.Genesis) (log : List (Kernel.Entry Payload))
    (link : Kernel.Link) (atHead : Bool)
    (atHead_eq : atHead = true ↔ link.at = (Kernel.records log).length) :
    let chain := Kernel.links log
    let epoch := Kernel.chainEpoch chain
    link_rules (linkClass link) atHead
      epoch.isSome (epoch.getD 0) link.epoch (Kernel.endSize chain).isSome
      (moved g (chain.foldl Kernel.applyLink g.members) link) ↔ Kernel.ValidNext g log link := by
  dsimp
  cases he : Kernel.chainEpoch (Kernel.links log) <;>
    cases hz : Kernel.endSize (Kernel.links log) <;>
    cases link <;>
    simp [link_rules, linkClass, moved, Kernel.ValidNext, Kernel.ValidLink, he, hz,
      atHead_eq, Kernel.Link.at, Kernel.Link.epoch, and_assoc, decide_eq_true_eq]

theorem link_domain_ok (ensemble : Kernel.Ensemble) (f : UInt8) :
    (∀ slot ∈ ensemble, zone_count_ok (ensemble.countP (fun item => item.2 == slot.2)) f) ↔
      Kernel.DomainOK ensemble (domainLimit f) := by
  have range : f.toNat < 2 ^ 64 := by have := f.toNat_lt; omega
  have limit (count : Nat) : zone_count_ok count f ↔ count ≤ domainLimit f := by
    simp [zone_count_ok, domainLimit, clipUnsigned_nat _ _ range]
  constructor
  · intro counts
    apply List.all_eq_true.mpr
    intro slot member
    exact decide_eq_true ((limit _).mp (counts slot member))
  · intro valid slot member
    apply (limit _).mpr
    exact of_decide_eq_true (List.all_eq_true.mp valid slot member)

theorem link_cut_ok (ats : List Nat) (size link : Nat) :
    cut_bounds (decide (link ≤ ats.length)) ((ats.take link).getLast?.all fun pos => pos ≤ size)
      (ats[link]?.all fun pos => size ≤ pos) ↔ Kernel.CutOK ats size link := by
  simp [cut_bounds, Kernel.CutOK, and_assoc]

theorem link_rank (synced : Option Kernel.Ballot) (len : Nat) :
    epoch_rank (synced.map Kernel.Ballot.epoch) len = Kernel.rank synced len := by
  simp [epoch_rank, Kernel.rank]

private def collect (note : List Kernel.Ensemble → Kernel.Ensemble → List Kernel.Ensemble)
    (seen : List Kernel.Ensemble) (current : Kernel.Ensemble) : List Kernel.Link → List Kernel.Ensemble
  | [] => seen
  | link :: rest =>
    let next := Kernel.applyLink current link
    collect note (if link.isReconfigure then note seen next else seen) next rest

theorem link_named_ensembles (g : Kernel.Genesis) (known : List Kernel.Link)
    (replies : List (List Kernel.Link)) :
    let initial := known.foldl Kernel.applyLink g.members
    replies.foldl (fun seen links => collect spec_note_named seen initial links) [initial] =
      Kernel.namedEnsembles g known replies := by
  have note_eq {A : Type} [Nonempty A] (old : List A) (item : A) :
      spec_note_named old item = old ++ [item] := by
    apply List.ext_getElem
    · simp [spec_note_named, seqNew]
    · intro j _ bound
      simp only [spec_note_named, seqNew, List.getElem_ofFn, Fin.val_mk]
      by_cases inside : j < old.length
      · have diff : (j : Int) ≠ (old.length : Int) := by omega
        simp [diff, List.getElem_append_left, inside, seqIndex,
          List.getElem?_eq_getElem inside]
      · have last : j = old.length := by simp at bound; omega
        simp [spec_note_named, seqNew, last, List.getElem_append_right]
  have collect_eq (seen : List Kernel.Ensemble) (current : Kernel.Ensemble)
      (links : List Kernel.Link) :
      collect spec_note_named seen current links = seen ++ Kernel.changedEnsembles current links := by
    induction links generalizing seen current with
    | nil => simp [collect, Kernel.changedEnsembles]
    | cons link rest ih =>
      cases link <;> simp [collect, Kernel.changedEnsembles, Kernel.Link.isReconfigure, ih, note_eq,
        List.append_assoc]
  unfold Kernel.namedEnsembles
  generalize known.foldl Kernel.applyLink g.members = initial
  have concat (seen : List Kernel.Ensemble) :
      replies.foldl (fun named links => collect spec_note_named named initial links) seen =
        seen ++ replies.flatMap (Kernel.changedEnsembles initial) := by
    induction replies generalizing seen with
    | nil => simp
    | cons links rest ih => rw [List.foldl_cons, ih, collect_eq, List.flatMap_cons, List.append_assoc]
  exact concat [initial]

end Logkeeper.Generated.kernel_authority
