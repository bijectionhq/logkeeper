import Logkeeper.Kernel.System
import Logkeeper.Kernel.Durable.Activity

namespace Logkeeper.Kernel.Durable

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- Member labels retain the history key recorded for a request. -/
abbrev KeeperAction (Payload : Type) := Atomic.Action Member (Invocation Payload) (KReply Payload)

/-- Storage selects an image by physical keeper. -/
abbrev PhysicalAction (Payload : Type) := Atomic.Action KeeperId (Invocation Payload) (KReply Payload)

def PhysicalAction.memberAction : PhysicalAction Payload → KeeperAction Payload
  | .deliver _ invocation reply => .deliver invocation.context.member invocation reply
  | .lose keeper => .lose ⟨keeper, 0⟩
  | .restart => .restart

def Invocation.message (invocation : Invocation Payload) : Message Payload :=
  ⟨invocation.request, invocation.context⟩

def packetAction (packet : Delivery Payload) : KeeperAction Payload :=
  .deliver packet.message.context.member ⟨packet.message.request, packet.message.context⟩ packet.answer

def physicalReceiptAction (held : Engine.Held KeeperId (Invocation Payload) (KReply Payload)) : PhysicalAction Payload :=
  .deliver held.reply.stream held.reply.request held.reply.value

def receiptAction (held : Engine.Held KeeperId (Invocation Payload) (KReply Payload)) : KeeperAction Payload :=
  (physicalReceiptAction held).memberAction

/-- Requests are taken from the abstract environment's already admitted
    network traffic, in order, and with multiplicity. -/
def Inputs (net : List (Message Payload)) : List (KeeperAction Payload) → Prop
  | [] => True
  | .deliver member invocation _ :: rest =>
    invocation.context.member = member ∧ invocation.message ∈ net ∧ Inputs (net.erase invocation.message) rest
  | .lose _ :: rest | .restart :: rest => Inputs net rest

def PhysicalInputs (net : List (Message Payload)) : List (PhysicalAction Payload) → Prop
  | [] => True
  | .deliver keeper invocation _ :: rest =>
    invocation.context.keeper = keeper ∧ invocation.message ∈ net ∧ PhysicalInputs (net.erase invocation.message) rest
  | .lose _ :: rest | .restart :: rest => PhysicalInputs net rest

/-- The abstract volatile table accompanies W1's clock-independent System. -/
structure TimedSystem (Payload : Type) where
  system : System Payload
  touched : Member → Nat

/-- The paired simulation relates the published life image and the exact local
    activity table. The speculative image is used only while planning a group. -/
def KeeperRefines (abstract : TimedSystem Payload) (concrete : KeeperState Payload) : Prop :=
  (abstract.system.images, abstract.touched) =
    (Atomic.absorb keeperInterpreter concrete.engine, fun member => concrete.touched member.keeper)

private def TimedSystem.keeperTouched (s : TimedSystem Payload) (keeper : KeeperId) : Nat :=
  s.touched ⟨keeper, 0⟩

def TimedSystem.prepare (s : TimedSystem Payload) (event : KeeperEvent Payload) : TimedSystem Payload :=
  match event with
  | .plan work =>
    let planned := (planKeeperRound ⟨s.system.images, s.keeperTouched⟩ work).1
    {s with touched := fun member => planned.touched member.keeper}
  | _ => s

def TimedSystem.finish (s : TimedSystem Payload) (event : KeeperEvent Payload) : TimedSystem Payload :=
  match event with
  | .recover _ _ now => {s with touched := fun member => now member.keeper}
  | _ => s

@[simp] theorem TimedSystem.prepare_system (s : TimedSystem Payload) (event : KeeperEvent Payload) :
    (s.prepare event).system = s.system := by cases event <;> rfl

omit [DecidableEq Payload] [PayloadSize Payload] in
@[simp] theorem TimedSystem.finish_system (s : TimedSystem Payload) (event : KeeperEvent Payload) :
    (s.finish event).system = s.system := by cases event <;> rfl

/-- Instrument W1's actual deliver steps with the reply values they produce.
    Activity was sampled at planning time. The core steps use those samples,
    and each preserves the volatile table, including the restart stutter. -/
