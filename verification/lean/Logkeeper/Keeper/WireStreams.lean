/-!
AUDIT4-B2-streams: `net/src/transport/serve.rs` (`serve_connection`,
`serve_streams`, `admit_stream`, `serve_stream`), `net/src/kwire.rs`
(`receive_body`) and `net/src/transport/client.rs` (`exchange`).

`serve_connection` checks the negotiated ALPN and derives one caller from the
TLS leaf before `serve_streams` runs. `serve_streams` accepts each HTTP/2
stream, admits or resets it (`admit_stream`), and pushes `serve_stream` into a
`FuturesUnordered`, so the accept loop and every other stream keep running
while one decision blocks. `serve_stream` receives one complete body
(`receive_body`: exactly the declared `content-length`, no trailers), runs one
`spawn_blocking` decision `service.step(&caller, request)`, and sends its reply
on the same `SendResponse`. A reset, timeout or disconnect drops the reply; a
blocking decision may still finish afterwards.

The model tracks one connection: a phase per stream id, the declared length per
stream, and a ghost log of decisions `(stream, body)`. The service is a
function `svc caller body`.

Proved here:
* `at_most_once`: no stream id occurs twice in the decision log.
* `reply_from_decision`: a reply on stream `i` is `svc caller b` for the body
  `b` decided on `i`, under the connection's TLS caller, and `b` has the
  declared length.
* `Step.frame` and `stream_completes`: a step touches one stream, and a stream
  with a complete body completes on its own whatever the other streams do,
  including a blocked or reset one.
* `retired_alpn_cannot_dispatch`: a session without the current ALPN never
  reaches `serve_streams`.
-/

namespace Logkeeper.Keeper.WireStreams

inductive Phase (R : Type) where
  | idle
  | receiving (len : Nat)
  | deciding (body : List Nat)
  | orphaned (body : List Nat)
  | replying (reply : R)
  | done (reply : R)
  | reset

structure Conn (C R : Type) where
  caller : C
  phase : Nat → Phase R
  declared : Nat → Nat
  decisions : List (Nat × List Nat)

variable {C R : Type}

def Conn.initial (caller : C) : Conn C R := ⟨caller, fun _ => .idle, fun _ => 0, []⟩

def Conn.put (c : Conn C R) (i : Nat) (p : Phase R) : Conn C R :=
  ⟨c.caller, fun j => if j = i then p else c.phase j, c.declared, c.decisions⟩

def Conn.admitAt (c : Conn C R) (i len : Nat) : Conn C R :=
  ⟨c.caller, fun j => if j = i then .receiving len else c.phase j,
    fun j => if j = i then len else c.declared j, c.decisions⟩

def Conn.decideAt (c : Conn C R) (i : Nat) (body : List Nat) (p : Phase R) : Conn C R :=
  ⟨c.caller, fun j => if j = i then p else c.phase j, c.declared, (i, body) :: c.decisions⟩

/-- One connection's stream events. `accept`/`refuse` is `admit_stream`;
`receive` is a complete `receive_body`; `decide` is the `spawn_blocking`
closure; `abandon` is a reset, timeout or disconnect during the decision,
which `finish` lets run to completion without a reply; `deliver` sends the
reply on the stream's own `SendResponse`. -/
inductive Step (svc : C → List Nat → R) : Conn C R → Conn C R → Prop
  | accept (c : Conn C R) (i len : Nat) (fresh : c.phase i = .idle) : Step svc c (c.admitAt i len)
  | refuse (c : Conn C R) (i : Nat) (fresh : c.phase i = .idle) : Step svc c (c.put i .reset)
  | receive (c : Conn C R) (i len : Nat) (body : List Nat) (h : c.phase i = .receiving len)
      (complete : body.length = len) : Step svc c (c.put i (.deciding body))
  | cancel (c : Conn C R) (i len : Nat) (h : c.phase i = .receiving len) :
      Step svc c (c.put i .reset)
  | decide (c : Conn C R) (i : Nat) (body : List Nat) (h : c.phase i = .deciding body) :
      Step svc c (c.decideAt i body (.replying (svc c.caller body)))
  | abandon (c : Conn C R) (i : Nat) (body : List Nat) (h : c.phase i = .deciding body) :
      Step svc c (c.put i (.orphaned body))
  | finish (c : Conn C R) (i : Nat) (body : List Nat) (h : c.phase i = .orphaned body) :
      Step svc c (c.decideAt i body .reset)
  | deliver (c : Conn C R) (i : Nat) (r : R) (h : c.phase i = .replying r) :
      Step svc c (c.put i (.done r))
  | drop (c : Conn C R) (i : Nat) (r : R) (h : c.phase i = .replying r) :
      Step svc c (c.put i .reset)

