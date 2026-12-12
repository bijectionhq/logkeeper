/-!
AUDIT4-B2-bytes: `net/src/transport/budget.rs` (`Budget::{new, request,
reply}`, `reserve`, `transport_budget`), `net/src/transport/serve.rs`
(`serve_streams`, `admit_stream`, `serve_stream`, `ChargedReply`),
`net/src/kwire.rs` (`receive_body`, `send_body`) and
`proto/src/wire/encode.rs` (`WireWriter`, `encode_reply_reserved`).

`transport_budget` is one process-wide `Budget`: every connection's streams
draw request charges from one semaphore and reply charges from another. A
charge of `len` bytes takes `len.max(STREAM_BYTES).div_ceil(KIB)` permits of
one KiB, and `Budget::new(bytes)` gives each pool `bytes / 2 KiB` permits.

A stream is keyed by `(connection, stream)`. `admit_stream` reserves the
request before `serve_stream` assembles the body; `receive_body` keeps the body
within the declared length. The request permit moves into the `spawn_blocking`
closure and drops when the decision ends, whether or not the stream is still
attached. The reply is counted, reserved, then encoded; its permit lives in the
`Bytes` owner, and every DATA slice `send_body` queues shares that owner.

Proved here:
* `Inv.next`, `shared_budget`: across all connections, the request charges and
  the reply charges each stay within their pool, in permits and in bytes.
* `reserved_before_assembly`, `held_through_detached_decision`,
  `reply_outlives_slices`: per stream, the request charge exists from
  admission until the decision ends (detached or not) and covers the received
  bytes; the reply charge exists while any slice of the reply is live.
* `countAll_eq`, `encodeReserved_exact`: the counting writer yields exactly
  the encoded length, so the reply reservation is for the encoded size.
-/

namespace Logkeeper.Keeper.WireBytes

/-! ## Reply size -/

/-- A `BatchSeal`'s canonical fields with their fixed widths. -/
structure Seal where
  last : List Nat
  previousLast : List Nat
  previous : List Nat
  chain : List Nat
  plainRoot : List Nat
  commit : List Nat
  signature : List Nat
  last_len : last.length = 8
  previousLast_len : previousLast.length = 8
  previous_len : previous.length = 32
  chain_len : chain.length = 32
  plainRoot_len : plainRoot.length = 32
  commit_len : commit.length = 8
  signature_len : signature.length = 64

/-- `BATCH_SEAL_BYTES`. -/
def batchSealBytes : Nat := 8 + 8 + 32 + 32 + 32 + 8 + 64

/-- `BatchSeal::put`. -/
def Seal.put (s : Seal) : List Nat :=
  s.last ++ s.previousLast ++ s.previous ++ s.chain ++ s.plainRoot ++ s.commit ++ s.signature

theorem Seal.put_length (s : Seal) : s.put.length = batchSealBytes := by
  simp [Seal.put, batchSealBytes, s.last_len, s.previousLast_len, s.previous_len, s.chain_len,
    s.plainRoot_len, s.commit_len, s.signature_len]

/-- The `WireWriter` primitives `write_reply` uses: `put` (and the integer
writers built on it), `put_encoded`, and `seal`. `write_reply` issues the same
operations in both modes, since its control flow reads only the reply. -/
inductive Op where
  | put (bytes : List Nat)
  | encoded (field : List Nat)
  | seal (s : Seal)

/-- `WireWriter::Bytes`. -/
def Op.write (out : List Nat) : Op → List Nat
  | .put b => out ++ b
  | .encoded f => out ++ f
  | .seal s => out ++ s.put

/-- `WireWriter::Count`. -/
def Op.count (n : Nat) : Op → Nat
  | .put b => n + b.length
  | .encoded f => n + f.length
  | .seal _ => n + batchSealBytes

theorem Op.count_write (out : List Nat) (op : Op) : (op.write out).length = op.count out.length := by
  cases op <;> simp [Op.write, Op.count, Seal.put_length]

def writeAll (out : List Nat) (ops : List Op) : List Nat := ops.foldl Op.write out

def countAll (n : Nat) (ops : List Op) : Nat := ops.foldl Op.count n

theorem countAll_eq (ops : List Op) :
    ∀ out : List Nat, countAll out.length ops = (writeAll out ops).length := by
  induction ops with
  | nil => intro out; rfl
  | cons op ops ih =>
    intro out
    show countAll (op.count out.length) ops = (writeAll (op.write out) ops).length
    rw [← Op.count_write, ih]

