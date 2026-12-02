import Logkeeper.Kernel.Keeper
import Logkeeper.Kernel.Quorum

namespace Logkeeper.Kernel

set_option warningAsError true

structure Message (Payload : Type) where
  request : KRequest Payload
  context : Ctx
  deriving DecidableEq, Repr

structure Delivery (Payload : Type) where
  message : Message Payload
  before : Life Payload
  after : Life Payload
  answer : KReply Payload
  activity : Bool
  deriving DecidableEq, Repr

def Delivery.step {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (message : Message Payload) (before : Life Payload) : Delivery Payload :=
  let (after, answer, activity) := Keeper.step before message.request message.context
  ⟨message, before, after, answer, activity⟩

/-- Single-stream state. The trace of deliveries and elected seeds is ghost
evidence. The request network can drop messages even after durable delivery. -/
structure System (Payload : Type) where
  images : KeeperId → Life Payload
  retired : KeeperId → Prop
  seed : Ballot → Option (List (Entry Payload))
  issued : Ballot → List (Entry Payload)
  net : List (Message Payload)
  delivered : List (Delivery Payload)

namespace System

variable {Payload : Type}

/-- All history keys of a keeper share one durable promise and log. -/
def keepers (s : System Payload) (member : Member) : Life Payload :=
  s.images member.keeper

def initial : System Payload :=
  ⟨fun _ => .absent, fun _ => False, fun _ => none, fun _ => [], [], []⟩

def replace {Key Value : Type} [DecidableEq Key] (table : Key → Value) (key : Key) (value : Value) :
    Key → Value :=
  fun found => if found = key then value else table found

def DeliveryVoteAt (d : Delivery Payload) (keeper : KeeperId) (ballot : Ballot)
    (log : List (Entry Payload)) : Prop :=
  d.message.context.keeper = keeper ∧
  ∃ start entries cut floor len state,
    d.message.request = .accept ballot start entries cut floor ∧
    d.answer = .accepted len ∧ d.after = .live state ∧
    state.synced = some ballot ∧ state.log = log

abbrev DeliveryVote (d : Delivery Payload) (member : Member) (ballot : Ballot)
    (log : List (Entry Payload)) : Prop :=
  DeliveryVoteAt d member.keeper ballot log

def VotesAt (s : System Payload) (keeper : KeeperId) (ballot : Ballot)
    (log : List (Entry Payload)) : Prop :=
  ∃ d ∈ s.delivered, DeliveryVoteAt d keeper ballot log

abbrev Votes (s : System Payload) (member : Member) (ballot : Ballot)
    (log : List (Entry Payload)) : Prop :=
  s.VotesAt member.keeper ballot log

def Holds (s : System Payload) (ballot : Ballot) (member : Member) (history : List (Entry Payload)) :
    Prop :=
  ∃ log, Votes s member ballot log ∧ history <+: log

def LiveHolds (s : System Payload) (member : Member) (history : List (Entry Payload)) : Prop :=
  ∃ state, s.keepers member = .live state ∧ history <+: state.log

/-- A longer chosen history inherits its chosen prefix. The ballot annotates
the vote for the last entry. Each earlier entry can have an older ballot. -/
inductive Chosen (g : Genesis) (s : System Payload) : Ballot → List (Entry Payload) → Prop
  | empty (ballot) : Chosen g s ballot []
  | extend {earlier b history entry}
      (prior : Chosen g s earlier history) (ordered : earlier.epoch ≤ b.epoch)
      (quorate : ∀ ensemble ∈ voters g (history ++ [entry]) history.length,
        Quorum (members ensemble) (fun member => Holds s b member (history ++ [entry]))) :
      Chosen g s b (history ++ [entry])

def Committed (g : Genesis) (s : System Payload) (history : List (Entry Payload)) : Prop :=
  ∃ b, Chosen g s b history

def CommittedBy (g : Genesis) (s : System Payload) (epoch : Nat)
    (history : List (Entry Payload)) : Prop :=
  ∃ b, Chosen g s b history ∧ b.epoch ≤ epoch

/-- An accepted storage acknowledgement for the specified ballot. Catch-up
acknowledgements can precede installation of the ballot's own seal. -/
def DeliveryAcceptanceAt (d : Delivery Payload) (keeper : KeeperId) (ballot : Ballot)
    (history : List (Entry Payload)) : Prop :=
  d.message.context.keeper = keeper ∧
  ∃ start entries cut floor len state,
    d.message.request = .accept ballot start entries cut floor ∧
    d.answer = .accepted len ∧ d.after = .live state ∧ history <+: state.log

def AcceptedAt (s : System Payload) (keeper : KeeperId) (ballot : Ballot)
    (history : List (Entry Payload)) : Prop :=
  ∃ d ∈ s.delivered, DeliveryAcceptanceAt d keeper ballot history

abbrev AcceptedCopy (s : System Payload) (member : Member) (ballot : Ballot)
    (history : List (Entry Payload)) : Prop :=
  s.AcceptedAt member.keeper ballot history

def PromisedCopy (s : System Payload) (ballot : Ballot) (d : Delivery Payload)
    (state : Sigma Payload) : Prop :=
  d ∈ s.delivered ∧ (∃ guard, d.message.request = .promise ballot guard) ∧
    d.before = .live state ∧
    d.answer = .promised state.synced state.log.length state.cut state.floor

def snapshot (delivery : Delivery Payload) : Option (Sigma Payload) :=
  match delivery.before with
  | .live state => some state
  | _ => none

def replyLinks (delivery : Delivery Payload) : List Link :=
  ((snapshot delivery).map fun state => links state.log).getD []

def compareSnapshot (a b : Sigma Payload) : Prop :=
  let ar := rank a.synced a.log.length
  let br := rank b.synced b.log.length
  let ea := ar.1.elim 0 Nat.succ
  let eb := br.1.elim 0 Nat.succ
  ea ≤ eb ∧ (ea = eb → ar.2 ≤ br.2)

/-- The seed is selected from actual promise snapshots. The named-ensemble
loop consumes the accepted links in every snapshot. -/
structure SealRound (g : Genesis) (s : System Payload) (b : Ballot) where
  known : List (Entry Payload)
  promises : List (Delivery Payload)
  winner : Option (Sigma Payload)
  knownCommitted : known = [] ∨ ∃ prior, prior.epoch < b.epoch ∧ Chosen g s prior known
  granted : ∀ d ∈ promises, ∃ state, PromisedCopy s b d state
  olderSnapshots : ∀ d ∈ promises, ∀ state vote, d.before = .live state →
    state.synced = some vote → vote.epoch < b.epoch
  quorate : ∀ ensemble ∈ namedEnsembles g (links known)
      (promises.map fun d => (replyLinks d).drop (links known).length),
    Quorum (members ensemble) (fun member =>
      ∃ d ∈ promises, d.message.context.keeper = member.keeper)
  winnerSource : ∀ state, winner = some state →
    ∃ d ∈ promises, d.before = .live state ∧ state.synced.isSome
  winnerFresh : ∀ state, winner = some state → (links state.log).any (Link.isSeal b) = false
  rankMax : ∀ d ∈ promises, ∀ state, d.before = .live state → state.synced.isSome →
    ∃ best, winner = some best ∧ compareSnapshot state best

def SealRound.adopted {g : Genesis} {s : System Payload} {b : Ballot}
    (round : SealRound g s b) : List (Entry Payload) :=
  (round.winner.map Sigma.log).getD []

def ownSeal (b : Ballot) (adopted : List (Entry Payload)) : Link :=
  .seal b.epoch (records adopted).length b.proposal b.tenure

def SealRound.history {g : Genesis} {s : System Payload} {b : Ballot}
    (round : SealRound g s b) : List (Entry Payload) :=
  round.adopted ++ [.link (ownSeal b round.adopted)]

def CanSend (g : Genesis) (s : System Payload) (message : Message Payload) : Prop :=
  match message.request with
  | .join genesis _ => genesis = g
  | .accept ballot start entries cut floor =>
      (s.seed ballot).isSome ∧
      start ≤ (s.issued ballot).length ∧
      entries <+: (s.issued ballot).drop start ∧
      cut ≤ (s.issued ballot).length ∧ CommittedBy g s ballot.epoch ((s.issued ballot).take cut) ∧
      (start = 0 ∨ AcceptedCopy s message.context.member ballot ((s.issued ballot).take start)) ∧
      0 < floor
  | .discard ballot =>
      (s.seed ballot).isSome ∧
      ∃ h epoch size slot incoming zone rosterAt,
        let following := h ++ [.link (.reconfigure epoch size slot incoming zone rosterAt)]
        Committed g s following ∧
          message.context.keeper ∈ keeperIds (gov g h h.length) ∧
          message.context.keeper ∉ keeperIds (gov g following following.length)
  | _ => True

def CanIssue (g : Genesis) (s : System Payload) (b : Ballot) (entry : Entry Payload) : Prop :=
  let history := s.issued b
  (s.seed b).isSome ∧ validEntry g history entry = true ∧
    Keeper.TenureAdmits b ⟨history, [entry]⟩ ∧
    match entry with
    | .link (.seal ..) => False
    | .link (.reconfigure _ _ _ incoming _ _) => AcceptedCopy s incoming b history
    | _ => True

def send (s : System Payload) (message : Message Payload) : System Payload :=
  {s with net := message :: s.net}

def drop [DecidableEq Payload] (s : System Payload) (message : Message Payload) :
    System Payload :=
  {s with net := s.net.erase message}

def deliver [DecidableEq Payload] [PayloadSize Payload] (s : System Payload)
    (message : Message Payload) : System Payload :=
  let keeper := message.context.keeper
  let d := Delivery.step message (s.images keeper)
  {s.drop message with images := replace s.images keeper d.after, delivered := d :: s.delivered}

def lose (s : System Payload) (member : Member) : System Payload :=
  {s with images := replace s.images member.keeper .gone}

def wipe (s : System Payload) (keeper : KeeperId) : System Payload :=
  {s with
    images := fun found => if found = keeper then .gone else s.images found
    retired := fun id => id = keeper ∨ s.retired id}

def finishSeal (s : System Payload) (b : Ballot) (history : List (Entry Payload)) :
    System Payload :=
  {s with seed := replace s.seed b (some history), issued := replace s.issued b history}

def issue (s : System Payload) (b : Ballot) (entry : Entry Payload) : System Payload :=
  {s with issued := replace s.issued b (s.issued b ++ [entry])}

inductive Next (g : Genesis) [DecidableEq Payload] [PayloadSize Payload] :
    System Payload → System Payload → Prop
  | send {s} (message) (admitted : CanSend g s message) : Next g s (s.send message)
  | deliver {s} (message) (pending : message ∈ s.net) : Next g s (s.deliver message)
  | drop {s} (message) (pending : message ∈ s.net) : Next g s (s.drop message)
  | dup {s} (message) (pending : message ∈ s.net) : Next g s (s.send message)
  | restart (s) : Next g s s
  | lose {s} (member) : Next g s (s.lose member)
  | wipe {s} (keeper) : Next g s (s.wipe keeper)
  | sealDone {s} (b) (round : SealRound g s b) (fresh : s.seed b = none)
      (valid : ValidNext g round.adopted (ownSeal b round.adopted)) :
      Next g s (s.finishSeal b round.history)
  | issue {s} (b) (entry) (admitted : CanIssue g s b entry) : Next g s (s.issue b entry)

inductive Steps (g : Genesis) [DecidableEq Payload] [PayloadSize Payload] :
    System Payload → System Payload → Prop
  | refl (s) : Steps g s s
  | next {s t u} : Steps g s t → Next g t u → Steps g s u

def Reachable (g : Genesis) [DecidableEq Payload] [PayloadSize Payload] (s : System Payload) :
    Prop :=
  g.WellFormed ∧ Steps g initial s

theorem chosen_of_deliveries {g : Genesis} {s t : System Payload}
    (retained : s.delivered ⊆ t.delivered) {b : Ballot} {history : List (Entry Payload)}
    (chosen : Chosen g s b history) : Chosen g t b history := by
  induction chosen with
  | empty b => exact .empty b
  | extend _ ordered quorate prior =>
      refine .extend prior ordered (fun ensemble member => ?_)
      exact (quorate ensemble member).mono fun _ _ ⟨log, ⟨d, recorded, vote⟩, holds⟩ =>
        ⟨log, ⟨d, retained recorded, vote⟩, holds⟩

theorem Next.deliveries_mono [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} (next : Next g s t) : s.delivered ⊆ t.delivered := by
  cases next <;> try exact List.Subset.refl _
  exact List.subset_cons_self _ _

/-- KL2. A published vote remains evidence even when its keeper loses the stream. -/
theorem committed_stable [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} {history : List (Entry Payload)}
    (committed : Committed g s history) (steps : Steps g s t) : Committed g t history := by
  induction steps with
  | refl => exact committed
  | next _ next prior =>
      obtain ⟨b, chosen⟩ := prior
      exact ⟨b, chosen_of_deliveries next.deliveries_mono chosen⟩

theorem Chosen.prefix {g : Genesis} {s : System Payload} {b : Ballot}
    {history smaller : List (Entry Payload)} (chosen : Chosen g s b history)
    (contained : smaller <+: history) : ∃ a, Chosen g s a smaller ∧ a.epoch ≤ b.epoch := by
  induction chosen with
  | empty b =>
      have equal := List.eq_nil_of_prefix_nil contained
      subst smaller
      exact ⟨b, .empty b, Nat.le_refl _⟩
  | @extend previous current history entry prior ordered evidence ih =>
      by_cases endOfVote : smaller = history ++ [entry]
      · subst smaller
        exact ⟨current, .extend prior ordered evidence, Nat.le_refl _⟩
      · have maxLen := contained.length_le
        have differentLen : smaller.length ≠ (history ++ [entry]).length :=
          fun equal => endOfVote (contained.eq_of_length equal)
        have smallerPrefix : smaller <+: history := by
          apply List.prefix_of_prefix_length_le contained (List.prefix_append _ _)
          simp at maxLen differentLen
          omega
        obtain ⟨a, holds, within⟩ := ih smallerPrefix
        exact ⟨a, holds, Nat.le_trans within ordered⟩

theorem CommittedBy.prefix {g : Genesis} {s : System Payload} {epoch : Nat}
    {history smaller : List (Entry Payload)} (committed : CommittedBy g s epoch history)
    (contained : smaller <+: history) : CommittedBy g s epoch smaller := by
  obtain ⟨_, chosen, atMost⟩ := committed
  obtain ⟨earlier, choice, bound⟩ := chosen.prefix contained
  exact ⟨earlier, choice, Nat.le_trans bound atMost⟩

theorem CommittedBy.carry {g : Genesis} {s t : System Payload} {before after : Nat}
    {history : List (Entry Payload)} (committed : CommittedBy g s before history)
    (retained : s.delivered ⊆ t.delivered) (ordered : before ≤ after) :
    CommittedBy g t after history := by
  obtain ⟨_, chosen, atMost⟩ := committed
  exact ⟨_, chosen_of_deliveries retained chosen, Nat.le_trans atMost ordered⟩

theorem Committed.prefix {g : Genesis} {s : System Payload} {history smaller : List (Entry Payload)}
    (committed : Committed g s history) (contained : smaller <+: history) :
    Committed g s smaller := by
  obtain ⟨_, chosen⟩ := committed
  obtain ⟨a, holds, _⟩ := chosen.prefix contained
  exact ⟨a, holds⟩

theorem Steps.deliveries_mono [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} (steps : Steps g s t) : s.delivered ⊆ t.delivered := by
  induction steps with
  | refl => exact List.Subset.refl _
  | next _ step prior => exact prior.trans step.deliveries_mono

def SealRound.lift {g : Genesis} {s t : System Payload} {b : Ballot}
    (round : SealRound g s b) (retained : s.delivered ⊆ t.delivered) : SealRound g t b where
  known := round.known
  promises := round.promises
  winner := round.winner
  knownCommitted := round.knownCommitted.imp id fun ⟨prior, earlier, chosen⟩ =>
    ⟨prior, earlier, chosen_of_deliveries retained chosen⟩
  granted := by
    intro delivery inRound
    obtain ⟨state, stored, request, before, answer⟩ := round.granted delivery inRound
    exact ⟨state, retained stored, request, before, answer⟩
  olderSnapshots := round.olderSnapshots
  quorate := round.quorate
  winnerSource := round.winnerSource
  winnerFresh := round.winnerFresh
  rankMax := round.rankMax

theorem Next.seed_stable [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} (next : Next g s t) {b : Ballot} {history : List (Entry Payload)}
    (present : s.seed b = some history) : t.seed b = some history := by
  cases next with
  | sealDone ballot round fresh valid =>
      by_cases same : b = ballot
      · subst ballot
        rw [fresh] at present
        contradiction
      · simpa [finishSeal, replace, same] using present
  | _ => exact present

theorem seed_has_round [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s : System Payload} (reachable : Reachable g s) (b : Ballot) (history : List (Entry Payload))
    (present : s.seed b = some history) :
    ∃ round : SealRound g s b, history = round.history := by
  have trail := reachable.2
  clear reachable
  induction trail generalizing b history with
  | refl => contradiction
  | next _ step prior =>
      have retained := step.deliveries_mono
      cases step with
      | sealDone ballot round fresh valid =>
          by_cases same : b = ballot
          · subst ballot
            refine ⟨round.lift retained, ?_⟩
            change history = round.history
            simpa [finishSeal, replace] using present.symm
          · obtain ⟨proof, equality⟩ := prior b history (by
              simpa [finishSeal, replace, same] using present)
            exact ⟨proof.lift retained, equality⟩
      | _ =>
          obtain ⟨proof, equality⟩ := prior b history present
          exact ⟨proof.lift retained, equality⟩

theorem accepted_copy_preserved {s t : System Payload} {b : Ballot} {incoming : Member}
    {history : List (Entry Payload)} (held : AcceptedCopy s incoming b history)
    (retained : s.delivered ⊆ t.delivered) : AcceptedCopy t incoming b history := by
  obtain ⟨delivery, stored, proof⟩ := held
  exact ⟨delivery, retained stored, proof⟩

/-- KL15b. The barrier witnesses a durable copy through the prior prefix
before the holder issues a reconfiguration. A later loss may erase the copy. -/
theorem admission_full_prefix {g : Genesis} {s : System Payload} {b : Ballot}
    {epoch pos slot : Nat} {incoming : Member} {zone : Zone} {rosterAt : Nat}
    (allowed : CanIssue g s b (.link (.reconfigure epoch pos slot incoming zone rosterAt))) :
    AcceptedCopy s incoming b (s.issued b) :=
  allowed.2.2.2

/-- A ballot's issue queue exists only after its seed is installed. -/
def IssuedOnlyAfterSeal (s : System Payload) : Prop :=
  ∀ b, s.seed b = none → s.issued b = []

theorem Next.issued_only_after_seal [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} (next : Next g s t) (prior : IssuedOnlyAfterSeal s) :
    IssuedOnlyAfterSeal t := by
  intro b missing
  cases next with
  | sealDone ballot round fresh valid =>
      by_cases same : b = ballot
      · simp [finishSeal, replace, same] at missing
      · simpa [finishSeal, replace, same] using prior b (by simpa [finishSeal, replace, same] using missing)
  | issue ballot entry admitted =>
      by_cases same : b = ballot
      · subst ballot
        have installed := admitted.1
        change s.seed b = none at missing
        simp [missing] at installed
      · simpa [System.issue, replace, same] using prior b missing
  | _ => exact prior b missing

theorem Next.issued_extends [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} (next : Next g s t) (prior : IssuedOnlyAfterSeal s) (b : Ballot) :
    s.issued b <+: t.issued b := by
  cases next with
  | sealDone ballot round fresh valid =>
      by_cases same : b = ballot
      · subst ballot
        rw [prior b fresh]
        exact List.nil_prefix
      · simp [finishSeal, replace, same]
  | issue ballot entry admitted =>
      by_cases same : b = ballot
      · subst ballot
        simp [System.issue, replace]
      · simp [System.issue, replace, same]
  | _ => exact List.prefix_rfl

theorem issued_only_after_seal [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s : System Payload} (reached : Reachable g s) : IssuedOnlyAfterSeal s := by
  have trail := reached.2
  clear reached
  induction trail with
  | refl => exact fun _ _ => rfl
  | next _ step ih => exact step.issued_only_after_seal ih

theorem take_of_prefix {α : Type} {earlier later : List α} {i : Nat}
    (growth : earlier <+: later) (within : i ≤ earlier.length) :
    earlier.take i = later.take i := by
  obtain ⟨suffix, rfl⟩ := growth
  exact (List.take_append_of_le_length within).symm

theorem drop_of_prefix {α : Type} {earlier later : List α} {i : Nat}
    (growth : earlier <+: later) (within : i ≤ earlier.length) :
    earlier.drop i <+: later.drop i := by
  obtain ⟨suffix, rfl⟩ := growth
  rw [List.drop_append_of_le_length within]
  exact List.prefix_append _ _

theorem CanSend.preserve [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s t : System Payload} {request : Message Payload} (available : CanSend g s request)
    (next : Next g s t) (ready : IssuedOnlyAfterSeal s) : CanSend g t request := by
  obtain ⟨request, ctx⟩ := request
  unfold CanSend at available ⊢
  cases request with
  | accept b start entries cut floor =>
      obtain ⟨seed, within, range, cutWithin, chosen, anchor, positive⟩ := available
      obtain ⟨history, historyAt⟩ := Option.isSome_iff_exists.mp seed
      have growth := next.issued_extends ready b
      have previousCut := take_of_prefix growth cutWithin
      have previousStart := take_of_prefix growth within
      refine ⟨Option.isSome_iff_exists.mpr ⟨history, next.seed_stable historyAt⟩,
        Nat.le_trans within growth.length_le, range.trans (drop_of_prefix growth within),
        Nat.le_trans cutWithin growth.length_le, ?_, ?_, positive⟩
      · rw [← previousCut]
        exact chosen.carry next.deliveries_mono (Nat.le_refl _)
      · rw [← previousStart]
        exact anchor.imp id (fun copy => accepted_copy_preserved copy next.deliveries_mono)
  | discard b =>
      obtain ⟨seed, history, epoch, size, slot, incoming, zone, rosterAt, chosen, before, after⟩ := available
      obtain ⟨issuance, selected⟩ := Option.isSome_iff_exists.mp seed
      obtain ⟨voter, held⟩ := chosen
      exact ⟨Option.isSome_iff_exists.mpr ⟨issuance, next.seed_stable selected⟩,
        history, epoch, size, slot, incoming, zone, rosterAt,
        ⟨voter, chosen_of_deliveries next.deliveries_mono held⟩, before, after⟩
  | _ => exact available

theorem pending_admitted [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s : System Payload} (reached : Reachable g s) :
    ∀ message ∈ s.net, CanSend g s message := by
  obtain ⟨formed, trail⟩ := reached
  induction trail with
  | refl => simp [initial]
  | next previous edge inductionHypothesis =>
      have stable := issued_only_after_seal (And.intro formed previous)
      have older : ∀ message ∈ _, CanSend g _ message :=
        fun message pending => (inductionHypothesis message pending).preserve edge stable
      cases edge with
      | send message admitted =>
          intro candidate pending
          rcases List.mem_cons.mp pending with rfl | earlier
          · exact admitted.preserve (.send _ admitted) stable
          · exact older candidate earlier
      | dup message previous =>
          intro candidate pending
          rcases List.mem_cons.mp pending with rfl | earlier
          · exact older _ previous
          · exact older candidate earlier
      | drop message previous | deliver message previous =>
          exact fun candidate pending => older candidate (List.mem_of_mem_erase pending)
      | _ => exact older


theorem SealRound.adopted_has_no_own_seal {g : Genesis} {s : System Payload}
    {b : Ballot} (round : SealRound g s b) :
    (links round.adopted).any (Link.isSeal b) = false := by
  cases selected : round.winner with
  | none => simp [SealRound.adopted, selected, links]
  | some winner => simpa [SealRound.adopted, selected] using round.winnerFresh winner selected

/-- After the initial seal, a holder can extend its issue queue with records,
End and reconfigurations. A new Seal always creates a new issue queue. -/
def SeedShape (s : System Payload) : Prop :=
  ∀ b seed, s.seed b = some seed →
    ∃ adopted tail,
      seed = adopted ++ [.link (ownSeal b adopted)] ∧
      (links adopted).any (Link.isSeal b) = false ∧
      s.issued b = seed ++ tail

theorem seed_shape [DecidableEq Payload] [PayloadSize Payload] {g : Genesis}
    {s : System Payload} (reached : Reachable g s) : SeedShape s := by
  have trail := reached.2
  clear reached
  induction trail with
  | refl => intro b seed selected; contradiction
  | next _ edge prior =>
      intro b seed selected
      cases edge with
      | sealDone ballot round fresh valid =>
          by_cases same : b = ballot
          · subst ballot
            have exactSeed : round.history = seed := by
              simpa [finishSeal, replace] using selected
            subst seed
            refine ⟨round.adopted, [], rfl, round.adopted_has_no_own_seal, ?_⟩
            simp [finishSeal, replace]
          · obtain ⟨adopted, tail, seedEq, clean, issueEq⟩ := prior b seed
              (by simpa [finishSeal, replace, same] using selected)
            exact ⟨adopted, tail, seedEq, clean, by simpa [finishSeal, replace, same] using issueEq⟩
      | issue ballot entry admitted =>
          obtain ⟨adopted, tail, seedEq, clean, issueEq⟩ := prior b seed selected
          by_cases same : b = ballot
          · subst ballot
            refine ⟨adopted, tail ++ [entry], seedEq, clean, ?_⟩
            simp [System.issue, replace, issueEq, List.append_assoc]
          · exact ⟨adopted, tail, seedEq, clean, by simpa [System.issue, replace, same] using issueEq⟩
      | _ => exact prior b seed selected

end System
end Logkeeper.Kernel

namespace Logkeeper.Kernel

/-- Stable identities of the writer session and holder instance that emitted
an authority event. A restart can create a new instance. -/
inductive WriterEvent (Session HolderInstance : Type) where
  | open (session : Session) (ballot : Ballot)
  | issue (session : Session) (holder : HolderInstance) (ballot : Ballot)

namespace WriterEvent

def sessionBallot {Session HolderInstance : Type} :
    WriterEvent Session HolderInstance → Session × Ballot
  | .open session ballot | .issue session _ ballot => (session, ballot)

end WriterEvent

/-- The protocol-following part of A-writers, over events attributed by the
caller. The transport's role and identity checks still happen at the keeper. -/
structure WriterDiscipline {Session HolderInstance : Type}
    (events : List (WriterEvent Session HolderInstance)) : Prop where
  fresh : ∀ a ∈ events, ∀ b ∈ events,
    a.sessionBallot.2.identity = b.sessionBallot.2.identity →
    a.sessionBallot.2.proposal = b.sessionBallot.2.proposal →
    a.sessionBallot.1 = b.sessionBallot.1
  oneIssuer : ∀ {a b : Session} {ha hb : HolderInstance} {ballot : Ballot},
    .issue a ha ballot ∈ events → .issue b hb ballot ∈ events → a = b ∧ ha = hb

theorem WriterDiscipline.of_subtrace {Session HolderInstance : Type}
    {events subtrace : List (WriterEvent Session HolderInstance)}
    (discipline : WriterDiscipline events) (included : subtrace ⊆ events) :
    WriterDiscipline subtrace :=
  ⟨fun a before b after identity proposal =>
    discipline.fresh a (included before) b (included after) identity proposal,
    fun before after => discipline.oneIssuer (included before) (included after)⟩

end Logkeeper.Kernel