inductive Reach (svc : C → List Nat → R) (caller : C) : Conn C R → Prop
  | initial : Reach svc caller (Conn.initial caller)
  | next {c c' : Conn C R} : Reach svc caller c → Step svc c c' → Reach svc caller c'

inductive Star (svc : C → List Nat → R) : Conn C R → Conn C R → Prop
  | refl (c : Conn C R) : Star svc c c
  | tail {a b c : Conn C R} : Star svc a b → Step svc b c → Star svc a c

section Lemmas
variable {c : Conn C R} {i j len : Nat} {p : Phase R} {body : List Nat}

theorem put_self : (c.put i p).phase i = p := by simp [Conn.put]

theorem put_ne (h : j ≠ i) : (c.put i p).phase j = c.phase j := by simp [Conn.put, h]

theorem admitAt_self : (c.admitAt i len).phase i = .receiving len := by simp [Conn.admitAt]

theorem admitAt_ne (h : j ≠ i) : (c.admitAt i len).phase j = c.phase j := by
  simp [Conn.admitAt, h]

theorem admitAt_declared_self : (c.admitAt i len).declared i = len := by simp [Conn.admitAt]

theorem admitAt_declared_ne (h : j ≠ i) : (c.admitAt i len).declared j = c.declared j := by
  simp [Conn.admitAt, h]

theorem decideAt_self : (c.decideAt i body p).phase i = p := by simp [Conn.decideAt]

theorem decideAt_ne (h : j ≠ i) : (c.decideAt i body p).phase j = c.phase j := by
  simp [Conn.decideAt, h]

end Lemmas

/-- What a stream's phase says about its decisions (`dec b`: `(i, b)` is
logged) and its declared length. -/
def PhaseOk (svc : C → List Nat → R) (caller : C) (dec : List Nat → Prop) (len : Nat) :
    Phase R → Prop
  | .idle => ∀ b, ¬ dec b
  | .receiving l => (∀ b, ¬ dec b) ∧ l = len
  | .deciding b => (∀ b', ¬ dec b') ∧ b.length = len
  | .orphaned b => (∀ b', ¬ dec b') ∧ b.length = len
  | .replying r => ∃ b, dec b ∧ r = svc caller b
  | .done r => ∃ b, dec b ∧ r = svc caller b
  | .reset => True

def StreamOk (svc : C → List Nat → R) (caller : C) (c : Conn C R) (i : Nat) : Prop :=
  PhaseOk svc caller (fun b => (i, b) ∈ c.decisions) (c.declared i) (c.phase i)

structure Inv (svc : C → List Nat → R) (caller : C) (c : Conn C R) : Prop where
  caller_eq : c.caller = caller
  once : (c.decisions.map Prod.fst).Nodup
  complete : ∀ i b, (i, b) ∈ c.decisions → b.length = c.declared i
  streams : ∀ i, StreamOk svc caller c i

section Invariant
variable {svc : C → List Nat → R} {caller : C}