/-- `encode_reply_reserved`: count from `Count(1)` (the version byte), reserve,
then encode after `VERSION`. -/
def encodeReserved {α : Type} (version : Nat) (ops : List Op) (reserve : Nat → Option α) :
    Option (List Nat × α) :=
  (reserve (countAll 1 ops)).map fun r => (writeAll [version] ops, r)

/-- The reply's reservation is for exactly its encoded length. -/
theorem encodeReserved_exact {α : Type} {version : Nat} {ops : List Op}
    {reserve : Nat → Option α} {bytes : List Nat} {r : α}
    (h : encodeReserved version ops reserve = some (bytes, r)) : reserve bytes.length = some r := by
  unfold encodeReserved at h
  cases hr : reserve (countAll 1 ops) with
  | none =>
    rw [hr] at h
    cases h
  | some r' =>
    rw [hr] at h
    cases h
    rw [← countAll_eq ops [version]]
    exact hr

/-! ## Charges -/

/-- `reserve`: `len.max(STREAM_BYTES).div_ceil(KIB)` permits. -/
def permitsFor (len : Nat) : Nat := (max len 4096 + 1023) / 1024

theorem permitsFor_covers (len : Nat) : len ≤ permitsFor len * 1024 := by
  unfold permitsFor
  rcases Nat.le_total len 4096 with h | h
  · rw [Nat.max_eq_right h]
    omega
  · rw [Nat.max_eq_left h]
    omega

/-- `Budget::new`: each pool gets `bytes / 2 KiB` permits of one KiB. -/
theorem budget_split (bytes : Nat) : bytes / 2048 * 1024 + bytes / 2048 * 1024 ≤ bytes := by
  omega

/-- A stream: `(connection, stream id)`. -/
abbrev Key := Nat × Nat

structure Charge where
  key : Key
  bytes : Nat
  permits : Nat
  deriving DecidableEq

def total : List Charge → Nat
  | [] => 0
  | c :: cs => c.permits + total cs

def bytesTotal : List Charge → Nat
  | [] => 0
  | c :: cs => c.bytes + bytesTotal cs

/-- The charges a stream holds. -/
def only (k : Key) : List Charge → List Charge
  | [] => []
  | c :: cs => if c.key = k then c :: only k cs else only k cs

def without (k : Key) : List Charge → List Charge
  | [] => []
  | c :: cs => if c.key = k then without k cs else c :: without k cs

/-- One `Semaphore`: its permit count, free permits and outstanding permits. -/
structure Pool where
  capacity : Nat
  free : Nat
  charges : List Charge
  deriving DecidableEq

/-- `reserve`: the `u32` conversion, then `try_acquire_many_owned`. -/
def Pool.reserve (p : Pool) (k : Key) (len : Nat) : Option Pool :=
  if permitsFor len < 2 ^ 32 ∧ permitsFor len ≤ p.free then
    some ⟨p.capacity, p.free - permitsFor len, ⟨k, len, permitsFor len⟩ :: p.charges⟩
  else none

/-- Dropping stream `k`'s `OwnedSemaphorePermit`. -/
def Pool.release (p : Pool) (k : Key) : Pool :=
  ⟨p.capacity, p.free + total (only k p.charges), without k p.charges⟩

structure Pool.Ok (p : Pool) : Prop where
  conserve : p.free + total p.charges = p.capacity
  covered : ∀ c ∈ p.charges, c.bytes ≤ c.permits * 1024

theorem total_split (k : Key) (cs : List Charge) :
    total (without k cs) + total (only k cs) = total cs := by
  induction cs with
  | nil => rfl
  | cons c cs ih =>
    by_cases h : c.key = k
    · simp only [without, only, if_pos h, total]
      omega
    · simp only [without, only, if_neg h, total]
      omega

theorem bytes_le (cs : List Charge) (h : ∀ c ∈ cs, c.bytes ≤ c.permits * 1024) :
    bytesTotal cs ≤ total cs * 1024 := by
  induction cs with
  | nil => exact Nat.le_refl _
  | cons c cs ih =>
    have hc := h c (List.mem_cons.mpr (Or.inl rfl))
    have hs := ih (fun d hd => h d (List.mem_cons.mpr (Or.inr hd)))
    simp only [bytesTotal, total]
    omega