inductive SystemRun (genesis : Genesis) : TimedSystem Payload → List (KeeperAction Payload) →
    List (Option (Delivery Payload)) → TimedSystem Payload → Prop
  | refl (s) : SystemRun genesis s [] [] s
  | deliver {s t actions packets} (message : Message Payload) (pending : message ∈ s.system.net)
      (rest : SystemRun genesis {s with system := s.system.deliver message} actions packets t) :
      SystemRun genesis s (packetAction (Delivery.step message (s.system.keepers message.context.member)) :: actions)
        (some (Delivery.step message (s.system.keepers message.context.member)) :: packets) t
  | lose {s t actions packets} (member : Member)
      (rest : SystemRun genesis {s with system := s.system.lose member} actions packets t) :
      SystemRun genesis s (.lose member :: actions) (none :: packets) t
  | restart {s t actions packets} (rest : SystemRun genesis s actions packets t) :
      SystemRun genesis s (.restart :: actions) (none :: packets) t

/-- Planning updates activity before the core schedule. A boot finishes with
    the shell's clock reset after the core restart and any recorded losses. -/
def TimedSystemRun (genesis : Genesis) (event : KeeperEvent Payload) (s : TimedSystem Payload)
    (actions : List (PhysicalAction Payload)) (packets : List (Option (Delivery Payload)))
    (t : TimedSystem Payload) : Prop :=
  ∃ core, SystemRun genesis (s.prepare event) (actions.map PhysicalAction.memberAction) packets core ∧ core.finish event = t

private theorem steps_prepend {genesis : Genesis} {s t u : System Payload}
    (first : System.Next genesis s t) (rest : System.Steps genesis t u) :
    System.Steps genesis s u := by
  induction rest with
  | refl => exact .next (.refl _) first
  | next _ next ih => exact .next ih next

theorem SystemRun.steps {genesis : Genesis} {s t : TimedSystem Payload} {actions packets}
    (path : SystemRun genesis s actions packets t) : System.Steps genesis s.system t.system := by
  induction path with
  | refl => exact .refl _
  | deliver message pending _ ih => exact steps_prepend (.deliver message pending) ih
  | lose member _ ih => exact steps_prepend (.lose member) ih
  | restart _ ih => exact steps_prepend (.restart _) ih

theorem SystemRun.touched_eq {genesis : Genesis} {s t : TimedSystem Payload} {actions packets}
    (path : SystemRun genesis s actions packets t) : t.touched = s.touched := by
  induction path with
  | refl => rfl
  | deliver _ _ _ ih => exact ih
  | lose _ _ ih => exact ih
  | restart _ ih => exact ih

/-- Any restart in the abstract schedule can be isolated as a stutter on
    the entire paired state, including both the system and `touched`. -/
theorem SystemRun.restart_stutters {genesis : Genesis} {s t : TimedSystem Payload}
    {before after : List (KeeperAction Payload)} {packets}
    (path : SystemRun genesis s (before ++ .restart :: after) packets t) :
    ∃ middle first last, packets = first ++ none :: last ∧
      SystemRun genesis s before first middle ∧
      SystemRun genesis middle [.restart] [none] middle ∧
      SystemRun genesis middle after last t := by
  induction before generalizing s packets with
  | nil =>
    cases path with
    | restart rest => exact ⟨s, [], _, rfl, .refl _, .restart (.refl _), rest⟩
  | cons action tail ih =>
    simp only [List.cons_append] at path
    cases path with
    | deliver message pending rest =>
      obtain ⟨middle, first, last, pieces, prefixRun, reboot, suffixRun⟩ := ih rest
      exact ⟨middle, _ :: first, last, congrArg (List.cons _) pieces,
        .deliver message pending prefixRun, reboot, suffixRun⟩
    | lose member rest =>
      obtain ⟨middle, first, last, pieces, prefixRun, reboot, suffixRun⟩ := ih rest
      exact ⟨middle, none :: first, last, congrArg (List.cons none) pieces,
        .lose member prefixRun, reboot, suffixRun⟩
    | restart rest =>
      obtain ⟨middle, first, last, pieces, prefixRun, reboot, suffixRun⟩ := ih rest
      exact ⟨middle, none :: first, last, congrArg (List.cons none) pieces,
        .restart prefixRun, reboot, suffixRun⟩

/-- The restart in a recovery schedule leaves both components unchanged.
    The chosen suffix precedes it, and loss and the shell reset follow it. -/
