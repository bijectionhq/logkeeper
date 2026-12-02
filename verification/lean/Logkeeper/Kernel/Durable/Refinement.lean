import Logkeeper.Kernel.System
import Logkeeper.Kernel.Durable.Atomic
import Logkeeper.Kernel.Durable.Keeper

namespace Logkeeper.Kernel.Durable

set_option warningAsError true

variable {Payload : Type} [DecidableEq Payload] [PayloadSize Payload]

/-- W1's System is for one stream. At that boundary the WAL projection is
    indexed by the member whose copy of this stream is being interpreted. -/
abbrev KeeperEngine (Payload : Type) := Engine.State Member (Life Payload) (Invocation Payload) (KReply Payload)
abbrev KeeperAction (Payload : Type) := Atomic.Action Member (Invocation Payload) (KReply Payload)
abbrev KeeperEffect (Payload : Type) := Engine.Effect Member (Invocation Payload) (KReply Payload)

def Invocation.message (invocation : Invocation Payload) : Message Payload :=
  ⟨invocation.request, invocation.context⟩

def packetAction (packet : Delivery Payload) : KeeperAction Payload :=
  .deliver packet.message.context.member ⟨packet.message.request, packet.message.context⟩ packet.answer

def receiptAction (held : Engine.Held Member (Invocation Payload) (KReply Payload)) : KeeperAction Payload :=
  .deliver held.reply.stream held.reply.request held.reply.value

/-- Requests are taken from the abstract environment's already admitted
    network traffic, in order, and with multiplicity. -/
def Inputs (net : List (Message Payload)) : List (KeeperAction Payload) → Prop
  | [] => True
  | .deliver member invocation _ :: rest =>
    invocation.context.member = member ∧ invocation.message ∈ net ∧ Inputs (net.erase invocation.message) rest
  | .lose _ :: rest | .restart :: rest => Inputs net rest

/-- Instrument W1's actual deliver steps with the reply values they produce.
    `delivered` in W1 is durable protocol evidence. Only the selection below
    is sent to the public network. -/
inductive SystemRun (genesis : Genesis) : System Payload → List (KeeperAction Payload) →
    List (Option (Delivery Payload)) → System Payload → Prop
  | refl (s) : SystemRun genesis s [] [] s
  | deliver {s t actions packets} (message : Message Payload) (pending : message ∈ s.net)
      (rest : SystemRun genesis (s.deliver message) actions packets t) :
      SystemRun genesis s (packetAction (Delivery.step message (s.keepers message.context.member)) :: actions)
        (some (Delivery.step message (s.keepers message.context.member)) :: packets) t
  | lose {s t actions packets} (member : Member)
      (rest : SystemRun genesis (s.lose member) actions packets t) :
      SystemRun genesis s (.lose member :: actions) (none :: packets) t
  | restart {s t actions packets} (rest : SystemRun genesis s actions packets t) :
      SystemRun genesis s (.restart :: actions) (none :: packets) t

private theorem steps_prepend {genesis : Genesis} {s t u : System Payload}
    (first : System.Next genesis s t) (rest : System.Steps genesis t u) :
    System.Steps genesis s u := by
  induction rest with
  | refl => exact .next (.refl _) first
  | next _ next ih => exact .next ih next

theorem SystemRun.steps {genesis : Genesis} {s t : System Payload} {actions packets}
    (path : SystemRun genesis s actions packets t) : System.Steps genesis s t := by
  induction path with
  | refl => exact .refl _
  | deliver message pending _ ih => exact steps_prepend (.deliver message pending) ih
  | lose member _ ih => exact steps_prepend (.lose member) ih
  | restart _ ih => exact steps_prepend (.restart _) ih

theorem SystemRun.deliver_packet {genesis : Genesis} {s t : System Payload} {actions packets}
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

private theorem deliver_agrees (s : System Payload) (member : Member) (invocation : Invocation Payload)
    (route : invocation.context.member = member) :
    (s.deliver invocation.message).keepers =
      Atomic.applyImages keeperInterpreter s.keepers (member, .request invocation) := by
  funext other
  simp only [System.deliver, System.replace, Invocation.message, route,
    Atomic.applyImages, Disk.applyRow]
  by_cases same : other = member
  · subst other
    simp only [ite_true, Disk.applyLife, keeper_interprets]
    rfl
  · simp [same, Ne.symm same]