theorem mem_without {k : Key} {c : Charge} : ∀ {cs : List Charge}, c ∈ without k cs → c ∈ cs
  | [], h => h
  | d :: cs, h => by
    by_cases e : d.key = k
    · simp only [without, if_pos e] at h
      exact List.mem_cons.mpr (Or.inr (mem_without h))
    · simp only [without, if_neg e] at h
      rcases List.mem_cons.mp h with h | h
      · exact List.mem_cons.mpr (Or.inl h)
      · exact List.mem_cons.mpr (Or.inr (mem_without h))

theorem only_without_self (k : Key) (cs : List Charge) : only k (without k cs) = [] := by
  induction cs with
  | nil => rfl
  | cons c cs ih =>
    by_cases h : c.key = k
    · simp only [without, if_pos h]
      exact ih
    · simp only [without, only, if_neg h]
      exact ih

theorem only_without_ne {k k' : Key} (hk : k' ≠ k) (cs : List Charge) :
    only k' (without k cs) = only k' cs := by
  induction cs with
  | nil => rfl
  | cons c cs ih =>
    by_cases h : c.key = k
    · have h' : ¬ c.key = k' := fun e => hk (e.symm.trans h)
      simp only [without, only, if_pos h, if_neg h']
      exact ih
    · simp only [without, only, if_neg h]
      by_cases h' : c.key = k'
      · simp only [if_pos h', ih]
      · simp only [if_neg h', ih]

theorem Pool.reserve_some {p p' : Pool} {k : Key} {len : Nat} (h : p.reserve k len = some p') :
    p' = ⟨p.capacity, p.free - permitsFor len, ⟨k, len, permitsFor len⟩ :: p.charges⟩ ∧
      permitsFor len ≤ p.free := by
  unfold Pool.reserve at h
  by_cases c : permitsFor len < 2 ^ 32 ∧ permitsFor len ≤ p.free
  · rw [if_pos c] at h
    exact ⟨(Option.some.inj h).symm, c.2⟩
  · rw [if_neg c] at h
    cases h

theorem Pool.Ok.reserve {p p' : Pool} {k : Key} {len : Nat} (ok : p.Ok)
    (h : p.reserve k len = some p') : p'.Ok := by
  obtain ⟨rfl, hle⟩ := Pool.reserve_some h
  refine ⟨?_, ?_⟩
  · have := ok.conserve
    simp only [total]
    omega
  · intro c hc
    rcases List.mem_cons.mp hc with rfl | hc
    · exact permitsFor_covers len
    · exact ok.covered c hc

theorem Pool.Ok.release {p : Pool} (ok : p.Ok) (k : Key) : (p.release k).Ok := by
  refine ⟨?_, fun c hc => ok.covered c (mem_without hc)⟩
  have := ok.conserve
  have := total_split k p.charges
  show p.free + total (only k p.charges) + total (without k p.charges) = p.capacity
  omega

theorem only_reserve {p p' : Pool} {k : Key} {len : Nat} (h : p.reserve k len = some p') :
    only k p'.charges = ⟨k, len, permitsFor len⟩ :: only k p.charges ∧
      ∀ j, j ≠ k → only j p'.charges = only j p.charges := by
  obtain ⟨rfl, _⟩ := Pool.reserve_some h
  refine ⟨?_, fun j hj => ?_⟩
  · show only k (⟨k, len, permitsFor len⟩ :: p.charges) = _
    exact if_pos rfl
  · have hn : ¬ (⟨k, len, permitsFor len⟩ : Charge).key = j := fun e => hj e.symm
    show only j (⟨k, len, permitsFor len⟩ :: p.charges) = _
    exact if_neg hn

theorem only_release_self (p : Pool) (k : Key) : only k (p.release k).charges = [] :=
  only_without_self k p.charges

theorem only_release_ne (p : Pool) {k j : Key} (hj : j ≠ k) :
    only j (p.release k).charges = only j p.charges :=
  only_without_ne hj p.charges

/-! ## Streams -/

inductive Phase where
  | idle
  | receiving (len got : Nat)
  | deciding (len : Nat) (detached : Bool)
  | sending (len slices : Nat)
  | closed

/-- The process: one request pool and one reply pool shared by every
connection (`transport_budget`), and each stream's phase. -/
structure State where
  req : Pool
  rep : Pool
  phase : Key → Phase

def State.set (s : State) (k : Key) (p : Phase) (req rep : Pool) : State :=
  ⟨req, rep, fun j => if j = k then p else s.phase j⟩

/-- `accept`/`refuse` is `admit_stream`; `chunk` is one DATA frame within the
declared length; `fail` is a `receive_body` error or a dropped stream before
the decision; `detach` is a reset, timeout or disconnect while the decision
runs; `reply` counts, reserves and encodes; `replyDropped` is the same for a
detached stream, whose reply is dropped; `noRoom` is `ENHANCE_YOUR_CALM`;
`split` queues a slice of the reply; `dropSlice` and `dropLast` drop one. -/
inductive Step : State → State → Prop
  | accept (s : State) (k : Key) (len : Nat) (req' : Pool) (idle : s.phase k = .idle)
      (h : s.req.reserve k len = some req') : Step s (s.set k (.receiving len 0) req' s.rep)
  | refuse (s : State) (k : Key) (len : Nat) (idle : s.phase k = .idle)
      (h : s.req.reserve k len = none) : Step s (s.set k .closed s.req s.rep)
  | chunk (s : State) (k : Key) (len got n : Nat) (h : s.phase k = .receiving len got)
      (fits : got + n ≤ len) : Step s (s.set k (.receiving len (got + n)) s.req s.rep)
  | fail (s : State) (k : Key) (len got : Nat) (h : s.phase k = .receiving len got) :
      Step s (s.set k .closed (s.req.release k) s.rep)
  | complete (s : State) (k : Key) (len : Nat) (h : s.phase k = .receiving len len) :
      Step s (s.set k (.deciding len false) s.req s.rep)
  | detach (s : State) (k : Key) (len : Nat) (h : s.phase k = .deciding len false) :
      Step s (s.set k (.deciding len true) s.req s.rep)
  | reply (s : State) (k : Key) (len rlen : Nat) (rep' : Pool)
      (h : s.phase k = .deciding len false) (hr : s.rep.reserve k rlen = some rep') :
      Step s (s.set k (.sending rlen 1) (s.req.release k) rep')
  | replyDropped (s : State) (k : Key) (len rlen : Nat) (rep' : Pool)
      (h : s.phase k = .deciding len true) (hr : s.rep.reserve k rlen = some rep') :
      Step s (s.set k .closed (s.req.release k) (rep'.release k))
  | noRoom (s : State) (k : Key) (len : Nat) (d : Bool) (rlen : Nat)
      (h : s.phase k = .deciding len d) (hr : s.rep.reserve k rlen = none) :
      Step s (s.set k .closed (s.req.release k) s.rep)
  | split (s : State) (k : Key) (len n : Nat) (h : s.phase k = .sending len (n + 1)) :
      Step s (s.set k (.sending len (n + 2)) s.req s.rep)
  | dropSlice (s : State) (k : Key) (len n : Nat) (h : s.phase k = .sending len (n + 2)) :
      Step s (s.set k (.sending len (n + 1)) s.req s.rep)
  | dropLast (s : State) (k : Key) (len : Nat) (h : s.phase k = .sending len 1) :
      Step s (s.set k .closed s.req (s.rep.release k))

def State.initial (requests replies : Nat) : State :=
  ⟨⟨requests, requests, []⟩, ⟨replies, replies, []⟩, fun _ => .idle⟩

inductive Reach (requests replies : Nat) : State → Prop
  | initial : Reach requests replies (State.initial requests replies)
  | next {s s' : State} : Reach requests replies s → Step s s' → Reach requests replies s'

/-- The charges stream `k` holds in each pool, by phase. -/
def PhaseOk (k : Key) (oreq orep : List Charge) : Phase → Prop
  | .idle => oreq = [] ∧ orep = []
  | .receiving len got => got ≤ len ∧ oreq = [⟨k, len, permitsFor len⟩] ∧ orep = []
  | .deciding len _ => oreq = [⟨k, len, permitsFor len⟩] ∧ orep = []
  | .sending len n => 0 < n ∧ oreq = [] ∧ orep = [⟨k, len, permitsFor len⟩]
  | .closed => oreq = [] ∧ orep = []

def StreamOk (s : State) (k : Key) : Prop :=
  PhaseOk k (only k s.req.charges) (only k s.rep.charges) (s.phase k)

structure Inv (s : State) : Prop where
  req : s.req.Ok
  rep : s.rep.Ok
  streams : ∀ k, StreamOk s k

theorem State.set_self {s : State} {k : Key} {p : Phase} {req rep : Pool} :
    (s.set k p req rep).phase k = p := by
  simp [State.set]

theorem State.set_ne {s : State} {k j : Key} {p : Phase} {req rep : Pool} (h : j ≠ k) :
    (s.set k p req rep).phase j = s.phase j := by
  simp [State.set, h]

theorem Inv.set {s : State} {k : Key} {p : Phase} {req rep : Pool} (h : Inv s)
    (hreq : req.Ok) (hrep : rep.Ok)
    (freq : ∀ j, j ≠ k → only j req.charges = only j s.req.charges)
    (frep : ∀ j, j ≠ k → only j rep.charges = only j s.rep.charges)
    (hk : PhaseOk k (only k req.charges) (only k rep.charges) p) :
    Inv (s.set k p req rep) where
  req := hreq
  rep := hrep
  streams j := by
    unfold StreamOk
    by_cases e : j = k
    · rw [e, State.set_self]
      exact hk
    · have e1 : only j (s.set k p req rep).req.charges = only j s.req.charges := freq j e
      have e2 : only j (s.set k p req rep).rep.charges = only j s.rep.charges := frep j e
      rw [State.set_ne e, e1, e2]
      exact h.streams j

theorem Inv.initial (requests replies : Nat) : Inv (State.initial requests replies) where
  req := ⟨rfl, fun _ h => by cases h⟩
  rep := ⟨rfl, fun _ h => by cases h⟩
  streams _ := And.intro rfl rfl

theorem Inv.next {s s' : State} (h : Inv s) (st : Step s s') : Inv s' := by
  cases st with
  | accept k len req' idle hr =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [idle] at hk
    obtain ⟨h1, h2⟩ := hk
    have o := only_reserve hr
    refine h.set (h.req.reserve hr) h.rep o.2 (fun _ _ => rfl) ?_
    rw [o.1, h1]
    exact ⟨Nat.zero_le _, rfl, h2⟩
  | refuse k _ idle _ =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [idle] at hk
    exact h.set h.req h.rep (fun _ _ => rfl) (fun _ _ => rfl) hk
  | chunk k len got n hph fits =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h1, h2⟩ := hk
    exact h.set h.req h.rep (fun _ _ => rfl) (fun _ _ => rfl) ⟨fits, h1, h2⟩
  | fail k len got hph =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, _, h2⟩ := hk
    exact h.set (h.req.release k) h.rep (fun _ hj => only_release_ne _ hj) (fun _ _ => rfl)
      ⟨only_release_self _ _, h2⟩
  | complete k len hph =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h1, h2⟩ := hk
    exact h.set h.req h.rep (fun _ _ => rfl) (fun _ _ => rfl) ⟨h1, h2⟩
  | detach k len hph =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    exact h.set h.req h.rep (fun _ _ => rfl) (fun _ _ => rfl) hk
  | reply k len rlen rep' hph hr =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h2⟩ := hk
    have o := only_reserve hr
    refine h.set (h.req.release k) (h.rep.reserve hr) (fun _ hj => only_release_ne _ hj) o.2 ?_
    rw [only_release_self, o.1, h2]
    exact ⟨Nat.one_pos, rfl, rfl⟩
  | replyDropped k len rlen rep' hph hr =>
    have o := only_reserve hr
    exact h.set (h.req.release k) ((h.rep.reserve hr).release k)
      (fun _ hj => only_release_ne _ hj)
      (fun j hj => (only_release_ne rep' hj).trans (o.2 j hj))
      ⟨only_release_self _ _, only_release_self _ _⟩
  | noRoom k len d rlen hph _ =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h2⟩ := hk
    exact h.set (h.req.release k) h.rep (fun _ hj => only_release_ne _ hj) (fun _ _ => rfl)
      ⟨only_release_self _ _, h2⟩
  | split k len n hph =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h1, h2⟩ := hk
    exact h.set h.req h.rep (fun _ _ => rfl) (fun _ _ => rfl) ⟨Nat.succ_pos _, h1, h2⟩
  | dropSlice k len n hph =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h1, h2⟩ := hk
    exact h.set h.req h.rep (fun _ _ => rfl) (fun _ _ => rfl) ⟨Nat.succ_pos _, h1, h2⟩
  | dropLast k len hph =>
    have hk := h.streams k
    unfold StreamOk at hk
    rw [hph] at hk
    obtain ⟨_, h1, _⟩ := hk
    exact h.set h.req (h.rep.release k) (fun _ _ => rfl) (fun _ hj => only_release_ne _ hj)
      ⟨h1, only_release_self _ _⟩

theorem Reach.inv {requests replies : Nat} {s : State} (r : Reach requests replies s) : Inv s := by
  induction r with
  | initial => exact Inv.initial requests replies
  | next _ st ih => exact ih.next st

/-! ## Guarantees -/

/-- Every connection's charges come from the same two pools, and each pool's
outstanding permits and bytes stay within its capacity. -/
theorem shared_budget {requests replies : Nat} {s : State} (r : Reach requests replies s) :
    total s.req.charges ≤ s.req.capacity ∧ bytesTotal s.req.charges ≤ s.req.capacity * 1024 ∧
      total s.rep.charges ≤ s.rep.capacity ∧ bytesTotal s.rep.charges ≤ s.rep.capacity * 1024 := by
  have h := r.inv
  have q1 : total s.req.charges ≤ s.req.capacity := h.req.conserve ▸ Nat.le_add_left _ _
  have q2 : total s.rep.charges ≤ s.rep.capacity := h.rep.conserve ▸ Nat.le_add_left _ _
  have b1 := bytes_le _ h.req.covered
  have b2 := bytes_le _ h.rep.covered
  exact ⟨q1, Nat.le_trans b1 (Nat.mul_le_mul_right _ q1),
    q2, Nat.le_trans b2 (Nat.mul_le_mul_right _ q2)⟩

/-- The request is charged before its body is assembled, for its declared
length, which bounds the received bytes. -/
theorem reserved_before_assembly {requests replies : Nat} {s : State}
    (r : Reach requests replies s) {k : Key} {len got : Nat}
    (h : s.phase k = .receiving len got) :
    got ≤ len ∧ len ≤ permitsFor len * 1024 ∧ only k s.req.charges = [⟨k, len, permitsFor len⟩] := by
  have hk := r.inv.streams k
  unfold StreamOk at hk
  rw [h] at hk
  obtain ⟨h1, h2, _⟩ := hk
  exact ⟨h1, permitsFor_covers len, h2⟩

/-- A decision keeps its request charge, attached or detached. -/
theorem held_through_detached_decision {requests replies : Nat} {s : State}
    (r : Reach requests replies s) {k : Key} {len : Nat} {detached : Bool}
    (h : s.phase k = .deciding len detached) :
    only k s.req.charges = [⟨k, len, permitsFor len⟩] := by
  have hk := r.inv.streams k
  unfold StreamOk at hk
  rw [h] at hk
  obtain ⟨h1, _⟩ := hk
  exact h1

/-- While any slice of a reply is live, its reply charge is held. -/
theorem reply_outlives_slices {requests replies : Nat} {s : State}
    (r : Reach requests replies s) {k : Key} {len n : Nat}
    (h : s.phase k = .sending len n) :
    0 < n ∧ only k s.rep.charges = [⟨k, len, permitsFor len⟩] := by
  have hk := r.inv.streams k
  unfold StreamOk at hk
  rw [h] at hk
  obtain ⟨h1, _, h3⟩ := hk
  exact ⟨h1, h3⟩

/-! ## Controls -/

/-- Mutation: a pool per socket. The shared pool refuses a second 4 KiB
stream on another connection; two per-socket pools take both, 8 KiB against
a 4 KiB budget. -/
theorem per_socket_control :
    ((Pool.mk 4 4 []).reserve (0, 0) 4096).bind (fun p => p.reserve (1, 0) 4096) = none ∧
      ((Pool.mk 4 4 []).reserve (0, 0) 4096).isSome = true ∧
      ((Pool.mk 4 4 []).reserve (1, 0) 4096).isSome = true ∧ 4 * 1024 < 4096 + 4096 := by
  decide

/-- Mutation: releasing the request at disconnect. The detached decision
would hold no request charge, against `held_through_detached_decision`. -/
theorem early_release_control :
    only (0, 0) ((Pool.mk 4 0 [⟨(0, 0), 4096, 4⟩]).release (0, 0)).charges ≠
      [⟨(0, 0), 4096, permitsFor 4096⟩] := by
  decide

/-- Mutation: a count without the seal's `plain_root`. -/
theorem omitted_field_control (s : Seal) : s.put.length ≠ 8 + 8 + 32 + 32 + 8 + 64 := by
  rw [Seal.put_length]
  decide

end Logkeeper.Keeper.WireBytes
