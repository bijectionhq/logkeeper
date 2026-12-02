import Logkeeper.Kernel.Acceptor
import Logkeeper.Kernel.System

namespace Logkeeper.Kernel

set_option warningAsError true

variable {Payload : Type}

@[simp] theorem records_append (a b : List (Entry Payload)) :
    records (a ++ b) = records a ++ records b :=
  List.filterMap_append

@[simp] theorem links_append (a b : List (Entry Payload)) :
    links (a ++ b) = links a ++ links b :=
  List.filterMap_append

theorem records_prefix {a b : List (Entry Payload)} (history : a <+: b) :
    records a <+: records b := by
  obtain ⟨suffix, rfl⟩ := history
  rw [records_append]
  exact List.prefix_append _ _

theorem links_prefix {a b : List (Entry Payload)} (history : a <+: b) :
    links a <+: links b := by
  obtain ⟨suffix, rfl⟩ := history
  rw [links_append]
  exact List.prefix_append _ _

theorem outgoing_voters (g : Genesis) (history : List (Entry Payload)) (entry : Entry Payload) :
    gov g history history.length ∈ voters g (history ++ [entry]) history.length := by
  have before : gov g (history ++ [entry]) history.length = gov g history history.length := by
    simp [gov, List.take_append_of_le_length (Nat.le_refl history.length)]
  simp only [voters, before, List.getElem?_append_right (Nat.le_refl history.length), Nat.sub_self,
    List.getElem?_cons_zero]
  cases entry with
  | record _ => simp
  | link link => cases link <;> simp

theorem governing_voters (g : Genesis) (history : List (Entry Payload)) (entry : Entry Payload) :
    gov g (history ++ [entry]) (history.length + 1) ∈ voters g (history ++ [entry]) history.length := by
  have before : gov g (history ++ [entry]) history.length = gov g history history.length := by
    simp [gov, List.take_append_of_le_length (Nat.le_refl history.length)]
  simp only [voters, before, List.getElem?_append_right (Nat.le_refl history.length), Nat.sub_self,
    List.getElem?_cons_zero]
  have full : (history ++ [entry]).take (history.length + 1) = history ++ [entry] := by
    exact List.take_of_length_le (by simp)
  cases entry with
  | record payload =>
      simp only [gov, full, List.take_length, links_append,
        show links [Entry.record payload] = [] from rfl, List.append_nil]
      exact List.mem_cons_self
  | link link =>
      simp only [gov, full, List.take_length, links_append,
        show links [Entry.link (Payload := Payload) link] = [link] from rfl, List.foldl_append]
      cases link <;> simp [applyLink]

private theorem fold_mem_changed {a b : List Link} (first : a <+: b) (initial : Ensemble) :
    a.foldl applyLink initial ∈ initial :: changedEnsembles initial b := by
  induction a generalizing b initial with
  | nil => simp
  | cons link tail ih =>
      obtain ⟨suffix, rfl⟩ := first
      have included := ih (List.prefix_append tail suffix) (applyLink initial link)
      cases link with
      | «seal» => simpa [changedEnsembles, applyLink, Link.isReconfigure] using included
      | end_ => simpa [changedEnsembles, applyLink, Link.isReconfigure] using included
      | reconfigure => exact List.mem_cons_of_mem _ included

theorem gov_named {g : Genesis} {known history log : List (Entry Payload)} {replies : List (List Link)}
    (beyond : known <+: history) (inLog : history <+: log)
    (reply : (links log).drop (links known).length ∈ replies) :
    gov g history history.length ∈ namedEnsembles g (links known) replies := by
  obtain ⟨extension, rfl⟩ := beyond
  obtain ⟨suffix, rfl⟩ := inLog
  have localMember :=
    fold_mem_changed (links_prefix (List.prefix_append extension suffix))
      ((links known).foldl applyLink g.members)
  simp only [links_append, List.append_assoc, List.drop_left] at reply
  simp only [links_append] at localMember
  simp only [gov, List.take_length, links_append, List.foldl_append, namedEnsembles]
  rcases List.mem_cons.mp localMember with same | changed
  · exact List.mem_cons.mpr (Or.inl same)
  · exact List.mem_cons.mpr (Or.inr (List.mem_flatMap.mpr ⟨_, reply, changed⟩))

