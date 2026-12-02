import Logkeeper.Kernel.Keeper

namespace Logkeeper.Kernel

set_option warningAsError true

structure Vote (Payload : Type) where
  ballot : Ballot
  log : List (Entry Payload)

namespace Vote

variable {Payload : Type}

def RankLE (a b : Vote Payload) : Prop :=
  a.ballot.epoch ≤ b.ballot.epoch ∧ (a.ballot.epoch = b.ballot.epoch → a.log.length ≤ b.log.length)

theorem rank_refl (a : Vote Payload) : RankLE a a :=
  ⟨Nat.le_refl _, fun _ => Nat.le_refl _⟩

theorem rank_trans {a b c : Vote Payload} (ab : RankLE a b) (bc : RankLE b c) :
    RankLE a c := by
  refine ⟨Nat.le_trans ab.1 bc.1, fun eq => ?_⟩
  have abEpoch := ab.1
  have bcEpoch := bc.1
  exact Nat.le_trans (ab.2 (by omega)) (bc.2 (by omega))

end Vote

namespace DurableAcceptor

variable {Payload : Type}

def BallotLE (a b : Ballot) : Prop :=
  a.epoch ≤ b.epoch ∧ (a.epoch = b.epoch → a = b)

theorem ballot_refl (a : Ballot) : BallotLE a a :=
  ⟨Nat.le_refl _, fun _ => rfl⟩

theorem ballot_trans {a b c : Ballot} (ab : BallotLE a b) (bc : BallotLE b c) :
    BallotLE a c := by
  refine ⟨Nat.le_trans ab.1 bc.1, fun equal => ?_⟩
  have h₁ := ab.1
  have h₂ := bc.1
  exact (ab.2 (by omega)).trans (bc.2 (by omega))

theorem ballot_le_of_fence {a b : Ballot} (allowed : FenceAdmits (some a) b) :
    BallotLE a b := by
  simp [FenceAdmits] at allowed
  rcases allowed with higher | rfl
  · exact ⟨Nat.le_of_lt higher, fun equal => (Nat.ne_of_lt higher equal).elim⟩
  · exact ballot_refl _

/-- Only the promise and latest vote are protocol fields. The predicates are
histories for proof and are retained across loss and departure. -/
structure State (Payload : Type) where
  live : Bool
  promised : Option Ballot
  latest : Option (Vote Payload)
  votes : Vote Payload → Prop
  replies : Ballot → Option (Vote Payload) → Prop

def initial : State Payload :=
  ⟨true, none, none, fun _ => False, fun _ _ => False⟩

def prepare (s : State Payload) (b : Ballot) : State Payload :=
  {s with
    promised := some b
    replies := fun q snapshot => s.replies q snapshot ∨ (q = b ∧ snapshot = s.latest)}

def writeVote (s : State Payload) (v : Vote Payload) : State Payload :=
  {s with latest := some v, votes := fun vote => s.votes vote ∨ vote = v}

def vanish (s : State Payload) : State Payload := {s with live := false}

inductive Step : State Payload → State Payload → Prop
  | prepare {s} (b : Ballot) (live : s.live) (allowed : FenceAdmits s.promised b) :
      Step s (prepare s b)
  | vote {s} (v : Vote Payload) (live : s.live) (promise : s.promised = some v.ballot)
      (rank : ∀ latest, s.latest = some latest → Vote.RankLE latest v) :
      Step s (writeVote s v)
  | vanish (s) : Step s (vanish s)
  | restart (s) : Step s s

inductive Reachable : State Payload → Prop
  | initial : Reachable initial
  | next {s t} : Reachable s → Step s t → Reachable t

def Covers (snapshot : Option (Vote Payload)) (v : Vote Payload) : Prop :=
  ∃ latest, snapshot = some latest ∧ Vote.RankLE v latest

structure Sound (s : State Payload) : Prop where
  latestRecorded : ∀ latest, s.latest = some latest →
    s.votes latest ∧ ∃ promise, s.promised = some promise ∧ BallotLE latest.ballot promise
  dominates : ∀ v, s.votes v → Covers s.latest v
  replyPromise : ∀ b snapshot, s.replies b snapshot →
    ∃ promise, s.promised = some promise ∧ BallotLE b promise
  replyFaithful : ∀ b snapshot v, s.replies b snapshot → snapshot = some v →
    s.votes v ∧ BallotLE v.ballot b
  replyCovers : ∀ b snapshot v, s.replies b snapshot → s.votes v → v.ballot.epoch < b.epoch →
    Covers snapshot v
  repliesAgree : ∀ a b snapshotA snapshotB, s.replies a snapshotA → s.replies b snapshotB →
    a.epoch = b.epoch → a = b
  votePromised : ∀ v, s.votes v → ∃ snapshot, s.replies v.ballot snapshot
  latestPromise : ∀ b, s.promised = some b → ∃ snapshot, s.replies b snapshot

theorem initial_sound : Sound (initial : State Payload) := by
  constructor <;> simp [initial]

