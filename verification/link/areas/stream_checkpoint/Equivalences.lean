import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.stream_checkpoint.Reference

set_option warningAsError true
set_option autoImplicit false
set_option linter.unusedSimpArgs false

namespace Logkeeper.Generated.stream_checkpoint

open Logkeeper.StreamWAL Logkeeper.CheckpointLink

/-- The transition into retirement represents the model's publication of the
index name. Earlier stages and other completion events cannot reach it. -/
theorem link_checkpoint_step (stage event : UInt8) :
    checkpoint_step stage event = some 5 ↔
      event = 4 ∧ (publishEvent (beforeFinalSync stage)
        .syncIndexDirectory).isSome = true := by
  by_cases equal : stage = event
  · subst event
    by_cases four : stage = 4
    · simp [four, checkpoint_step, publishEvent]
    · by_cases zero : stage = 0 <;> by_cases one : stage = 1 <;>
        by_cases two : stage = 2 <;> by_cases three : stage = 3 <;>
        by_cases five : stage = 5 <;>
        simp [checkpoint_step, publishEvent, zero, one, two, three, four, five]
  · simp [checkpoint_step, publishEvent, equal]
    intro eventIsFour stageIsFour
    exact equal (Eq.trans stageIsFour (Eq.symm eventIsFour))

end Logkeeper.Generated.stream_checkpoint
