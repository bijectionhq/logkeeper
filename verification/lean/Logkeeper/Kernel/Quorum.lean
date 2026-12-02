import Logkeeper.Kernel.Entry

namespace Logkeeper.Kernel

set_option warningAsError true

variable {Voter : Type}

def majority (n count : Nat) : Prop := n < 2 * count

instance (n count : Nat) : Decidable (majority n count) :=
  inferInstanceAs (Decidable (_ < _))

def Majority (members : List Voter) (votes : Voter → Bool) : Prop :=
  majority members.length (members.countP votes)

instance (members : List Voter) (votes : Voter → Bool) :
    Decidable (Majority members votes) :=
  inferInstanceAs (Decidable (majority members.length (members.countP votes)))

theorem distinct_configured_votes_are_majority {members voters : List Nat}
    (distinctMembers : members.Nodup) (distinctVotes : voters.Nodup)
    (configured : voters ⊆ members) :
    Majority members voters.contains ↔ members.length < 2 * voters.length := by
  have filteredDistinct := (List.filter_sublist (p := voters.contains) (l := members)).nodup distinctMembers
  have exactVotes : List.Perm (members.filter voters.contains) voters :=
    (List.perm_ext_iff_of_nodup filteredDistinct distinctVotes).mpr (fun voter => by
      simp only [List.mem_filter, List.contains_iff_mem]
      exact ⟨And.right, fun present => ⟨configured present, present⟩⟩)
  rw [Majority, majority, List.countP_eq_length_filter, exactVotes.length_eq]

private theorem disjoint_counts_fit (members : List Voter) (a b : Voter → Bool)
    (disjoint : ∀ replica ∈ members, a replica = true → b replica = false) :
    members.countP a + members.countP b ≤ members.length := by
  induction members with
  | nil => simp
  | cons replica rest prior =>
      have bound := prior (fun other member => disjoint other (List.mem_cons_of_mem _ member))
      have excludes := disjoint replica List.mem_cons_self
      simp only [List.countP_cons, List.length_cons]
      cases leftVote : a replica <;> cases rightVote : b replica <;>
        simp [leftVote, rightVote] at excludes ⊢ <;> omega

theorem majorities_overlap (members : List Voter) (a b : Voter → Bool)
    (first : Majority members a) (second : Majority members b) :
    ∃ replica ∈ members, a replica = true ∧ b replica = true := by
  apply Classical.byContradiction
  intro noOverlap
  have disjoint : ∀ replica ∈ members, a replica = true → b replica = false := by
    intro replica enrolled voted
    cases later : b replica with
    | false => rfl
    | true => exact False.elim (noOverlap ⟨replica, enrolled, voted, later⟩)
  have occupancy := disjoint_counts_fit members a b disjoint
  unfold Majority majority at first second
  omega

theorem durable_fence_excludes_stale_majority (members : List Voter)
    (promised accepts : Voter → Bool)
    (fenced : Majority members promised)
    (refuses : ∀ replica ∈ members, promised replica = true → accepts replica = false) :
    ¬ Majority members accepts := by
  intro oldQuorum
  obtain ⟨replica, enrolled, promisedHere, acceptedHere⟩ :=
    majorities_overlap members promised accepts fenced oldQuorum
  exact Bool.false_ne_true ((refuses replica enrolled promisedHere).symm.trans acceptedHere)

def Quorum (committee : List Voter) (holds : Voter → Prop) : Prop :=
  ∃ votes, Majority committee votes ∧ ∀ voter ∈ committee, votes voter → holds voter

theorem quorum_overlap {committee : List Voter} {a b : Voter → Prop}
    (first : Quorum committee a) (second : Quorum committee b) :
    ∃ voter ∈ committee, a voter ∧ b voter := by
  obtain ⟨av, first, ha⟩ := first
  obtain ⟨bv, second, hb⟩ := second
  obtain ⟨voter, member, left, right⟩ := majorities_overlap committee av bv first second
  exact ⟨voter, member, ha voter member left, hb voter member right⟩

theorem Quorum.mono {committee : List Voter} {p q : Voter → Prop}
    (quorum : Quorum committee p) (implies : ∀ voter ∈ committee, p voter → q voter) :
    Quorum committee q := by
  obtain ⟨votes, majority, evidence⟩ := quorum
  exact ⟨votes, majority, fun voter member voted => implies voter member (evidence voter member voted)⟩

theorem any_recovery_quorum_can_read_exact_entry
    {committee : List Voter} {Entry : Type} (entry : Entry)
    (durable : Voter → Option Entry) (reachable : Voter → Prop)
    (covered : Quorum committee (fun voter => durable voter = some entry))
    (recovery : Quorum committee reachable) :
    ∃ voter ∈ committee, reachable voter ∧ durable voter = some entry :=
  quorum_overlap recovery covered

theorem survives_f_or_one_domain {ensemble : Ensemble} {f : Nat} {holds lost : Member × Zone → Bool}
    (size : ensemble.length = 2 * f + 1) (majorityHolds : Majority ensemble holds)
    (domains : DomainOK ensemble f)
    (loss : ensemble.countP lost ≤ f ∨
      ∃ zone, ∀ member ∈ ensemble, lost member → member.2 = zone) :
    ∃ member ∈ ensemble, holds member = true ∧ lost member = false := by
  have lossBound : ensemble.countP lost ≤ f := by
    rcases loss with count | ⟨zone, confined⟩
    · exact count
    · by_cases present : ∃ member ∈ ensemble, lost member = true
      · obtain ⟨member, enrolled, lostHere⟩ := present
        have bounded := List.all_eq_true.mp domains member enrolled
        simp only [decide_eq_true_eq] at bounded
        rw [confined member enrolled lostHere] at bounded
        exact Nat.le_trans (List.countP_mono_left (fun other h hLost => by
          simp [confined other h hLost])) bounded
      · have zero : ensemble.countP lost = 0 := by
          apply List.countP_eq_zero.mpr
          exact fun member h hLost => present ⟨member, h, hLost⟩
        omega
  have available : Majority ensemble (fun member => !lost member) := by
    have counts := List.length_eq_countP_add_countP lost (l := ensemble)
    unfold Majority majority
    simpa [Bool.not_eq_true] using (show ensemble.length <
      2 * ensemble.countP (fun member => ¬lost member) by omega)
  obtain ⟨member, enrolled, held, notLost⟩ :=
    majorities_overlap ensemble holds (fun member => !lost member) majorityHolds available
  exact ⟨member, enrolled, held, by simpa using notLost⟩

end Logkeeper.Kernel
