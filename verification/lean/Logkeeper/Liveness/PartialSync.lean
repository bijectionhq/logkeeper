import Std

namespace Logkeeper.Liveness

/-- All times are natural-number milliseconds. Rates are integer parts per million. -/
def ppm : Nat := 1000000

structure PartialSync where
  gst : Nat
  delay : Nat
  drift : Nat
  drift_lt : drift < ppm

/-- The sub-millisecond error accounts for integral clock readings at both endpoints. -/
def ClockRate (sync : PartialSync) (clock : Nat → Nat) : Prop :=
  (∀ start finish, start ≤ finish → clock start ≤ clock finish) ∧
  ∀ start finish, sync.gst ≤ start → start ≤ finish →
    (finish - start) * (ppm - sync.drift) ≤ (clock finish - clock start) * ppm + (ppm - 1) ∧
    (clock finish - clock start) * ppm ≤ (finish - start) * (ppm + sync.drift) + (ppm - 1)

/-- Round up the real time needed for an integral local timer. -/
def timerBudget (sync : PartialSync) (localMs : Nat) : Nat :=
  (localMs * ppm + (ppm - sync.drift - 1)) / (ppm - sync.drift)

theorem timer_expires {sync : PartialSync} {clock : Nat → Nat}
    (rate : ClockRate sync clock) {start : Nat} (afterGST : sync.gst ≤ start) (localMs : Nat) :
    localMs ≤ clock (start + timerBudget sync localMs) - clock start := by
  let slow := ppm - sync.drift
  have positive : 0 < slow := Nat.sub_pos_of_lt sync.drift_lt
  have divLower : localMs * ppm ≤ timerBudget sync localMs * slow := by
    have div := Nat.mod_add_div (localMs * ppm + (slow - 1)) slow
    have mod := Nat.mod_lt (localMs * ppm + (slow - 1)) positive
    change (localMs * ppm + (slow - 1)) / slow * slow ≥ localMs * ppm
    rw [Nat.mul_comm]
    omega
  have elapsed := (rate.2 start (start + timerBudget sync localMs) afterGST (Nat.le_add_right ..)).1
  rw [Nat.add_sub_cancel_left] at elapsed
  have scaled := Nat.le_trans divLower elapsed
  unfold ppm at scaled
  omega

/-- A strict real-time margin implies a strict integral margin only after rounding. -/
theorem activity_stays_recent {sync : PartialSync} {clock : Nat → Nat}
    (rate : ClockRate sync clock) {start finish gap quiet : Nat}
    (afterGST : sync.gst ≤ start) (ordered : start ≤ finish)
    (recent : finish - start ≤ gap + sync.delay)
    (margin : (gap + sync.delay) * (ppm + sync.drift) + (ppm - 1) < quiet * ppm) :
    clock finish - clock start < quiet := by
  have elapsed := (rate.2 start finish afterGST ordered).2
  have bound := Nat.add_le_add_right (Nat.mul_le_mul_right (ppm + sync.drift) recent) (ppm - 1)
  exact Nat.lt_of_mul_lt_mul_right (Nat.lt_of_le_of_lt (Nat.le_trans elapsed bound) margin)

def RespondsIn (ready : Nat → Prop) (start budget : Nat) : Prop :=
  ∃ finish, start ≤ finish ∧ finish ≤ start + budget ∧ ready finish

theorem RespondsIn.thenDo {first second : Nat → Prop} {start a b : Nat}
    (one : RespondsIn first start a) (two : ∀ t, first t → RespondsIn second t b) :
    RespondsIn second start (a + b) := by
  obtain ⟨mid, hs, ha, ok⟩ := one
  obtain ⟨finish, hm, hb, done⟩ := two mid ok
  exact ⟨finish, Nat.le_trans hs hm, by omega, done⟩

/-- Responsive endpoints deliver the request and its reply within one bound each. -/
structure Responsive (sync : PartialSync) (Received Replied : Nat → Prop) where
  request : ∀ t, sync.gst ≤ t → RespondsIn Received t sync.delay
  reply : ∀ t, Received t → RespondsIn Replied t sync.delay

theorem responsive_round_trip {sync Received Replied start}
    (endpoint : Responsive sync Received Replied) (afterGST : sync.gst ≤ start) :
    RespondsIn Replied start (2 * sync.delay) := by
  simpa [Nat.two_mul] using (endpoint.request start afterGST).thenDo endpoint.reply


-- Dropping drift from the activity check would treat four real milliseconds
-- as strictly below five local milliseconds even on a 1.25x clock.
example : 4 < 5 ∧ ¬ (4 + 4 / 4 < 5) := by decide

end Logkeeper.Liveness
