import Logkeeper.Kernel.Quorum

namespace Logkeeper.Time

open Kernel

abbrev Challenge := Fin (2 ^ 256)

structure Stamp where
  keeper : KeeperId
  challenge : Challenge
  lower : Nat
  upper : Nat
  signature : ByteArray

structure Bounds where
  lower : Nat
  upper : Nat

structure VerifiedStamps where
  members : List (KeeperId × Bounds)
  bound : Bounds

def Stamp.memberBound (stamp : Stamp) : KeeperId × Bounds :=
  (stamp.keeper, ⟨stamp.lower, stamp.upper⟩)

/-- The bounds kernel receives authenticated replies from a verified ensemble.
It rejects duplicate keepers, insufficient votes and malformed intervals. -/
def acceptBound (roster : List KeeperId) (f : Nat) (members : List (KeeperId × Bounds)) :
    Option VerifiedStamps := do
  if (members.map Prod.fst).Nodup ∧ f + 1 ≤ members.length ∧
      members.all (fun (k, b) => roster.contains k && 0 < b.lower && b.lower ≤ b.upper) = true then
    let lower ← (members.map fun (_, b) => b.lower).min?
    let upper ← (members.map fun (_, b) => b.upper).max?
    return ⟨members, ⟨lower, upper⟩⟩
  else
    none

namespace Stamp

abbrev acceptBound := Time.acceptBound

end Stamp

/-- Bind every reply to the requested challenge and verify its signature
under that reply's attestation key before accepting bounds. -/
def verifyStamps (roster : List KeeperId) (f : Nat) (signatureValid : Stamp → Bool)
    (challenge : Challenge) (stamps : List Stamp) : Option VerifiedStamps :=
  if stamps.all (fun stamp => stamp.challenge == challenge && signatureValid stamp) then
    acceptBound roster f (stamps.map Stamp.memberBound)
  else
    none

/-- Signature authenticity and clock accuracy are separate premises.
Each honest signature binds the challenge to a stamp actually issued after
receipt of that challenge. -/
structure StampHistory (signatureValid : Stamp → Bool) (stolen : KeeperId → Bool) where
  issued : Stamp → Nat → Prop
  received : Challenge → Nat → Prop
  authentic : ∀ s, signatureValid s = true → stolen s.keeper = false → ∃ t, issued s t
  clockBounds : ∀ s t, issued s t → stolen s.keeper = false → s.lower ≤ t ∧ t ≤ s.upper
  requestFirst : ∀ s t, issued s t → ∃ origin ≤ t, received s.challenge origin

private theorem complementary_count (roster : List KeeperId) (stolen : KeeperId → Bool) :
    roster.countP stolen + roster.countP (fun k => !stolen k) = roster.length := by
  induction roster with
  | nil => rfl
  | cons keeper rest ih =>
    cases h : stolen keeper <;> simp [h] at * <;> omega

/-- TM1. Quorum intersection with the honest members picks a genuine signed
interval. The advertised envelope contains that interval and hence the instant. -/
theorem stamp_bound_sound {roster f signatureValid challenge stamps verified stolen}
    (distinct : (roster : List KeeperId).Nodup) (odd : roster.length = 2 * f + 1)
    (keyBound : roster.countP stolen ≤ f) (history : StampHistory signatureValid stolen)
    (valid : verifyStamps roster f signatureValid challenge stamps = some verified) :
    ∃ stamp ∈ stamps, ∃ t origin, stolen stamp.keeper = false ∧ history.issued stamp t ∧
      history.received challenge origin ∧ origin ≤ t ∧
      verified.bound.lower ≤ t ∧ t ≤ verified.bound.upper := by
  unfold verifyStamps at valid
  split at valid
  · rename_i authenticated
    simp only [acceptBound, List.map_map, Function.comp_def, Stamp.memberBound,
      List.length_map, List.all_map] at valid
    split at valid
    · rename_i checks
      obtain ⟨unique, enough, allValid⟩ := checks
      cases lo : (stamps.map Stamp.lower).min? with
      | none => simp [lo] at valid
      | some lower =>
        cases hi : (stamps.map Stamp.upper).max? with
        | none => simp [lo, hi] at valid
        | some upper =>
          simp [lo, hi] at valid
          subst verified
          let signers := stamps.map Stamp.keeper
          have configured : signers ⊆ roster := by
            intro keeper present
            obtain ⟨stamp, inStamps, rfl⟩ := List.mem_map.mp present
            have validMember := List.all_eq_true.mp allValid stamp inStamps
            simp at validMember
            exact validMember.1.1
          have votes : Majority roster signers.contains :=
            (distinct_configured_votes_are_majority distinct unique configured).mpr (by
              simp [odd]
              omega)
          have honest : Majority roster (fun k => !stolen k) := by
            have counts := complementary_count roster stolen
            unfold Majority majority
            omega
          obtain ⟨keeper, _, signed, clean⟩ := majorities_overlap roster _ _ votes honest
          obtain ⟨stamp, inStamps, rfl⟩ := List.mem_map.mp (List.contains_iff_mem.mp signed)
          have truthful : stolen stamp.keeper = false := by simpa using clean
          have signatureCheck := List.all_eq_true.mp authenticated stamp inStamps
          simp only [Bool.and_eq_true, beq_iff_eq] at signatureCheck
          obtain ⟨sameChallenge, signature⟩ := signatureCheck
          obtain ⟨t, issued⟩ := history.authentic stamp signature truthful
          obtain ⟨origin, before, received⟩ := history.requestFirst stamp t issued
          have ⟨loTime, hiTime⟩ := history.clockBounds stamp t issued truthful
          have loEnvelope := (List.min?_eq_some_iff.mp lo).2 _ (List.mem_map_of_mem inStamps)
          have hiEnvelope := (List.max?_eq_some_iff.mp hi).2 _ (List.mem_map_of_mem inStamps)
          exact ⟨stamp, inStamps, t, origin, truthful, issued,
            by simpa [sameChallenge] using received, before,
            Nat.le_trans loEnvelope loTime, Nat.le_trans hiTime hiEnvelope⟩
    · contradiction
  · contradiction