private theorem lose_agrees (s : System Payload) (member : Member) :
    (s.lose member).keepers = Atomic.applyImages keeperInterpreter s.keepers (member, .lose) := by
  funext other
  by_cases same : other = member
  · subst other
    simp [System.lose, System.replace, Atomic.applyImages, Disk.applyRow, Disk.applyLife, keeperInterpreter]
  · simp [System.lose, System.replace, Atomic.applyImages, Disk.applyRow, same, Ne.symm same]

private theorem realize (genesis : Genesis) {first last : Member → Life Payload} {actions : List (KeeperAction Payload)}
    (path : Atomic.Path keeperInterpreter first actions last) (s : System Payload)
    (sameImages : s.keepers = first) (inputs : Inputs s.net actions) :
    ∃ after packets, SystemRun genesis s actions packets after ∧ after.keepers = last := by
  induction path generalizing s with
  | refl => exact ⟨s, [], .refl _, sameImages⟩
  | @cons before middle ending action later step tail ih =>
    cases step with
    | deliver member invocation =>
      obtain ⟨owner, pending, more⟩ := inputs
      have nextImage := deliver_agrees s member invocation owner
      rw [sameImages] at nextImage
      obtain ⟨after, packets, run, endImage⟩ := ih (s.deliver invocation.message) nextImage more
      refine ⟨after, some (Delivery.step invocation.message (s.keepers invocation.context.member)) :: packets, ?_, endImage⟩
      have recorded : packetAction (Delivery.step invocation.message (s.keepers invocation.context.member)) =
          .deliver member invocation (keeperInterpreter.decide (before member) invocation).2 := by
        obtain ⟨r, ctx⟩ := invocation
        simp only [packetAction, Invocation.message, Delivery.step, keeper_interprets, invocationStep,
          sameImages, owner]
      rw [← recorded]
      exact .deliver invocation.message pending run
    | lose member =>
      have nextImage := lose_agrees s member
      rw [sameImages] at nextImage
      obtain ⟨after, packets, run, endImage⟩ := ih (s.lose member) nextImage inputs
      exact ⟨after, none :: packets, .lose member run, endImage⟩
    | restart =>
      obtain ⟨after, packets, run, endImage⟩ := ih s sameImages inputs
      exact ⟨after, none :: packets, .restart run, endImage⟩

abbrev KeeperReceipt (Payload : Type) := Engine.Held Member (Invocation Payload) (KReply Payload)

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

/-- DUR. Every gate-and-disk step lifts to W1's System from the published
    keeper images. Its visible reply sequence is exactly the gate's sequence,
    projected from the real abstract delivers of the selected prefix. At a
    restart, newly durable operations are delivered silently, followed by a
    restart and the authenticated per-copy losses. Unpublished rows issue no
    abstract deliver. -/
theorem keeper_refines_atomic_durable_keeper (genesis : Genesis)
    {before after : KeeperEngine Payload} {event : Engine.Event Member (Invocation Payload)}
    {effects : List (KeeperEffect Payload)} {abstract : System Payload}
    (reachable : Engine.Reachable keeperInterpreter before)
    (transition : Engine.Next keeperInterpreter before event after effects)
    (same : abstract.keepers = Atomic.absorb keeperInterpreter before)
    (inputs : Inputs abstract.net (Atomic.schedule keeperInterpreter before after event)) :
    ∃ result packets,
      System.Steps genesis abstract result ∧
      SystemRun genesis abstract (Atomic.schedule keeperInterpreter before after event) packets result ∧
      result.keepers = Atomic.absorb keeperInterpreter after ∧
      (publicPackets before.gate.published packets (Atomic.outputs effects)).map packetAction =
        (Atomic.outputs effects).map receiptAction := by
  have simulated := Atomic.step_simulates keeperInterpreter reachable transition
  obtain ⟨result, packets, run, sameAfter⟩ := realize genesis simulated.steps abstract same inputs
  refine ⟨result, packets, run.steps, run, sameAfter, publicPackets_exact _ _ _ ?_⟩
  intro held released
  exact run.deliver_packet (simulated.emitted held released)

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
  funext member
  simp [System.deliver, System.replace, readOnly]
  by_cases same : member = message.context.member
  · simp [same]
  · simp [same]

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