namespace PrefixAgreement

open _root_.Logkeeper.Kernel.System DurableAcceptor

/-- The projections that a real execution supplies: stable acceptor evidence,
a single issued history per ballot, and a selected durable promise round. -/
structure Rules (g : Genesis) (s : System Payload) where
  acceptor : KeeperId → DurableAcceptor.State Payload
  sound : ∀ member, DurableAcceptor.Sound (acceptor member)
  votes : ∀ member vote, s.Votes member vote.ballot vote.log → (acceptor member.keeper).votes vote
  replies : ∀ b delivery state, s.PromisedCopy b delivery state →
    (acceptor delivery.message.context.keeper).replies b
      (state.synced.map fun vote => ⟨vote, state.log⟩)
  issued : ∀ keeper vote, (acceptor keeper).votes vote →
    ∃ seed, s.seed vote.ballot = some seed ∧ seed <+: vote.log ∧ vote.log <+: s.issued vote.ballot
  rounds : ∀ b seed, s.seed b = some seed →
    ∃ round : SealRound g s b, seed = round.history

variable {g : Genesis} {s : System Payload} (rules : Rules g s)

private def prepared (round : SealRound g s b) (ensemble : Ensemble) : Prop :=
  Quorum (members ensemble) (fun member =>
    ∃ d ∈ round.promises, d.message.context.keeper = member.keeper)

private theorem known_prepared {b : Ballot} (round : SealRound g s b) :
    prepared round (gov g round.known round.known.length) := by
  apply round.quorate
  simp [gov, namedEnsembles]

private theorem winner_prepared {b : Ballot} (round : SealRound g s b)
    {state : Sigma Payload} (selected : round.winner = some state) {history : List (Entry Payload)}
    (known : round.known <+: history) (inWinner : history <+: state.log) :
    prepared round (gov g history history.length) := by
  obtain ⟨d, registered, exactState, _⟩ := round.winnerSource state selected
  apply round.quorate
  apply gov_named known inWinner
  apply List.mem_map.mpr
  refine ⟨d, registered, ?_⟩
  simp [replyLinks, snapshot, exactState]

private theorem winner_of_overlap {b earlier : Ballot} (round : SealRound g s b)
    {ensemble : Ensemble} {history : List (Entry Payload)}
    (older : earlier.epoch < b.epoch)
    (held : Quorum (members ensemble) (fun member => s.Holds earlier member history))
    (promised : prepared round ensemble) :
    ∃ state vote, ∃ member : Member, ∃ oldLog,
      round.winner = some state ∧
      state.synced = some vote ∧
      vote.epoch < b.epoch ∧
      (rules.acceptor member.keeper).votes ⟨vote, state.log⟩ ∧
      history <+: oldLog ∧
      oldLog <+: s.issued earlier ∧
      Vote.RankLE (⟨earlier, oldLog⟩ : Vote Payload) ⟨vote, state.log⟩ := by
  obtain ⟨member, _, ⟨oldLog, durable, included⟩, d, marked, exactMember⟩ :=
    quorum_overlap held promised
  obtain ⟨seen, wasPromised⟩ := round.granted d marked
  have observed : (rules.acceptor member.keeper).replies b
      (seen.synced.map fun vote => (⟨vote, seen.log⟩ : Vote Payload)) := by
    rw [← exactMember]
    exact rules.replies b d seen wasPromised
  have oldVote := rules.votes member ⟨earlier, oldLog⟩ durable
  obtain ⟨seenVote, someSeen, covers⟩ :=
    (rules.sound member.keeper).replyCovers b _ ⟨earlier, oldLog⟩ observed oldVote older
  have seenIsSome : seen.synced.isSome := by
    cases selected : seen.synced <;> simp [selected] at someSeen ⊢
  obtain ⟨best, selected, maximum⟩ := round.rankMax d marked seen wasPromised.2.2.1 seenIsSome
  obtain ⟨winner, nominated, exactState, hasVote⟩ := round.winnerSource best selected
  obtain ⟨bestVote, bestSome⟩ := Option.isSome_iff_exists.mp hasVote
  have age := round.olderSnapshots winner nominated best bestVote exactState bestSome
  obtain ⟨saved, promisedWinner⟩ := round.granted winner nominated
  have savedEq : saved = best := Life.live.inj (promisedWinner.2.2.1.symm.trans exactState)
  subst saved
  have winnerReply := rules.replies b winner best promisedWinner
  have winnerVote := ((rules.sound _).replyFaithful b _ ⟨bestVote, best.log⟩ winnerReply
    (by simp [bestSome])).1
  obtain ⟨_, _, _, originalIssue⟩ := rules.issued member.keeper ⟨earlier, oldLog⟩ oldVote
  refine ⟨best, bestVote, winner.message.context.member, oldLog, selected, bestSome, age,
    winnerVote, included, originalIssue, Vote.rank_trans covers ?_⟩
  obtain ⟨firstVote, firstSome⟩ := Option.isSome_iff_exists.mp seenIsSome
  have exactSeen : seenVote = ⟨firstVote, seen.log⟩ := by simpa [firstSome] using someSeen.symm
  subst seenVote
  simp [System.compareSnapshot, rank, firstSome, bestSome, Vote.RankLE] at maximum ⊢
  exact maximum