theorem TimedSystemRun.recovery_restart_stutters (genesis : Genesis)
    (before after : KeeperEngine Payload) (ending : Nat) (lost : List KeeperId) (now : KeeperId → Nat)
    {s t : TimedSystem Payload} {packets}
    (run : TimedSystemRun genesis (.recover ending lost now) s
      (Atomic.schedule keeperInterpreter before after (.restart ending lost)) packets t) :
    let rows := (before.disk.log.take ending).drop before.gate.published
    let image := Atomic.absorb keeperInterpreter before
    ∃ middle core first last, packets = first ++ none :: last ∧
      SystemRun genesis s ((Atomic.commands keeperInterpreter image rows).map PhysicalAction.memberAction) first middle ∧
      SystemRun genesis middle [.restart] [none] middle ∧
      SystemRun genesis middle
        ((Atomic.commands keeperInterpreter (Atomic.replayImages keeperInterpreter image rows)
          (lost.map fun keeper => (keeper, .lose))).map PhysicalAction.memberAction) last core ∧
      t.system = core.system ∧ t.touched = fun member => now member.keeper := by
  obtain ⟨core, path, rfl⟩ := run
  simp only [TimedSystem.prepare, Atomic.schedule, List.map_append, List.map_cons,
    PhysicalAction.memberAction, List.append_assoc, List.singleton_append] at path
  obtain ⟨middle, first, last, pieces, prefixRun, reboot, suffixRun⟩ := path.restart_stutters
  exact ⟨middle, core, first, last, pieces, prefixRun, reboot, suffixRun, rfl, rfl⟩

theorem SystemRun.deliver_packet {genesis : Genesis} {s t : TimedSystem Payload} {actions packets}
    (path : SystemRun genesis s actions packets t) {member : Member} {invocation : Invocation Payload}
    {answer : KReply Payload} {index : Nat}
    (delivered : actions[index]? = some (Atomic.Action.deliver member invocation answer)) :
    ∃ packet, packets[index]? = some (some packet) ∧
      packetAction packet = .deliver member invocation answer := by
  induction path generalizing index with
  | refl => simp at delivered
  | deliver message _ _ ih =>
    cases index with
    | zero =>
      simp only [List.getElem?_cons_zero, Option.some.injEq] at delivered
      exact ⟨_, rfl, delivered⟩
    | succ index => exact ih delivered
  | lose member _ ih =>
    cases index with
    | zero => simp at delivered
    | succ index => exact ih delivered
  | restart _ ih =>
    cases index with
    | zero => simp at delivered
    | succ index => exact ih delivered

private theorem deliver_agrees (s : System Payload) (keeper : KeeperId) (invocation : Invocation Payload)
    (route : invocation.context.keeper = keeper) :
    (s.deliver invocation.message).images =
      Atomic.applyImages keeperInterpreter s.images (keeper, .request invocation) := by
  funext other
  simp only [System.deliver, System.replace, Invocation.message, route,
    Atomic.applyImages, Disk.applyRow]
  by_cases same : other = keeper
  · subst other
    simp only [ite_true, Disk.applyLife, keeper_interprets]
    rfl
  · simp [same, Ne.symm same]

private theorem lose_agrees (s : System Payload) (keeper : KeeperId) :
    (s.lose ⟨keeper, 0⟩).images = Atomic.applyImages keeperInterpreter s.images (keeper, .lose) := by
  funext other
  by_cases same : other = keeper
  · subst other
    simp [System.lose, System.replace, Atomic.applyImages, Disk.applyRow, Disk.applyLife, keeperInterpreter]
  · simp [System.lose, System.replace, Atomic.applyImages, Disk.applyRow, same, Ne.symm same]

