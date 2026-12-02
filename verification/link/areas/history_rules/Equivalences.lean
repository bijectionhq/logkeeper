import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.history_rules.Reference

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.Generated.history_rules

open Areas.history_rules

theorem link_quorum (count f : Nat) (members distinct signatures : Bool) :
    quorum count f members distinct signatures ↔
      Reference.quorum count f members distinct signatures = true := by
  simp [quorum, Reference.quorum, Attest.Certificate.quorum]

theorem link_step_rule (stream index previous next certified roster : Bool) :
    step_rule stream index previous next certified roster ↔
      Reference.stepRule stream index previous next certified roster = true := by
  simp [step_rule, Reference.stepRule, Attest.stepRule]

theorem link_head_fits (cut : Bool) (size : Nat) (empty ended : Bool) (end_ : Nat) :
    head_fits cut size empty ended end_ ↔ Reference.headFits cut size empty ended end_ = true := by
  cases empty <;> simp [head_fits, Reference.headFits, Attest.headFits]

theorem link_roster_step (enrolling seen active : Bool) :
    roster_step enrolling seen active ↔ Reference.rosterStep enrolling seen active = true := by
  cases enrolling <;> simp [roster_step, Reference.rosterStep, Attest.rosterStepGuard]

theorem link_pick_survivor (current candidate : Nat) :
    pick_survivor current candidate ↔ Reference.pickSurvivor current candidate = true := by
  simp [pick_survivor, Reference.pickSurvivor, Attest.useSurvivor]

theorem link_page_positions (from_ count floor end_ : Nat) :
    page_positions_ok from_ count floor end_ ↔ Reference.pagePositions from_ count floor end_ = true := by
  simp only [page_positions_ok, Reference.pagePositions, Attest.pagePositionsOk, decide_eq_true_eq]
  omega

end Logkeeper.Generated.history_rules