theorem final_quorum {b : Ballot} {history : List (Entry Payload)}
    (choice : Chosen g s b history) (nonempty : history ≠ []) :
    Quorum (members (gov g history history.length)) (fun member => s.Holds b member history) := by
  cases choice with
  | empty => exact False.elim (nonempty rfl)
  | @extend earlier b history entry prior ordered evidence =>
      have includes := governing_voters g history entry
      simpa only [List.length_append, List.length_singleton] using evidence _ includes

include rules in
private theorem choice_source {b : Ballot} {history : List (Entry Payload)}
    (choice : Chosen g s b history) (nonempty : history ≠ []) :
    ∃ seed log, s.seed b = some seed ∧ seed <+: log ∧
      history <+: log ∧ log <+: s.issued b := by
  have quorum := final_quorum choice nonempty
  obtain ⟨member, _, ⟨log, vote, included⟩, _⟩ := quorum_overlap quorum quorum
  obtain ⟨seed, installed, lower, upper⟩ := rules.issued member.keeper ⟨b, log⟩
    (rules.votes member ⟨b, log⟩ vote)
  exact ⟨seed, log, installed, lower, included, upper⟩

private def CoversAt (g : Genesis) (s : System Payload) (epoch : Nat) : Prop :=
  ∀ b seed, b.epoch = epoch → s.seed b = some seed →
    ∀ q h, q.epoch < epoch → Chosen g s q h → h <+: seed.dropLast

private def UniqueAt (s : System Payload) (epoch : Nat) : Prop :=
  ∀ b b' seed seed', b.epoch = epoch → b'.epoch = epoch →
    s.seed b = some seed → s.seed b' = some seed' → b = b'

