/-!
# The hash chain

Positions start at 1. `chainTo H d0 f n` is the chain digest of the records `f 1 .. f n`,
starting from the fixed digest `d0` at position 0:

    chainTo f 0       = d0
    chainTo f (n + 1) = H (chainTo f n) (f (n + 1))

The only cryptographic premise of the model is `ChainInjective H`: the chain step is
injective in both arguments. It is the symbolic stand-in for SHA-256 collision resistance
(premise `H-inj` in `verification/formal-inventory.md`). It is a hypothesis of every theorem
that uses it, never an axiom.
-/

namespace Logkeeper.Ideal

/-- Premise `H-inj`: one chain step determines its predecessor digest and its record. -/
def ChainInjective {D R : Type} (H : D → R → D) : Prop :=
  ∀ a b x y, H a x = H b y → a = b ∧ x = y

/-- The chain digest of `f 1 .. f n`. -/
def chainTo {D R : Type} (H : D → R → D) (d0 : D) (f : Nat → R) : Nat → D
  | 0 => d0
  | n + 1 => H (chainTo H d0 f n) (f (n + 1))

/-- `f` and `g` hold the same records at positions `1 .. n`. -/
def Agree {R : Type} (f g : Nat → R) (n : Nat) : Prop :=
  ∀ p, 0 < p → p ≤ n → f p = g p

theorem Agree.symm {R : Type} {f g : Nat → R} {n : Nat} (h : Agree f g n) : Agree g f n :=
  fun p h0 hp => (h p h0 hp).symm

theorem Agree.trans {R : Type} {f g h : Nat → R} {n : Nat}
    (h1 : Agree f g n) (h2 : Agree g h n) : Agree f h n :=
  fun p h0 hp => (h1 p h0 hp).trans (h2 p h0 hp)

theorem Agree.mono {R : Type} {f g : Nat → R} {n m : Nat} (h : Agree f g n) (hm : m ≤ n) :
    Agree f g m :=
  fun p h0 hp => h p h0 (Nat.le_trans hp hm)

theorem Agree.refl {R : Type} (f : Nat → R) (n : Nat) : Agree f f n := fun _ _ _ => rfl

/-- The chain digest at `n` depends only on the records at `1 .. n`. -/
theorem chainTo_congr {D R : Type} (H : D → R → D) (d0 : D) {f g : Nat → R} :
    ∀ {n}, Agree f g n → chainTo H d0 f n = chainTo H d0 g n
  | 0, _ => rfl
  | n + 1, h => by
    simp only [chainTo]
    rw [chainTo_congr H d0 (h.mono (Nat.le_succ n)), h (n + 1) (Nat.succ_pos n) (Nat.le_refl _)]

/-- Under `H-inj`, equal chain digests at `n` mean equal records at `1 .. n`. -/
theorem agree_of_chainTo {D R : Type} {H : D → R → D} (hinj : ChainInjective H) (d0 : D)
    {f g : Nat → R} : ∀ {n}, chainTo H d0 f n = chainTo H d0 g n → Agree f g n
  | 0, _ => fun p h0 hp => absurd hp (by omega)
  | n + 1, h => by
    simp only [chainTo] at h
    obtain ⟨hc, hr⟩ := hinj _ _ _ _ h
    have ih := agree_of_chainTo hinj d0 hc
    intro p h0 hp
    by_cases hpn : p ≤ n
    · exact ih p h0 hpn
    · have : p = n + 1 := by omega
      subst this; exact hr

/-- Extending a digest `d` sitting at position `p` by the records `f (p + 1) .. f (p + j)`. -/
def extend {D R : Type} (H : D → R → D) (d : D) (f : Nat → R) (p : Nat) : Nat → D
  | 0 => d
  | j + 1 => H (extend H d f p j) (f (p + j + 1))

/-- A full chain is its own prefix extended. -/
theorem chainTo_eq_extend {D R : Type} (H : D → R → D) (d0 : D) (f : Nat → R) (p : Nat) :
    ∀ j, chainTo H d0 f (p + j) = extend H (chainTo H d0 f p) f p j
  | 0 => rfl
  | j + 1 => by
    show H (chainTo H d0 f (p + j)) (f (p + j + 1)) = _
    rw [chainTo_eq_extend H d0 f p j]; rfl

/-- Under `H-inj`, two extensions of the same length that end equal started equal. -/
theorem extend_start_eq {D R : Type} {H : D → R → D} (hinj : ChainInjective H)
    {d d' : D} {f f' : Nat → R} {p : Nat} :
    ∀ j, extend H d f p j = extend H d' f' p j → d = d'
  | 0, h => h
  | j + 1, h => by
    simp only [extend] at h
    exact extend_start_eq hinj j (hinj _ _ _ _ h).1

/-- Under `H-inj`, two extensions of the same length that end equal started equal and added the
same records. -/
theorem extend_eq_records {D R : Type} {H : D → R → D} (hinj : ChainInjective H)
    {d d' : D} {f f' : Nat → R} {p : Nat} :
    ∀ j, extend H d f p j = extend H d' f' p j → d = d' ∧ ∀ i, i < j → f (p + i + 1) = f' (p + i + 1)
  | 0, h => ⟨h, fun _ hi => absurd hi (Nat.not_lt_zero _)⟩
  | j + 1, h => by
    simp only [extend] at h
    obtain ⟨hprev, hrec⟩ := hinj _ _ _ _ h
    obtain ⟨hd, hrecs⟩ := extend_eq_records hinj j hprev
    refine ⟨hd, fun i hi => ?_⟩
    by_cases e : i = j
    · subst e; exact hrec
    · exact hrecs i (by omega)

end Logkeeper.Ideal