theorem StreamOk.frame {c c' : Conn C R} {j : Nat}
    (hph : c'.phase j = c.phase j) (hd : c'.declared j = c.declared j)
    (hm : ∀ b, (j, b) ∈ c'.decisions ↔ (j, b) ∈ c.decisions) (h : StreamOk svc caller c j) :
    StreamOk svc caller c' j := by
  have e : (fun b => (j, b) ∈ c'.decisions) = (fun b => (j, b) ∈ c.decisions) :=
    funext fun b => propext (hm b)
  unfold StreamOk
  rw [hph, hd, e]
  exact h

theorem Inv.put {c : Conn C R} {i : Nat} {p : Phase R} (h : Inv svc caller c)
    (hp : PhaseOk svc caller (fun b => (i, b) ∈ c.decisions) (c.declared i) p) :
    Inv svc caller (c.put i p) where
  caller_eq := h.caller_eq
  once := h.once
  complete := h.complete
  streams j := by
    by_cases e : j = i
    · rw [e]
      unfold StreamOk
      rw [put_self]
      exact hp
    · exact StreamOk.frame (put_ne e) rfl (fun _ => Iff.rfl) (h.streams j)

theorem Inv.decideAt {c : Conn C R} {i : Nat} {body : List Nat} {p : Phase R}
    (h : Inv svc caller c) (fresh : ∀ b, (i, b) ∉ c.decisions) (hlen : body.length = c.declared i)
    (hp : PhaseOk svc caller (fun b => (i, b) ∈ (i, body) :: c.decisions) (c.declared i) p) :
    Inv svc caller (c.decideAt i body p) where
  caller_eq := h.caller_eq
  once := by
    show List.Nodup (((i, body) :: c.decisions).map Prod.fst)
    rw [List.map_cons, List.nodup_cons]
    refine ⟨?_, h.once⟩
    intro hm
    obtain ⟨⟨j, b⟩, hb, e⟩ := List.mem_map.mp hm
    have e' : j = i := e
    rw [e'] at hb
    exact fresh b hb
  complete j b hb := by
    rcases List.mem_cons.mp hb with e | hb
    · cases e
      exact hlen
    · exact h.complete j b hb
  streams j := by
    by_cases e : j = i
    · rw [e]
      unfold StreamOk
      rw [decideAt_self]
      exact hp
    · refine StreamOk.frame (decideAt_ne e) rfl ?_ (h.streams j)
      intro b
      constructor
      · intro hb
        rcases List.mem_cons.mp hb with e' | hb
        · cases e'
          exact absurd rfl e
        · exact hb
      · intro hb
        exact List.mem_cons.mpr (Or.inr hb)

theorem Inv.initial : Inv svc caller (Conn.initial caller) where
  caller_eq := rfl
  once := List.nodup_nil
  complete _ _ hb := by cases hb
  streams _ := by
    unfold StreamOk
    intro _ hb
    cases hb

theorem Inv.next {c c' : Conn C R} (h : Inv svc caller c) (s : Step svc c c') :
    Inv svc caller c' := by
  cases s with
  | accept _ i len fresh =>
    have hi : ∀ b, (i, b) ∉ c.decisions := by
      have := h.streams i
      unfold StreamOk at this
      rw [fresh] at this
      exact this
    refine ⟨h.caller_eq, h.once, fun j b hb => ?_, fun j => ?_⟩
    · by_cases e : j = i
      · rw [e] at hb
        exact absurd hb (hi b)
      · rw [admitAt_declared_ne e]
        exact h.complete j b hb
    · by_cases e : j = i
      · rw [e]
        unfold StreamOk
        rw [admitAt_self, admitAt_declared_self]
        exact And.intro hi rfl
      · exact StreamOk.frame (admitAt_ne e) (admitAt_declared_ne e) (fun _ => Iff.rfl) (h.streams j)
  | refuse _ i _ => exact h.put trivial
  | receive _ i len body hph complete =>
    have hi := h.streams i
    unfold StreamOk at hi
    rw [hph] at hi
    obtain ⟨hnd, hl⟩ := hi
    exact h.put (And.intro hnd (complete.trans hl))
  | cancel _ i _ _ => exact h.put trivial
  | decide _ i body hph =>
    have hi := h.streams i
    unfold StreamOk at hi
    rw [hph] at hi
    obtain ⟨hnd, hl⟩ := hi
    refine h.decideAt hnd hl ?_
    exact Exists.intro body (And.intro (List.mem_cons.mpr (Or.inl rfl)) (by rw [h.caller_eq]))
  | abandon _ i body hph =>
    have hi := h.streams i
    unfold StreamOk at hi
    rw [hph] at hi
    obtain ⟨hnd, hl⟩ := hi
    exact h.put (And.intro hnd hl)
  | finish _ i body hph =>
    have hi := h.streams i
    unfold StreamOk at hi
    rw [hph] at hi
    obtain ⟨hnd, hl⟩ := hi
    exact h.decideAt hnd hl trivial
  | deliver _ i r hph =>
    have hi := h.streams i
    unfold StreamOk at hi
    rw [hph] at hi
    exact h.put hi
  | drop _ i _ _ => exact h.put trivial

theorem Reach.inv {c : Conn C R} (r : Reach svc caller c) : Inv svc caller c := by
  induction r with
  | initial => exact Inv.initial
  | next _ s ih => exact ih.next s

/-- Each admitted stream's request executes at most once. -/
theorem at_most_once {c : Conn C R} (r : Reach svc caller c) : (c.decisions.map Prod.fst).Nodup :=
  r.inv.once

/-- A reply on stream `i` comes from the decision on `i`'s own complete body,
under the connection's TLS caller. -/
theorem reply_from_decision {c : Conn C R} (r : Reach svc caller c) {i : Nat} {reply : R}
    (h : c.phase i = .replying reply ∨ c.phase i = .done reply) :
    ∃ body, (i, body) ∈ c.decisions ∧ reply = svc caller body ∧ body.length = c.declared i := by
  have hi := r.inv.streams i
  unfold StreamOk at hi
  rcases h with h | h
  · rw [h] at hi
    obtain ⟨b, hb, e⟩ := hi
    exact ⟨b, hb, e, r.inv.complete i b hb⟩
  · rw [h] at hi
    obtain ⟨b, hb, e⟩ := hi
    exact ⟨b, hb, e, r.inv.complete i b hb⟩

end Invariant

/-- Every step changes one stream. -/
theorem Step.frame {svc : C → List Nat → R} {c c' : Conn C R} (s : Step svc c c') :
    ∃ i, ∀ j, j ≠ i → c'.phase j = c.phase j := by
  cases s with
  | accept _ i _ _ => exact ⟨i, fun _ hj => admitAt_ne hj⟩
  | refuse _ i _ => exact ⟨i, fun _ hj => put_ne hj⟩
  | receive _ i _ _ _ _ => exact ⟨i, fun _ hj => put_ne hj⟩
  | cancel _ i _ _ => exact ⟨i, fun _ hj => put_ne hj⟩
  | decide _ i _ _ => exact ⟨i, fun _ hj => decideAt_ne hj⟩
  | abandon _ i _ _ => exact ⟨i, fun _ hj => put_ne hj⟩
  | finish _ i _ _ => exact ⟨i, fun _ hj => decideAt_ne hj⟩
  | deliver _ i _ _ => exact ⟨i, fun _ hj => put_ne hj⟩
  | drop _ i _ _ => exact ⟨i, fun _ hj => put_ne hj⟩

/-- A stream whose complete body arrived finishes with its own reply, using
only its own steps: no hypothesis on any other stream, which may be blocked in
a decision or reset. -/
theorem stream_completes {svc : C → List Nat → R} {c : Conn C R} {i len : Nat} {body : List Nat}
    (hph : c.phase i = .receiving len) (complete : body.length = len) :
    ∃ c', Star svc c c' ∧ c'.phase i = .done (svc c.caller body) ∧
      ∀ j, j ≠ i → c'.phase j = c.phase j := by
  have s1 : Step svc c (c.put i (.deciding body)) := Step.receive c i len body hph complete
  have s2 : Step svc (c.put i (.deciding body))
      ((c.put i (.deciding body)).decideAt i body (.replying (svc c.caller body))) :=
    Step.decide _ i body put_self
  have s3 : Step svc ((c.put i (.deciding body)).decideAt i body (.replying (svc c.caller body)))
      (((c.put i (.deciding body)).decideAt i body (.replying (svc c.caller body))).put i
        (.done (svc c.caller body))) :=
    Step.deliver _ i _ decideAt_self
  refine ⟨_, Star.tail (Star.tail (Star.tail (Star.refl c) s1) s2) s3, put_self, ?_⟩
  intro j hj
  rw [put_ne hj, decideAt_ne hj, put_ne hj]

/-- The accept loop admits a fresh stream whatever the other streams do. -/
theorem admit_enabled {svc : C → List Nat → R} {c : Conn C R} {i : Nat} (len : Nat)
    (fresh : c.phase i = .idle) :
    Step svc c (c.admitAt i len) ∧ ∀ j, j ≠ i → (c.admitAt i len).phase j = c.phase j :=
  ⟨Step.accept c i len fresh, fun _ hj => admitAt_ne hj⟩

/-! ## The ALPN gate -/

/-- `serve_connection`: `serve_streams` runs only on a session that negotiated
the current ALPN. -/
def serveConnection (current : List Nat) (alpn : Option (List Nat)) (caller : C) :
    Option (Conn C R) :=
  if alpn = some current then some (Conn.initial caller) else none

theorem retired_alpn_cannot_dispatch {current retired : List Nat} (h : retired ≠ current)
    (caller : C) : serveConnection (R := R) current (some retired) caller = none := by
  simp [serveConnection, h]

theorem missing_alpn_cannot_dispatch (current : List Nat) (caller : C) :
    serveConnection (R := R) current none caller = none := by
  simp [serveConnection]

theorem current_alpn_serves (current : List Nat) (caller : C) :
    serveConnection (R := R) current (some current) caller = some (Conn.initial caller) := by
  simp [serveConnection]

/-! ## Controls -/

/-- Mutation: decisions serialized on the connection (the accept loop awaits
each decision), so a decision runs only while no other stream is deciding. -/
def serialEnabled (c : Conn C R) (i : Nat) : Prop := ∀ j, j ≠ i → ∀ b, c.phase j ≠ .deciding b

/-- Stream 0's decision is blocked; stream 1 holds a complete body. -/
def blockedConn : Conn Unit Nat :=
  ⟨(), fun j => if j = 0 then .deciding [0] else if j = 1 then .deciding [1] else .idle,
    fun j => if j ≤ 1 then 1 else 0, []⟩

theorem serialized_decision_control (svc : Unit → List Nat → Nat) :
    ¬ serialEnabled blockedConn 1 ∧
      Step svc blockedConn (blockedConn.decideAt 1 [1] (.replying (svc () [1]))) := by
  constructor
  · intro h
    exact h 0 (by decide) [0] rfl
  · exact Step.decide blockedConn 1 [1] rfl

/-- Mutation: `serve_connection` without the ALPN check. -/
def serveUnchecked (alpn : Option (List Nat)) (caller : C) : Option (Conn C R) :=
  some (Conn.initial caller)

theorem unchecked_alpn_control (svc : Unit → List Nat → Nat) (retired : List Nat) :
    ∃ c, serveUnchecked (some retired) () = some c ∧
      ∃ c', Star svc c c' ∧ c'.decisions ≠ [] := by
  have s1 : Step svc (Conn.initial ()) ((Conn.initial ()).admitAt 0 0) := Step.accept _ 0 0 rfl
  have s2 : Step svc ((Conn.initial ()).admitAt 0 0)
      (((Conn.initial ()).admitAt 0 0).put 0 (.deciding [])) :=
    Step.receive _ 0 0 [] admitAt_self rfl
  have s3 := Step.decide (svc := svc) (((Conn.initial ()).admitAt 0 0).put 0 (.deciding [])) 0 []
    put_self
  exact ⟨_, rfl, _, Star.tail (Star.tail (Star.tail (Star.refl _) s1) s2) s3,
    by simp [Conn.decideAt]⟩

end Logkeeper.Keeper.WireStreams