include rules in
private theorem agrees_below {limit : Nat}
    (olderCover : ∀ epoch < limit, CoversAt g s epoch)
    (olderUnique : ∀ epoch < limit, UniqueAt s epoch)
    {a b : Ballot} {left right : List (Entry Payload)}
    (aBelow : a.epoch < limit) (bBelow : b.epoch < limit)
    (aChosen : Chosen g s a left) (bChosen : Chosen g s b right) :
    left <+: right ∨ right <+: left := by
  by_cases aEmpty : left = []
  · exact Or.inl (aEmpty ▸ List.nil_prefix)
  by_cases bEmpty : right = []
  · exact Or.inr (bEmpty ▸ List.nil_prefix)
  obtain ⟨aSeed, aLog, aInstalled, aSeedIn, aIn, aIssued⟩ := choice_source rules aChosen aEmpty
  obtain ⟨bSeed, bLog, bInstalled, bSeedIn, bIn, bIssued⟩ := choice_source rules bChosen bEmpty
  rcases Nat.lt_trichotomy a.epoch b.epoch with below | equal | above
  · have covered := olderCover b.epoch bBelow b bSeed rfl bInstalled a left below aChosen
    exact List.prefix_or_prefix_of_prefix (covered.trans ((List.dropLast_prefix _).trans bSeedIn)) bIn
  · have same := olderUnique b.epoch bBelow a b aSeed bSeed equal rfl aInstalled bInstalled
    subst b
    exact List.prefix_or_prefix_of_prefix (aIn.trans aIssued) (bIn.trans bIssued)
  · have covered := olderCover a.epoch aBelow a aSeed rfl aInstalled b right above bChosen
    exact List.prefix_or_prefix_of_prefix aIn (covered.trans ((List.dropLast_prefix _).trans aSeedIn))

include rules in
private theorem recovered_history {b q : Ballot} (round : SealRound g s b)
    (olderCover : ∀ epoch < b.epoch, CoversAt g s epoch)
    (olderUnique : ∀ epoch < b.epoch, UniqueAt s epoch)
    {history : List (Entry Payload)} {ensemble : Ensemble}
    (earlier : q.epoch < b.epoch) (chosen : Chosen g s q history)
    (held : Quorum (members ensemble) (fun member => s.Holds q member history))
    (promised : prepared round ensemble) : history <+: round.adopted := by
  obtain ⟨state, v, member, oldLog, selected, _, vBelow, stored, inOld, oldIssued, ranked⟩ :=
    winner_of_overlap rules round earlier held promised
  have adopted : round.adopted = state.log := by simp [SealRound.adopted, selected]
  rw [adopted]
  obtain ⟨vSeed, vInstalled, vIn, vIssued⟩ := rules.issued member.keeper ⟨v, state.log⟩ stored
  by_cases tie : q.epoch = v.epoch
  · by_cases empty : history = []
    · exact empty ▸ List.nil_prefix
    obtain ⟨qSeed, _, qInstalled, _, _, _⟩ := choice_source rules chosen empty
    have same := olderUnique v.epoch vBelow q v qSeed vSeed tie rfl qInstalled vInstalled
    subst q
    exact inOld.trans (List.prefix_of_prefix_length_le oldIssued vIssued (ranked.2 rfl))
  · have later : q.epoch < v.epoch := Nat.lt_of_le_of_ne ranked.1 tie
    have recovered := olderCover v.epoch vBelow v vSeed rfl vInstalled q history later chosen
    exact recovered.trans ((List.dropLast_prefix _).trans vIn)

include rules in
private theorem known_in_adopted {b : Ballot} (round : SealRound g s b)
    (olderCover : ∀ epoch < b.epoch, CoversAt g s epoch)
    (olderUnique : ∀ epoch < b.epoch, UniqueAt s epoch) :
    round.known <+: round.adopted := by
  by_cases empty : round.known = []
  · exact empty ▸ List.nil_prefix
  obtain ⟨q, older, chosen⟩ := round.knownCommitted.resolve_left empty
  exact recovered_history rules round olderCover olderUnique older chosen (final_quorum chosen empty)
    (known_prepared round)

private theorem round_prepared {b : Ballot} (round : SealRound g s b)
    {history : List (Entry Payload)} (known : round.known <+: history)
    (adopted : history <+: round.adopted) :
    prepared round (gov g history history.length) := by
  cases picked : round.winner with
  | none =>
      have empty := List.eq_nil_of_prefix_nil (by simpa [SealRound.adopted, picked] using adopted)
      have knownEmpty := List.eq_nil_of_prefix_nil (empty ▸ known)
      simpa [empty, knownEmpty] using known_prepared round
  | some winner =>
      apply winner_prepared round picked known
      simpa [SealRound.adopted, picked] using adopted

