import Logkeeper.Liveness.Progress
import Logkeeper.Takeover.Clock

namespace Logkeeper.Liveness

open Kernel Takeover

/-- LC1. A consumer tuning its renewal interval and round-trip budget against
the quiet margin cannot be fenced by a custody quorum while renewals arrive. -/
theorem leaseholder_never_fenced_by_logkeeper {quiet : Nat} {runs : KeeperId → LocalRun quiet}
    {sync old newer lease renewal ensemble responsive} (timed : Synchronized sync runs)
    (live : Majority ensemble responsive)
    (margin : (lease / 2 + renewal + sync.delay) * (ppm + sync.drift) + (ppm - 1) < quiet * ppm)
    (rises : old.epoch < newer.epoch) (custody : newer.tenure = .custody)
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (recent : RecentOn timed old (lease / 2 + renewal) responsive ensemble grant.atIndex) : False :=
  logkeeper_never_obstructs timed live margin rises custody grant recent

private theorem custody_suffix_records {Payload : Type} (b : Ballot) (suffix : List (Entry Payload))
    (confined : Keeper.custodySuffix b true suffix = true) : records suffix = [] := by
  induction suffix with
  | nil => rfl
  | cons entry rest ih =>
    cases entry with
    | record _ => simp [Keeper.custodySuffix] at confined
    | link item =>
      simp [Keeper.custodySuffix] at confined
      exact ih confined.2

private theorem custody_suffix_links {Payload : Type} (b : Ballot) (suffix : List (Entry Payload))
    (confined : Keeper.custodySuffix b true suffix = true) :
    ∀ entry ∈ suffix, ∃ link : Link, entry = .link link ∧ link.isReconfigure = true := by
  induction suffix with
  | nil => simp
  | cons entry rest ih =>
    cases entry with
    | record _ => simp [Keeper.custodySuffix] at confined
    | link item =>
      simp [Keeper.custodySuffix] at confined
      intro entry present
      rcases List.mem_cons.mp present with rfl | inRest
      · exact ⟨item, rfl, confined.1⟩
      · exact ih confined.2 entry inRest

/-- LC2. Once a Custody seal is in the kept prefix, any added suffix
leaves the consumer's record history unchanged and consists of moves. -/
theorem custody_epoch_holds_no_rtdb_state {Payload : Type} {b : Ballot}
    {plan : Keeper.AcceptPlan Payload} (custody : b.tenure = .custody)
    (sealed : (links plan.kept).any (Link.isSeal b) = true)
    (admitted : Keeper.TenureAdmits b plan) :
    records plan.log = records plan.kept ∧
      ∀ entry ∈ plan.added, ∃ link : Link, entry = .link link ∧ link.isReconfigure = true := by
  have confined : Keeper.custodySuffix b true plan.added = true := by
    simpa [Keeper.TenureAdmits, custody, sealed] using admitted
  exact ⟨by
      change records (plan.kept ++ plan.added) = records plan.kept
      rw [records, List.filterMap_append]
      have empty := custody_suffix_records b _ confined
      change plan.added.filterMap Entry.record? = [] at empty
      rw [empty, List.append_nil]
      rfl,
    custody_suffix_links b _ confined⟩

/-- LC3. A Writer seal pushes the next Custody quorum out of the handoff
window, including when that Writer does not append or confirm afterwards. -/
theorem handoff_window {quiet : Nat} {runs : KeeperId → LocalRun quiet}
    {ensemble : List KeeperId} {writer newer : Ballot}
    (sealed : QuorumEvents runs ensemble (fun run index => Granted run index writer))
    (grant : QuorumEvents runs ensemble (fun run index => FreshGrant run index newer))
    (rises : writer.epoch < newer.epoch) (custody : newer.tenure = .custody)
    (within : ∀ k ∈ ensemble, sealed.votes k = true → grant.votes k = true →
      ((runs k).frame (grant.atIndex k + 1)).now -
        ((runs k).frame (sealed.atIndex k + 1)).now < quiet) : False := by
  obtain ⟨k, member, writerVote, newVote, _, gap⟩ :=
    custody_grants_separated sealed grant rises custody
  exact Nat.not_lt_of_ge gap (within k member writerVote newVote)

end Logkeeper.Liveness