private theorem prepare_sound {s : State Payload} (sound : Sound s) (b : Ballot)
    (allowed : FenceAdmits s.promised b) : Sound (prepare s b) := by
  have advances {q : Ballot} (prior : s.promised = some q) : BallotLE q b :=
    ballot_le_of_fence (prior ▸ allowed)
  constructor
  · intro latest isLatest
    obtain ⟨wasVoted, q, earlier, bounded⟩ := sound.latestRecorded latest isLatest
    exact ⟨wasVoted, b, rfl, ballot_trans bounded (advances earlier)⟩
  · exact sound.dominates
  · intro req snapshot record
    rcases record with recorded | ⟨rfl, _⟩
    · obtain ⟨q, earlier, bounded⟩ := sound.replyPromise req snapshot recorded
      exact ⟨b, rfl, ballot_trans bounded (advances earlier)⟩
    · exact ⟨_, rfl, ballot_refl _⟩
  · intro req snapshot v record isVote
    rcases record with recorded | ⟨rfl, rfl⟩
    · exact sound.replyFaithful req snapshot v recorded isVote
    · obtain ⟨wasVoted, q, earlier, bounded⟩ := sound.latestRecorded v isVote
      exact ⟨wasVoted, ballot_trans bounded (advances earlier)⟩
  · intro req snapshot v record vote below
    rcases record with recorded | ⟨rfl, rfl⟩
    · exact sound.replyCovers req snapshot v recorded vote below
    · exact sound.dominates v vote
  · intro a c sa sc ha hc tie
    have agreed {q snap} (recorded : s.replies q snap) (equal : q.epoch = b.epoch) : q = b := by
      obtain ⟨p, earlier, bounded⟩ := sound.replyPromise q snap recorded
      exact (ballot_trans bounded (advances earlier)).2 equal
    rcases ha with ha | ⟨rfl, _⟩ <;> rcases hc with hc | ⟨rfl, _⟩
    · exact sound.repliesAgree a c sa sc ha hc tie
    · exact agreed ha tie
    · exact (agreed hc tie.symm).symm
    · rfl
  · intro v recorded
    obtain ⟨snapshot, reply⟩ := sound.votePromised v recorded
    exact ⟨snapshot, Or.inl reply⟩
  · intro q equal
    change some b = some q at equal
    cases Option.some.inj equal
    exact ⟨s.latest, Or.inr ⟨rfl, rfl⟩⟩

private theorem vote_sound {s : State Payload} (sound : Sound s) (v : Vote Payload)
    (promise : s.promised = some v.ballot)
    (rank : ∀ latest, s.latest = some latest → Vote.RankLE latest v) :
    Sound (writeVote s v) := by
  constructor
  · intro latest stored
    change some v = some latest at stored
    cases Option.some.inj stored
    exact ⟨Or.inr rfl, v.ballot, promise, ballot_refl _⟩
  · intro q vote
    rcases vote with old | rfl
    · obtain ⟨seen, atSeen, covers⟩ := sound.dominates q old
      exact ⟨v, rfl, Vote.rank_trans covers (rank seen atSeen)⟩
    · exact ⟨q, rfl, Vote.rank_refl q⟩
  · exact sound.replyPromise
  · intro b snapshot q earlier stored
    obtain ⟨vote, within⟩ := sound.replyFaithful b snapshot q earlier stored
    exact ⟨Or.inl vote, within⟩
  · intro b snapshot q earlier vote below
    rcases vote with old | rfl
    · exact sound.replyCovers b snapshot q earlier old below
    · obtain ⟨p, prior, within⟩ := sound.replyPromise b snapshot earlier
      have same := Option.some.inj (prior.symm.trans promise)
      exact (Nat.not_lt_of_ge (same ▸ within.1) below).elim
  · exact sound.repliesAgree
  · intro q vote
    rcases vote with old | rfl
    · exact sound.votePromised q old
    · exact sound.latestPromise q.ballot promise
  · exact sound.latestPromise

theorem step_sound {s t : State Payload} (sound : Sound s) (next : Step s t) : Sound t := by
  cases next with
  | prepare b live allowed => exact prepare_sound sound b allowed
  | vote v live promise rank => exact vote_sound sound v promise rank
  | vanish => exact ⟨sound.latestRecorded, sound.dominates, sound.replyPromise, sound.replyFaithful,
      sound.replyCovers, sound.repliesAgree, sound.votePromised, sound.latestPromise⟩
  | restart => exact sound

theorem reachable_sound {s : State Payload} (reach : Reachable s) : Sound s := by
  induction reach with
  | initial => exact initial_sound
  | next _ next prior => exact step_sound prior next

theorem vanish_ends_service {s t : State Payload} (dead : s.live = false) (next : Step s t) :
    t.live = false := by
  cases next with
  | prepare _ grant _ | vote _ grant _ _ => simp [dead] at grant
  | vanish => rfl
  | restart => exact dead

end DurableAcceptor
end Logkeeper.Kernel