include rules in
private theorem round_covers {b : Ballot} (round : SealRound g s b)
    (olderCover : ∀ epoch < b.epoch, CoversAt g s epoch)
    (olderUnique : ∀ epoch < b.epoch, UniqueAt s epoch)
    {q : Ballot} {history : List (Entry Payload)}
    (choice : Chosen g s q history) (earlier : q.epoch < b.epoch) :
    history <+: round.adopted := by
  have knownFits := known_in_adopted rules round olderCover olderUnique
  induction choice with
  | empty => exact List.nil_prefix
  | @extend prior current tail entry prefixChoice ordered support ih =>
      have chosen := Chosen.extend prefixChoice ordered support
      have agrees : tail ++ [entry] <+: round.known ∨ round.known <+: tail ++ [entry] := by
        rcases round.knownCommitted with empty | ⟨original, old, selected⟩
        · exact Or.inr (empty ▸ List.nil_prefix)
        · exact agrees_below rules olderCover olderUnique earlier old chosen selected
      by_cases withinKnown : (tail ++ [entry]).length ≤ round.known.length
      · rcases agrees with before | after
        · exact before.trans knownFits
        · rw [after.eq_of_length_le withinKnown] at knownFits
          exact knownFits
      · have tailBefore : round.known.length ≤ tail.length := by
          simp only [List.length_append, List.length_singleton] at withinKnown
          omega
        have knownBefore : round.known <+: tail := by
          have h := List.prefix_append tail [entry]
          rcases agrees with short | long
          · have impossible := short.length_le
            omega
          · exact List.prefix_of_prefix_length_le long h tailBefore
        have adoptedSoFar := ih (Nat.lt_of_le_of_lt ordered earlier)
        have covers := support _ (outgoing_voters g tail entry)
        exact recovered_history rules round olderCover olderUnique earlier chosen covers
          (round_prepared round knownBefore adoptedSoFar)

include rules in
private theorem same_promise_epoch {b c : Ballot} (left : SealRound g s b)
    (right : SealRound g s c) {ensemble : Ensemble} (a : prepared left ensemble)
    (d : prepared right ensemble) (tie : b.epoch = c.epoch) : b = c := by
  obtain ⟨member, _, ⟨l, inL, memberL⟩, r, inR, memberR⟩ := quorum_overlap a d
  obtain ⟨beforeL, promisedL⟩ := left.granted l inL
  obtain ⟨beforeR, promisedR⟩ := right.granted r inR
  have proofL := rules.replies b l beforeL promisedL
  have proofR := rules.replies c r beforeR promisedR
  rw [memberL] at proofL
  rw [memberR] at proofR
  exact (rules.sound member.keeper).repliesAgree b c _ _ proofL proofR tie

include rules in
private theorem rounds_agree {b c : Ballot} (left : SealRound g s b) (right : SealRound g s c)
    (olderCover : ∀ epoch < b.epoch, CoversAt g s epoch)
    (olderUnique : ∀ epoch < b.epoch, UniqueAt s epoch) (tie : b.epoch = c.epoch) :
    b = c := by
  have leftCovers {q h} (choice : Chosen g s q h) (older : q.epoch < b.epoch) :
      h <+: left.adopted :=
    round_covers rules left olderCover olderUnique choice older
  have rightCovers {q h} (choice : Chosen g s q h) (older : q.epoch < c.epoch) :
      h <+: right.adopted :=
    round_covers rules right (tie ▸ olderCover) (tie ▸ olderUnique) choice older
  rcases left.knownCommitted with leftEmpty | ⟨leftPrior, oldLeft, leftKnown⟩
  · rcases right.knownCommitted with rightEmpty | ⟨rightPrior, oldRight, rightKnown⟩
    · have l := known_prepared left
      have r := known_prepared right
      rw [leftEmpty] at l
      rw [rightEmpty] at r
      exact same_promise_epoch rules left right l r tie
    · have earlier : rightPrior.epoch < b.epoch := tie.symm ▸ oldRight
      have cross := leftCovers rightKnown earlier
      exact same_promise_epoch rules left right
        (round_prepared left (leftEmpty ▸ List.nil_prefix) cross) (known_prepared right) tie
  · rcases right.knownCommitted with rightEmpty | ⟨rightPrior, oldRight, rightKnown⟩
    · have earlier : leftPrior.epoch < c.epoch := tie ▸ oldLeft
      have cross := rightCovers leftKnown earlier
      exact same_promise_epoch rules left right (known_prepared left)
        (round_prepared right (rightEmpty ▸ List.nil_prefix) cross) tie
    · rcases agrees_below rules olderCover olderUnique oldLeft (tie.symm ▸ oldRight)
          leftKnown rightKnown with before | after
      · exact same_promise_epoch rules left right
          (round_prepared left before (leftCovers rightKnown (tie.symm ▸ oldRight)))
          (known_prepared right) tie
      · exact same_promise_epoch rules left right (known_prepared left)
          (round_prepared right after (rightCovers leftKnown (tie ▸ oldLeft))) tie