/-- A challenge is produced by hashing a verified cut before sending it.
Hash injectivity identifies that cut from the challenge received by the signer. -/
structure CutChallenges (Cut : Type) (received : Challenge → Nat → Prop) where
  hash : Cut → Challenge
  injective : ∀ {a b}, hash a = hash b → a = b
  verifiedAt : Cut → Nat → Prop
  formed : ∀ challenge origin, received challenge origin →
    ∃ cut atTime, verifiedAt cut atTime ∧ atTime ≤ origin ∧ hash cut = challenge

/-- TM2. HV4 gives a commit no later than cut verification. The bound is
inclusive in milliseconds, since a commit and stamp can share a timestamp. -/
theorem durable_before {Cut : Type} {signatureValid stolen roster f stamps verified}
    (history : StampHistory signatureValid stolen) (cuts : CutChallenges Cut history.received)
    (covered : Cut → Nat → Prop) (committed : Nat → Nat → Prop)
    (verifiedCutCommits : ∀ cut pos atTime, cuts.verifiedAt cut atTime → covered cut pos →
      ∃ commitTime ≤ atTime, committed pos commitTime)
    {cut : Cut} {pos : Nat} (covers : covered cut pos)
    (distinct : (roster : List KeeperId).Nodup) (odd : roster.length = 2 * f + 1)
    (keyBound : roster.countP stolen ≤ f)
    (valid : verifyStamps roster f signatureValid (cuts.hash cut) stamps = some verified) :
    ∃ commitTime ≤ verified.bound.upper, committed pos commitTime := by
  obtain ⟨_, _, stampedAt, origin, _, _, received, requestFirst, _, upper⟩ :=
    stamp_bound_sound distinct odd keyBound history valid
  obtain ⟨actual, verifiedAt, verifiedFirst, requestBound, hashEq⟩ :=
    cuts.formed _ _ received
  have same := cuts.injective hashEq
  subst actual
  obtain ⟨commitTime, commitFirst, commit⟩ := verifiedCutCommits cut pos verifiedAt verifiedFirst covers
  exact ⟨commitTime, by omega, commit⟩

/-- A stamp handler only receives a local time sample and an attestation signer. -/
def handleStamp (keeper : KeeperId) (challenge : Challenge) (bounds : Bounds)
    (sign : KeeperId → Challenge → Bounds → ByteArray) : Stamp :=
  ⟨keeper, challenge, bounds.lower, bounds.upper, sign keeper challenge bounds⟩

def stampStep {State : Type} (state : State) (keeper : KeeperId) (challenge : Challenge)
    (bounds : Bounds) (sign : KeeperId → Challenge → Bounds → ByteArray) : State × Stamp :=
  (state, handleStamp keeper challenge bounds sign)

/-- TM3. The global stream map, and therefore every Life in it, is unchanged. -/
theorem stamp_stateless {State : Type} (state : State) (keeper : KeeperId) (challenge : Challenge)
    (bounds : Bounds) (sign : KeeperId → Challenge → Bounds → ByteArray) :
    (stampStep state keeper challenge bounds sign).1 = state := rfl

private def testStamp (keeper : KeeperId) : Stamp := ⟨keeper, 0, 10, 11, ByteArray.empty⟩

#guard (verifyStamps [1, 2, 3] 1 (fun _ => true) 0 [testStamp 1]).isNone
#guard (verifyStamps [1, 2, 3] 1 (fun _ => true) 0 [testStamp 1, testStamp 1]).isNone
#guard (verifyStamps [1, 2, 3] 1 (fun _ => true) 0 [testStamp 1, testStamp 2]).isSome

end Logkeeper.Time
