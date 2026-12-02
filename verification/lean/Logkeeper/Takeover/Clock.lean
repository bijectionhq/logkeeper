import Logkeeper.Kernel.Keeper

namespace Logkeeper.Takeover

open Kernel

/-- A keeper uses its own clock to compute the idle duration for the next step. -/
def idleMs (now touched : Nat) : Nat := now - touched

def recordActivity (touched now : Nat) (activity : Bool) : Nat :=
  if activity then now else touched

theorem touched_advance {touched previous now : Nat} (valid : touched ≤ previous)
    (monotonic : previous ≤ now) (activity : Bool) :
    touched ≤ recordActivity touched now activity ∧ recordActivity touched now activity ≤ now := by
  cases activity <;> simp [recordActivity] <;> omega

/-- This is the volatile half of one concrete keeper step, including the clock
sample passed into the kernel. A restart passes no request and resets touched. -/
structure TimedKeeper (Payload : Type) where
  life : Life Payload
  touched : Nat

def TimedKeeper.deliver {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]
    (state : TimedKeeper Payload) (now : Nat) (request : KRequest Payload) (ctx : Ctx) :
    TimedKeeper Payload × KReply Payload × Bool :=
  let (life, reply, activity) := Keeper.step state.life request
    { ctx with idleMs := idleMs now state.touched }
  (⟨life, recordActivity state.touched now activity⟩, reply, activity)

def TimedKeeper.restart {Payload : Type} (state : TimedKeeper Payload) (now : Nat) :
    TimedKeeper Payload :=
  { state with touched := now }

end Logkeeper.Takeover