include rules in
private theorem invariants (epoch : Nat) : CoversAt g s epoch ∧ UniqueAt s epoch := by
  induction epoch using Nat.strongRecOn with
  | ind epoch smaller =>
      constructor
      · intro b seed atEpoch installed q history older choice
        obtain ⟨round, seedHistory⟩ := rules.rounds b seed installed
        have oldCover (n) (less : n < b.epoch) : CoversAt g s n :=
          (smaller n (atEpoch ▸ less)).1
        have oldUnique (n) (less : n < b.epoch) : UniqueAt s n :=
          (smaller n (atEpoch ▸ less)).2
        have covered := round_covers rules round oldCover oldUnique choice (atEpoch.symm ▸ older)
        simpa [seedHistory, SealRound.history] using covered
      · intro b c seed seed' atEpoch atEpoch' bInstalled cInstalled
        obtain ⟨left, _⟩ := rules.rounds b seed bInstalled
        obtain ⟨right, _⟩ := rules.rounds c seed' cInstalled
        exact rounds_agree rules left right
          (fun n less => (smaller n (atEpoch ▸ less)).1)
          (fun n less => (smaller n (atEpoch ▸ less)).2) (atEpoch.trans atEpoch'.symm)

include rules

/-- KL5, at the promise-round projection. The elected prefix covers lower
votes even when those votes were published after the promise round. -/
theorem seal_covers {b q : Ballot} {seed history : List (Entry Payload)}
    (installed : s.seed b = some seed) (chosen : Chosen g s q history)
    (below : q.epoch < b.epoch) : history <+: seed.dropLast :=
  (invariants rules b.epoch).1 b seed rfl installed q history below chosen

/-- KL8, at the promise-round projection. Same-epoch grants intersect even
when the two rounds started from different known configurations. -/
theorem one_owner_per_epoch {b c : Ballot} {seed other : List (Entry Payload)}
    (first : s.seed b = some seed) (second : s.seed c = some other)
    (tie : b.epoch = c.epoch) : b = c :=
  (invariants rules c.epoch).2 b c seed other tie rfl first second

/-- KL1, at the promise-round projection. Joint quorums move the induction
into each newly named ensemble without changing the elected prefix. -/
theorem one_history {left right : List (Entry Payload)}
    (aCommitted : Committed g s left) (bCommitted : Committed g s right) :
    left <+: right ∨ right <+: left := by
  obtain ⟨a, aChosen⟩ := aCommitted
  obtain ⟨b, bChosen⟩ := bCommitted
  let limit := max a.epoch b.epoch + 1
  have aOlder : a.epoch < limit := by dsimp [limit]; omega
  have bOlder : b.epoch < limit := by dsimp [limit]; omega
  exact agrees_below rules (fun n _ => (invariants rules n).1) (fun n _ => (invariants rules n).2)
    aOlder bOlder aChosen bChosen

end PrefixAgreement
end Logkeeper.Kernel