private theorem realize (genesis : Genesis) {first last : KeeperId → Life Payload} {actions : List (PhysicalAction Payload)}
    (path : Atomic.Path keeperInterpreter first actions last) (s : TimedSystem Payload)
    (sameImages : s.system.images = first) (inputs : PhysicalInputs s.system.net actions) :
    ∃ after packets, SystemRun genesis s (actions.map PhysicalAction.memberAction) packets after ∧
      after.system.images = last := by
  induction path generalizing s with
  | refl => exact ⟨s, [], .refl _, sameImages⟩
  | @cons before middle ending action later step tail ih =>
    cases step with
    | deliver keeper invocation =>
      obtain ⟨owner, pending, more⟩ := inputs
      have nextImage := deliver_agrees s.system keeper invocation owner
      rw [sameImages] at nextImage
      obtain ⟨after, packets, run, endImage⟩ := ih {s with system := s.system.deliver invocation.message} nextImage more
      refine ⟨after, some (Delivery.step invocation.message (s.system.keepers invocation.context.member)) :: packets, ?_, endImage⟩
      have recorded : packetAction (Delivery.step invocation.message (s.system.keepers invocation.context.member)) =
          .deliver invocation.context.member invocation (keeperInterpreter.decide (before keeper) invocation).2 := by
        obtain ⟨r, ctx⟩ := invocation
        change ctx.keeper = keeper at owner
        simp only [packetAction, Invocation.message, Delivery.step, keeper_interprets, invocationStep, System.keepers,
          Ctx.member, sameImages, owner]
      simp only [List.map_cons, PhysicalAction.memberAction, ← recorded]
      exact .deliver invocation.message pending run
    | lose keeper =>
      have nextImage := lose_agrees s.system keeper
      rw [sameImages] at nextImage
      obtain ⟨after, packets, run, endImage⟩ := ih {s with system := s.system.lose ⟨keeper, 0⟩} nextImage inputs
      exact ⟨after, none :: packets, .lose ⟨keeper, 0⟩ run, endImage⟩
    | restart =>
      obtain ⟨after, packets, run, endImage⟩ := ih s sameImages inputs
      exact ⟨after, none :: packets, .restart run, endImage⟩

abbrev KeeperReceipt (Payload : Type) := Engine.Held KeeperId (Invocation Payload) (KReply Payload)

/-- Read the reply at the exact abstract delivery position of each released
    receipt, preserving the gate's order and multiplicity. -/
def publicPackets (published : Nat) (packets : List (Option (Delivery Payload)))
    (released : List (KeeperReceipt Payload)) : List (Delivery Payload) :=
  released.filterMap fun held => (packets[held.reply.readAt - published]?).join

omit [DecidableEq Payload] [PayloadSize Payload] in
private theorem publicPackets_exact (published : Nat) (packets : List (Option (Delivery Payload)))
    (released : List (KeeperReceipt Payload))
    (available : ∀ held ∈ released, ∃ packet, packets[held.reply.readAt - published]? = some (some packet) ∧
      packetAction packet = receiptAction held) :
    (publicPackets published packets released).map packetAction = released.map receiptAction := by
  induction released with
  | nil => rfl
  | cons first later ih =>
    obtain ⟨packet, atIndex, firstEq⟩ := available first List.mem_cons_self
    have after := ih (fun held member => available held (List.mem_cons_of_mem _ member))
    simp [publicPackets, atIndex, firstEq, ← after]

/-- The two planners agree on the sampled rows as well as on the resulting
    image and activity. Planning begins with an entirely published journal. -/
theorem keeper_round_matches {before after : KeeperState Payload} {work : List (RoundWork Payload)} {effects}
    {abstract : TimedSystem Payload} (next : KeeperNext before (.plan work) after effects)
    (related : KeeperRefines abstract before) :
    planKeeperRound ⟨abstract.system.images, abstract.keeperTouched⟩ work = before.plan work := by
  have atPublished := next.plan_starts_at_published
  have images : abstract.system.images =
      Disk.image keeperInterpreter before.engine.disk before.engine.disk.log.length := by
    simpa only [Atomic.absorb, atPublished] using congrArg Prod.fst related
  have touched : abstract.keeperTouched = before.touched := by
    funext keeper
    exact congrFun (congrArg Prod.snd related) ⟨keeper, 0⟩
  simp only [KeeperState.plan, images, touched]

private theorem touched_agrees {before after : KeeperState Payload} {event : KeeperEvent Payload} {effects}
    {abstract core : TimedSystem Payload} (next : KeeperNext before event after effects)
    (related : KeeperRefines abstract before)
    (fixed : core.touched = (abstract.prepare event).touched) :
    (core.finish event).touched = fun member => after.touched member.keeper := by
  have touched : abstract.touched = fun member => before.touched member.keeper := congrArg Prod.snd related
  rw [next.touch]
  cases event with
  | plan work =>
    simpa only [TimedSystem.finish, TimedSystem.prepare, KeeperEvent.touchedAfter,
      keeper_round_matches next related] using fixed
  | recover => rfl
  | complete | checkpoint => exact fixed.trans touched

/-- DUR. Each concrete step refines W1 on the pair of published keeper images
    and volatile activity. The abstract planner samples each guard against the
    table left by the preceding work. The core restart stutters on both
    components. Recovery may first select a newer prefix, then record losses
    and reset activity to the monotone local clock before service resumes. -/
theorem keeper_refines_atomic_durable_keeper (genesis : Genesis)
    {before after : KeeperState Payload} {event : KeeperEvent Payload}
    {effects : List (KeeperEffect Payload)} {abstract : TimedSystem Payload}
    (reachable : Engine.Reachable keeperInterpreter before.engine)
    (transition : KeeperNext before event after effects)
    (same : KeeperRefines abstract before)
    (inputs : PhysicalInputs abstract.system.net (Atomic.schedule keeperInterpreter before.engine after.engine
      (event.storage before))) :
    ∃ result packets,
      System.Steps genesis abstract.system result.system ∧
      TimedSystemRun genesis event abstract
        (Atomic.schedule keeperInterpreter before.engine after.engine (event.storage before)) packets result ∧
      KeeperRefines result after ∧ (∀ member, abstract.touched member ≤ result.touched member) ∧
      (publicPackets before.engine.gate.published packets (Atomic.outputs effects)).map packetAction =
        (Atomic.outputs effects).map receiptAction := by
  have simulated := Atomic.step_simulates keeperInterpreter reachable transition.storage
  have images := congrArg Prod.fst same
  have oldTouched := congrArg Prod.snd same
  obtain ⟨core, packets, run, endImages⟩ := realize genesis simulated.steps (abstract.prepare event)
    (by simpa only [TimedSystem.prepare_system] using images)
    (by simpa only [TimedSystem.prepare_system] using inputs)
  have endTouched := touched_agrees transition same run.touched_eq
  refine ⟨core.finish event, packets, ?_, ⟨core, run, rfl⟩, ?_, ?_, publicPackets_exact _ _ _ ?_⟩
  · simpa only [TimedSystem.prepare_system, TimedSystem.finish_system] using run.steps
  · exact Prod.ext (by simpa only [TimedSystem.finish_system] using endImages) endTouched
  · intro member
    rw [show abstract.touched = (fun member => before.touched member.keeper) from oldTouched, endTouched]
    exact transition.touched_mono member.keeper
  · intro held released
    apply run.deliver_packet
    rw [List.getElem?_map, simulated.emitted held released]
    rfl

/-- A stable, read-only decision refines the same `deliver` without appending
    a row or asking the executor to sync an empty WAL group. -/
theorem keeper_refines_read_only (genesis : Genesis) (s : System Payload)
    (gate : Gate.State (Delivery Payload)) (message : Message Payload) (pending : message ∈ s.net)
    (running : gate.halted = false) (idle : gate.phase = .idle)
    (stable : gate.written = gate.published)
    (readOnly : (Delivery.step message (s.keepers message.context.member)).after =
      s.keepers message.context.member) :
    let packet := Delivery.step message (s.keepers message.context.member)
    System.Next genesis s (s.deliver message) ∧ (s.deliver message).keepers = s.keepers ∧
      (Gate.advance gate (.planned gate.published [⟨packet, gate.published⟩])).2 =
        [.release [⟨packet, gate.published⟩]] := by
  refine ⟨.deliver message pending, ?_, Gate.read_only_release gate _ running idle stable⟩
  change (Delivery.step message (s.images message.context.keeper)).after =
    s.images message.context.keeper at readOnly
  funext member
  by_cases same : member.keeper = message.context.keeper
  · simp [System.keepers, System.deliver, System.replace, readOnly, same]
  · simp [System.keepers, System.deliver, System.replace, same]

/-- An operation outside the selected crash prefix has no abstract delivery.
    Any corresponding request still pending on the abstract network can drop. -/
theorem drop_unpublished (genesis : Genesis) (s : System Payload) (abandoned : List (Message Payload)) :
    ∃ t, System.Steps genesis s t ∧ t.keepers = s.keepers ∧ t.delivered = s.delivered := by
  induction abandoned generalizing s with
  | nil => exact ⟨s, .refl s, rfl, rfl⟩
  | cons request rest ih =>
    by_cases queued : request ∈ s.net
    · obtain ⟨t, steps, images, deliveries⟩ := ih (s.drop request)
      exact ⟨t, steps_prepend (.drop request queued) steps, images, deliveries⟩
    · exact ih s

end Logkeeper.Kernel.Durable
