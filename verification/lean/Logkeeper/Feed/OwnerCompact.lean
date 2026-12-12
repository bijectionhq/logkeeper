namespace Logkeeper.Feed.OwnerCompact

/-! POOLFEED-OWNER-COMPACT: atomically replace one owner journal prefix.

A projection of `OwnerStream::{image_head,write_image,read_image_head,
read_image,finish_image}` in `keeper/src/advances/owner/snapshot.rs`, of
`Checkpoints::{record,restore_clock_and_changes,next_record_at}` in
`keeper/src/advances/owner/checkpoints.rs`, of `OwnerRetention::{restore_shard,
restore_entry}` in `keeper/src/advances/owner/retention.rs`, and of
`OwnerJournal::{open_with_sync,compact,writable,persist_with}` with the
module functions `write_image`, `read_image` and `replay` in
`keeper/src/store/owner.rs`, over `publish`, `read_frame` and
`required_frame` in `keeper/src/store/format.rs`.

The owner state keeps what the image must restore: the keeper and
generation (the binding frame), the high water, the stream retirement
watermark and the checkpoint clock (the image head), every source with its
backfill window (per-source readiness is `through ≤ high`), high water,
retired floor, latest watermark and view, every retained shard with its
exact live floors (owner and per source) and its retained entries in
retention order, every checkpoint link of every issuer (the local chain and
the replicated chains) and every retired checkpoint floor. Feed keys, keeper
ids and incarnations are numbers; a link's issuer is its (owner, generation).

The image writes records in `write_image` order: sources, then each shard
followed by its entries, then links, then checkpoint floors. The reader
checks each record against the state restored by the records before it, as
`read_image` does, and an entry joins the shard with its key, as
`restore_entry` does. The safety statements are about what an accepted image
restores; a refused image fails `open` loudly (`corrupt`).

Scope edges. Prior view watermarks, boundary markers, the closed record and
the replay index (`PriorWatermark`, `Marker`, `Closed`, `ReplayFloor`,
`ReplayRecord`) are written and read by the same loop and are covered by
LKVIEW-GRACE, LKVIEW-RANGE, LKVIEW-DRAIN and AUDIT4-B6-replay; they are not
projected here. The reader's byte budget (`SHARD_BYTES`), the checkpoint
depth bound (`DELTAS_PER_FULL`), the image-head range check and frame
checksums are not projected: each only adds refusals. Tail records are
opaque operations replayed by one function; that the live mutation and its
replay are the same `OwnerStream` method is POOLFEED-OWNER-WAL. -/

structure Src where
  id : Nat
  floor : Nat
  through : Nat
  high : Nat
  retired : Nat
  watermark : Option Int
  view : Nat
  deriving DecidableEq, Repr

/-- `Source::ready`. -/
def Src.ready (x : Src) : Bool := decide (x.through ≤ x.high)

/-- The source filter of `OwnerStream::checkpoint` and `finish_image`. -/
def Src.marked (x : Src) : Bool :=
  decide (x.floor < x.high) || (x.floor != 0 && decide (x.floor ≤ x.retired))

structure Entry where
  seq : Nat
  key : Nat
  source : Nat
  srcSeq : Nat
  acceptedAt : Int
  retainedAt : Int
  deriving DecidableEq, Repr

structure Shard where
  key : Nat
  lastAt : Int
  ownerFloor : Nat
  sourceFloors : List (Nat × Nat)
  entries : List Entry
  deriving DecidableEq, Repr

structure Link where
  owner : Nat
  generation : Nat
  seq : Nat
  previous : Option Nat
  changes : List (Nat × Nat)
  retainedAt : Int
  deriving DecidableEq, Repr

structure Retired where
  owner : Nat
  generation : Nat
  floor : Nat
  deriving DecidableEq, Repr

structure Owner where
  owner : Nat
  generation : Nat
  high : Nat
  retired : Nat
  clock : Option Int
  sources : List Src
  shards : List Shard
  links : List Link
  floors : List Retired
  deriving DecidableEq, Repr

/-! ## Image records -/

inductive Rec where
  | source (x : Src)
  | shard (key : Nat) (lastAt : Int) (ownerFloor : Nat) (sourceFloors : List (Nat × Nat))
  | entry (e : Entry)
  | link (l : Link)
  | floor (r : Retired)
  deriving DecidableEq, Repr

def shardRecs (sh : Shard) : List Rec :=
  Rec.shard sh.key sh.lastAt sh.ownerFloor sh.sourceFloors :: sh.entries.map Rec.entry

/-- Each shard record followed by its entries, shard by shard. -/
def shardImage : List Shard → List Rec
  | [] => []
  | sh :: shs => shardRecs sh ++ shardImage shs

/-- `OwnerStream::write_image`. -/
def records (s : Owner) : List Rec :=
  s.sources.map Rec.source ++ shardImage s.shards ++ s.links.map Rec.link ++ s.floors.map Rec.floor

/-- `restore_entry`: the entry joins the retained shard with its key. -/
def attach (e : Entry) : List Shard → List Shard
  | [] => []
  | sh :: rest => if sh.key = e.key then { sh with entries := sh.entries ++ [e] } :: rest else sh :: attach e rest

/-- What one accepted image record adds. -/
def add (s : Owner) : Rec → Owner
  | .source x => { s with sources := s.sources ++ [x] }
  | .shard k a f fs => { s with shards := s.shards ++ [⟨k, a, f, fs, []⟩] }
  | .entry e => { s with shards := attach e s.shards }
  | .link l => { s with links := s.links ++ [l] }
  | .floor r => { s with floors := s.floors ++ [r] }

def lookup (srcs : List Src) (id : Nat) : Option Src := srcs.find? (fun x => x.id == id)

def entriesOf : List Shard → List Entry
  | [] => []
  | sh :: shs => sh.entries ++ entriesOf shs

def sameIssuer (o g : Nat) (l : Link) : Bool := l.owner == o && l.generation == g

/-- `Checkpoints::replicate` against the links restored so far. -/
def linkOk (links : List Link) (l : Link) : Bool :=
  l.changes.all (fun p => p.2 != 0) && (l.seq != 0 || l.changes.isEmpty) &&
    !(links.any (fun y => sameIssuer l.owner l.generation y && y.seq == l.seq)) &&
    (match l.previous with
      | none => true
      | some b =>
        match (links.filter (sameIssuer l.owner l.generation)).getLast? with
        | some y => decide (y.seq = b) && decide (b < l.seq) && !l.changes.isEmpty
        | none => false)

/-- `Checkpoints::record_floor`: the floor is the issuer's first full base. -/
def floorOk (s : Owner) (r : Retired) : Bool :=
  ((s.links.find? (fun y => sameIssuer r.owner r.generation y && y.previous.isNone)).map Link.seq == some r.floor) &&
    !(s.floors.any (fun y => y.owner == r.owner && y.generation == r.generation && decide (r.floor ≤ y.floor)))

/-- The checks of `read_image` for one record. -/
def ok (range : Nat → Bool) (s : Owner) : Rec → Bool
  | .source x =>
    !(s.sources.any (fun y => y.id == x.id)) && decide (x.floor ≤ x.through) && decide (x.floor ≤ x.high) &&
      decide (x.retired ≤ x.high) && !(decide (x.high < x.through) && x.watermark.isSome) &&
      ((x.view == 0) == x.watermark.isNone)
  | .shard k _ f fs =>
    range k && decide (f ≤ s.high) &&
      fs.all (fun p => p.2 != 0 && (match lookup s.sources p.1 with
        | some x => decide (p.2 ≤ x.high)
        | none => false)) &&
      !(s.shards.any (fun sh => sh.key == k))
  | .entry e =>
    match lookup s.sources e.source, s.shards.find? (fun sh => sh.key == e.key) with
    | some x, some sh =>
      e.seq != 0 && decide (e.seq ≤ s.high) && !((entriesOf s.shards).any (fun y => y.seq == e.seq)) &&
        !(decide (e.srcSeq ≤ x.floor) && decide (x.retired < e.srcSeq)) && decide (e.srcSeq ≤ x.high) &&
        !((entriesOf s.shards).any (fun y => y.source == e.source && y.srcSeq == e.srcSeq)) &&
        decide (e.acceptedAt ≤ e.retainedAt) && decide (e.retainedAt ≤ sh.lastAt) && decide (sh.ownerFloor < e.seq) &&
        (match sh.entries.getLast? with
          | some y => decide (y.seq < e.seq) && decide (y.retainedAt ≤ e.retainedAt)
          | none => true)
    | _, _ => false
  | .link l => (!(sameIssuer s.owner s.generation l) || decide (l.seq ≤ s.high)) && linkOk s.links l
  | .floor r => floorOk s r

/-- Every record checked against the state before it. -/
def readAll (range : Nat → Bool) : Owner → List Rec → Option Owner
  | s, [] => some s
  | s, r :: rs => if ok range s r then readAll range (add s r) rs else none

/-- The same records without checks. -/
def build : Owner → List Rec → Owner
  | s, [] => s
  | s, r :: rs => build (add s r) rs

/-- `read_image_head` after `start_image`: nothing restored yet. -/
def blank (owner generation high retired : Nat) (clock : Option Int) : Owner :=
  ⟨owner, generation, high, retired, clock, [], [], [], []⟩

theorem readAll_sound (range : Nat → Bool) : ∀ (rs : List Rec) (s t : Owner), readAll range s rs = some t → t = build s rs
  | [], s, t, h => by
    simp only [readAll, Option.some.injEq] at h
    exact h.symm
  | r :: rs, s, t, h => by
    simp only [readAll] at h
    by_cases c : ok range s r = true
    · rw [if_pos c] at h
      exact readAll_sound range rs (add s r) t h
    · rw [if_neg c] at h
      cases h

theorem build_append : ∀ (a b : List Rec) (s : Owner), build s (a ++ b) = build (build s a) b
  | [], b, s => rfl
  | r :: a, b, s => build_append a b (add s r)

/-! ## Nothing is renumbered, dropped or reset -/

def Distinct : List Nat → Prop
  | [] => True
  | k :: ks => k ∉ ks ∧ Distinct ks

/-- The live shards: one per key (a `BTreeMap`), each holding only entries
recorded under its key. -/
def Keyed (shs : List Shard) : Prop := (∀ sh ∈ shs, ∀ e ∈ sh.entries, e.key = sh.key) ∧ Distinct (shs.map Shard.key)

theorem build_sources : ∀ (xs : List Src) (t : Owner), build t (xs.map Rec.source) = { t with sources := t.sources ++ xs }
  | [], t => by cases t; simp [build]
  | x :: xs, t => by
    show build (add t (Rec.source x)) (xs.map Rec.source) = _
    rw [build_sources xs]
    cases t
    simp [add, List.append_assoc]

theorem build_links : ∀ (xs : List Link) (t : Owner), build t (xs.map Rec.link) = { t with links := t.links ++ xs }
  | [], t => by cases t; simp [build]
  | x :: xs, t => by
    show build (add t (Rec.link x)) (xs.map Rec.link) = _
    rw [build_links xs]
    cases t
    simp [add, List.append_assoc]

theorem build_floors : ∀ (xs : List Retired) (t : Owner), build t (xs.map Rec.floor) = { t with floors := t.floors ++ xs }
  | [], t => by cases t; simp [build]
  | x :: xs, t => by
    show build (add t (Rec.floor x)) (xs.map Rec.floor) = _
    rw [build_floors xs]
    cases t
    simp [add, List.append_assoc]

theorem attach_last (e : Entry) (a : Int) (f : Nat) (fs : List (Nat × Nat)) (acc : List Entry) :
    ∀ (pre : List Shard), (∀ p ∈ pre, p.key ≠ e.key) →
      attach e (pre ++ [⟨e.key, a, f, fs, acc⟩]) = pre ++ [⟨e.key, a, f, fs, acc ++ [e]⟩]
  | [], _ => by simp [attach]
  | p :: pre, h => by
    have hp : p.key ≠ e.key := h p (List.mem_cons_self ..)
    have rest := attach_last e a f fs acc pre (fun q hq => h q (List.mem_cons_of_mem p hq))
    show attach e (p :: (pre ++ [⟨e.key, a, f, fs, acc⟩])) = p :: (pre ++ [⟨e.key, a, f, fs, acc ++ [e]⟩])
    simp only [attach]
    rw [if_neg hp, rest]

theorem build_entries (k : Nat) (a : Int) (f : Nat) (fs : List (Nat × Nat)) (pre : List Shard)
    (fresh : ∀ p ∈ pre, p.key ≠ k) :
    ∀ (es acc : List Entry) (u : Owner), u.shards = pre ++ [⟨k, a, f, fs, acc⟩] → (∀ e ∈ es, e.key = k) →
      build u (es.map Rec.entry) = { u with shards := pre ++ [⟨k, a, f, fs, acc ++ es⟩] }
  | [], acc, u, hu, _ => by
    show u = _
    rw [List.append_nil, ← hu] <;> rfl
  | e :: es, acc, u, hu, hk => by
    have he : e.key = k := hk e (List.mem_cons_self ..)
    have fresh' : ∀ p ∈ pre, p.key ≠ e.key := fun p hp => by rw [he]; exact fresh p hp
    have joined : attach e u.shards = pre ++ [⟨k, a, f, fs, acc ++ [e]⟩] := by
      rw [hu, ← he]
      exact attach_last e a f fs acc pre fresh'
    have step : add u (Rec.entry e) = { u with shards := pre ++ [⟨k, a, f, fs, acc ++ [e]⟩] } := by
      show { u with shards := attach e u.shards } = _
      rw [joined]
    show build (add u (Rec.entry e)) (es.map Rec.entry) = _
    rw [step, build_entries k a f fs pre fresh es (acc ++ [e]) ({ u with shards := pre ++ [⟨k, a, f, fs, acc ++ [e]⟩] } : Owner)
      rfl (fun x hx => hk x (List.mem_cons_of_mem e hx))]
    cases u
    simp [List.append_assoc]

theorem build_shard (sh : Shard) (t : Owner) (keyed : ∀ e ∈ sh.entries, e.key = sh.key)
    (fresh : ∀ p ∈ t.shards, p.key ≠ sh.key) :
    build t (shardRecs sh) = { t with shards := t.shards ++ [sh] } := by
  show build (add t (Rec.shard sh.key sh.lastAt sh.ownerFloor sh.sourceFloors)) (sh.entries.map Rec.entry) = _
  rw [build_entries sh.key sh.lastAt sh.ownerFloor sh.sourceFloors t.shards fresh sh.entries []
    (add t (Rec.shard sh.key sh.lastAt sh.ownerFloor sh.sourceFloors)) rfl keyed]
  cases t
  cases sh
  simp [add]

theorem build_shards : ∀ (shs : List Shard) (t : Owner), (∀ sh ∈ shs, ∀ e ∈ sh.entries, e.key = sh.key) →
    Distinct (shs.map Shard.key) → (∀ sh ∈ shs, ∀ p ∈ t.shards, p.key ≠ sh.key) →
      build t (shardImage shs) = { t with shards := t.shards ++ shs }
  | [], t, _, _, _ => by cases t; simp [build, shardImage]
  | sh :: shs, t, keyed, distinct, fresh => by
    have opening := build_shard sh t (keyed sh (List.mem_cons_self ..)) (fresh sh (List.mem_cons_self ..))
    have dd : sh.key ∉ shs.map Shard.key ∧ Distinct (shs.map Shard.key) := distinct
    have notLater : sh.key ∉ shs.map Shard.key := dd.1
    have fresh' : ∀ s' ∈ shs, ∀ p ∈ t.shards ++ [sh], p.key ≠ s'.key := by
      intro s' hs' p hp
      rcases List.mem_append.mp hp with old | new
      · exact fresh s' (List.mem_cons_of_mem sh hs') p old
      · have hpsh : p = sh := List.mem_singleton.mp new
        intro same
        rw [hpsh] at same
        exact notLater (by rw [same]; exact List.mem_map.mpr ⟨s', hs', rfl⟩)
    show build t (shardRecs sh ++ shardImage shs) = _
    rw [build_append, opening,
      build_shards shs ({ t with shards := t.shards ++ [sh] } : Owner)
        (fun s' hs' => keyed s' (List.mem_cons_of_mem sh hs')) dd.2 fresh']
    cases t
    simp [List.append_assoc]

/-- Reading back the records of a live owner restores it exactly: the same
generation, high water, retirement watermark, clock, sources (readiness,
high waters, retired floors, watermarks), shards with their live floors and
retained entries at their original positions, local and replicated
checkpoint links, and retired checkpoint floors. -/
theorem build_records (s : Owner) (keyed : Keyed s.shards) :
    build (blank s.owner s.generation s.high s.retired s.clock) (records s) = s := by
  have fresh : ∀ sh ∈ s.shards, ∀ p ∈ (blank s.owner s.generation s.high s.retired s.clock).shards, p.key ≠ sh.key := by
    intro _ _ p hp
    simp [blank] at hp
  unfold records
  rw [build_append, build_append, build_append, build_sources,
    build_shards s.shards ({ blank s.owner s.generation s.high s.retired s.clock with
      sources := (blank s.owner s.generation s.high s.retired s.clock).sources ++ s.sources } : Owner)
      keyed.1 keyed.2 fresh,
    build_links, build_floors]
  cases s
  simp [blank]

/-! ## Frames: the image and the active tail -/

inductive Payload where
  | binding (stream owner generation : Nat)
  | head (high retired : Nat) (clock : Option Int)
  | image (r : Rec)
  | endMark
  | tail (op : Nat)
  deriving DecidableEq, Repr

/-- `read_frame`: a complete frame, or a frame cut short at end of file. -/
inductive Frame where
  | whole (p : Payload)
  | torn
  deriving DecidableEq, Repr

def imageRecs (rs : List Rec) : List Frame := rs.map (fun r => Frame.whole (.image r))

/-- The module-level `write_image`: magic, binding, head, records, end marker. -/
def imageFrames (stream : Nat) (s : Owner) : List Frame :=
  .whole (.binding stream s.owner s.generation) :: .whole (.head s.high s.retired s.clock) ::
    (imageRecs (records s) ++ [.whole .endMark])

def tailFrames (ops : List Nat) : List Frame := ops.map (fun op => Frame.whole (.tail op))

/-- The module-level `read_image`: every image frame is `required_frame`. -/
def readBody (range : Nat → Bool) : Owner → List Frame → Option (Owner × List Frame)
  | _, [] => none
  | _, .torn :: _ => none
  | s, .whole .endMark :: rest => some (s, rest)
  | s, .whole (.image r) :: rest => if ok range s r then readBody range (add s r) rest else none
  | _, .whole _ :: _ => none

/-- The tail loop of `open_with_sync`: a torn frame truncates the file there. -/
def replayTail (replay : Owner → Nat → Option Owner) : Owner → List Frame → Option Owner
  | s, [] => some s
  | s, .torn :: _ => some s
  | s, .whole (.tail op) :: rest =>
    match replay s op with
    | some t => replayTail replay t rest
    | none => none
  | _, .whole _ :: _ => none

/-- `open_with_sync`: the binding must name this stream and keeper. -/
def openFile (range : Nat → Bool) (replay : Owner → Nat → Option Owner) (stream owner : Nat) : List Frame → Option Owner
  | .whole (.binding st o g) :: .whole (.head h r c) :: rest =>
    if st = stream ∧ o = owner then
      match readBody range (blank o g h r c) rest with
      | some (s, tail) => replayTail replay s tail
      | none => none
    else none
  | _ => none

def replayAll (replay : Owner → Nat → Option Owner) : Owner → List Nat → Option Owner
  | s, [] => some s
  | s, op :: ops =>
    match replay s op with
    | some t => replayAll replay t ops
    | none => none

theorem open_bound (range : Nat → Bool) (replay : Owner → Nat → Option Owner) (stream owner g h r : Nat)
    (c : Option Int) (rest : List Frame) :
    openFile range replay stream owner (.whole (.binding stream owner g) :: .whole (.head h r c) :: rest) =
      match readBody range (blank owner g h r c) rest with
      | some (s, tail) => replayTail replay s tail
      | none => none := by
  simp [openFile]

theorem readBody_image (range : Nat → Bool) (rest : List Frame) : ∀ (rs : List Rec) (s : Owner),
    readBody range s (imageRecs rs ++ Frame.whole .endMark :: rest) = (readAll range s rs).map (fun t => (t, rest))
  | [], s => by simp [imageRecs, readBody, readAll]
  | r :: rs, s => by
    show readBody range s (Frame.whole (.image r) :: (imageRecs rs ++ Frame.whole .endMark :: rest)) = _
    simp only [readBody, readAll]
    by_cases c : ok range s r = true
    · rw [if_pos c, if_pos c]
      exact readBody_image range rest rs (add s r)
    · rw [if_neg c, if_neg c] <;> rfl

theorem replayTail_ops (replay : Owner → Nat → Option Owner) (after : List Frame)
    (cut : after = [] ∨ ∃ junk, after = Frame.torn :: junk) :
    ∀ (ops : List Nat) (s : Owner), replayTail replay s (tailFrames ops ++ after) = replayAll replay s ops
  | [], s => by
    rcases cut with e | ⟨junk, e⟩
    · subst e
      simp [tailFrames, replayTail, replayAll]
    · subst e
      simp [tailFrames, replayTail, replayAll]
  | op :: ops, s => by
    show replayTail replay s (Frame.whole (.tail op) :: (tailFrames ops ++ after)) = _
    simp only [replayTail, replayAll]
    cases replay s op with
    | none => rfl
    | some t => exact replayTail_ops replay after cut ops t

theorem image_shape (stream : Nat) (s : Owner) (after : List Frame) :
    imageFrames stream s ++ after =
      Frame.whole (.binding stream s.owner s.generation) :: Frame.whole (.head s.high s.retired s.clock) ::
        (imageRecs (records s) ++ Frame.whole .endMark :: after) := by
  simp [imageFrames, List.append_assoc]

/-- A compacted image and the tail appended after it reopen to exactly the
state the live journal reached: the compacted image restores the live owner
(nothing renumbered, no live floor dropped, no retirement watermark or source
high water reset, no checkpoint chain lost) and the tail replays on top of
it, including a tail whose last record was cut short. -/
theorem compact_restores {range : Nat → Bool} {replay : Owner → Nat → Option Owner} {stream : Nat}
    {s t : Owner} {ops : List Nat} {after : List Frame} (keyed : Keyed s.shards)
    (cut : after = [] ∨ ∃ junk, after = Frame.torn :: junk)
    (h : openFile range replay stream s.owner (imageFrames stream s ++ tailFrames ops ++ after) = some t) :
    replayAll replay s ops = some t := by
  rw [List.append_assoc, image_shape, open_bound, readBody_image] at h
  cases hr : readAll range (blank s.owner s.generation s.high s.retired s.clock) (records s) with
  | none =>
    rw [hr] at h
    change (none : Option Owner) = some t at h
    cases h
  | some u =>
    have hu : u = s := (readAll_sound range _ _ u hr).trans (build_records s keyed)
    rw [hr] at h
    change replayTail replay u (tailFrames ops ++ after) = some t at h
    rw [replayTail_ops replay after cut ops u, hu] at h
    exact h

theorem image_alone (stream : Nat) (s : Owner) : imageFrames stream s ++ tailFrames [] ++ [] = imageFrames stream s := by
  simp [tailFrames]

/-- Local and replicated checkpoint chains, live floors, sources and
retirement watermarks survive compaction (the image alone). -/
theorem chains_survive {range : Nat → Bool} {replay : Owner → Nat → Option Owner} {stream : Nat}
    {s t : Owner} (keyed : Keyed s.shards)
    (h : openFile range replay stream s.owner (imageFrames stream s) = some t) :
    t.links = s.links ∧ t.floors = s.floors ∧ t.shards = s.shards ∧ t.sources = s.sources ∧
      t.retired = s.retired ∧ t.high = s.high ∧ t.generation = s.generation ∧ t.clock = s.clock := by
  rw [← image_alone stream s] at h
  have e := compact_restores keyed (Or.inl rfl) h
  simp only [replayAll, Option.some.injEq] at e
  subst e
  exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

/-! ## A torn image is refused; a torn tail is truncated -/

theorem readBody_cut (range : Nat → Bool) (after : List Frame)
    (cut : after = [] ∨ ∃ junk, after = Frame.torn :: junk) :
    ∀ (rs : List Rec) (s : Owner), readBody range s (imageRecs rs ++ after) = none
  | [], s => by
    rcases cut with e | ⟨junk, e⟩
    · subst e
      simp [imageRecs, readBody]
    · subst e
      simp [imageRecs, readBody]
  | r :: rs, s => by
    show readBody range s (Frame.whole (.image r) :: (imageRecs rs ++ after)) = none
    simp only [readBody]
    by_cases c : ok range s r = true
    · rw [if_pos c]
      exact readBody_cut range after cut rs (add s r)
    · rw [if_neg c]

theorem take_image : ∀ (rs : List Rec) (m : Nat), m ≤ rs.length →
    (imageRecs rs ++ [Frame.whole .endMark]).take m = imageRecs (rs.take m)
  | _, 0, _ => by simp [imageRecs]
  | [], m + 1, h => by simp at h
  | r :: rs, m + 1, h => by
    have ih := take_image rs m (by simp at h; omega)
    show (Frame.whole (.image r) :: (imageRecs rs ++ [Frame.whole .endMark])).take (m + 1) =
      Frame.whole (.image r) :: imageRecs (rs.take m)
    rw [List.take_succ_cons, ih]

/-- An image cut anywhere before its end marker, by end of file or by a
torn frame, is refused whatever follows; unlike the active tail it is never
truncated into an accepted shorter image. -/
theorem torn_image_refused (range : Nat → Bool) (replay : Owner → Nat → Option Owner) (stream : Nat) (s : Owner)
    (n : Nat) (short : n < (imageFrames stream s).length) (after : List Frame)
    (cut : after = [] ∨ ∃ junk, after = Frame.torn :: junk) :
    openFile range replay stream s.owner ((imageFrames stream s).take n ++ after) = none := by
  cases n with
  | zero =>
    rcases cut with e | ⟨junk, e⟩ <;> subst e <;> rfl
  | succ n =>
    cases n with
    | zero =>
      rcases cut with e | ⟨junk, e⟩ <;> subst e <;> rfl
    | succ m =>
      have len : (imageFrames stream s).length = (records s).length + 3 := by
        simp only [imageFrames, imageRecs, List.length_cons, List.length_append, List.length_map,
          List.length_nil] <;> omega
      have hm : m ≤ (records s).length := by
        rw [len] at short
        omega
      have shape : (imageFrames stream s).take (m + 2) ++ after =
          Frame.whole (.binding stream s.owner s.generation) :: Frame.whole (.head s.high s.retired s.clock) ::
            (imageRecs ((records s).take m) ++ after) := by
        show (Frame.whole (.binding stream s.owner s.generation) :: Frame.whole (.head s.high s.retired s.clock) ::
          (imageRecs (records s) ++ [Frame.whole .endMark])).take (m + 1 + 1) ++ after = _
        rw [List.take_succ_cons, List.take_succ_cons, take_image (records s) m hm] <;> rfl
      rw [shape, open_bound, readBody_cut range after cut] <;> rfl

/-- The active tail is truncated at an incomplete record. -/
theorem torn_tail_truncated (replay : Owner → Nat → Option Owner) (s : Owner) (ops : List Nat) (junk : List Frame) :
    replayTail replay s (tailFrames ops ++ Frame.torn :: junk) = replayTail replay s (tailFrames ops) := by
  have cutTorn := replayTail_ops replay (Frame.torn :: junk) (Or.inr ⟨junk, rfl⟩) ops s
  have cutEnd := replayTail_ops replay [] (Or.inl rfl) ops s
  rw [List.append_nil] at cutEnd
  rw [cutTorn, cutEnd]

/-! ## Publication leaves a complete old or new image -/

/-- The steps of `format::publish`. -/
inductive Step where
  | create
  | write
  | syncFile
  | relink
  | syncDir
  deriving DecidableEq, Repr

structure Fs where
  written : Bool
  synced : Bool
  renamed : Bool
  dirSynced : Bool
  deriving DecidableEq, Repr

def stepFs (fs : Fs) : Step → Fs
  | .create => fs
  | .write => { fs with written := true }
  | .syncFile => { fs with synced := fs.written }
  | .relink => { fs with renamed := true }
  | .syncDir => { fs with dirSynced := fs.renamed }

def runSteps (steps : List Step) : Fs := steps.foldl stepFs ⟨false, false, false, false⟩

/-- `File::create`, write, `sync_file`, `rename`, `sync_directory`. -/
def publishSteps : List Step := [.create, .write, .syncFile, .relink, .syncDir]

/-- What a crash can leave at `owner.wal`: the old file until the rename is
made durable; after the rename, the new inode with its synced content, or,
if it was not synced, any prefix of it, possibly ending in a torn frame. -/
def survives (fs : Fs) (old new v : List Frame) : Prop :=
  (fs.dirSynced = false ∧ v = old) ∨ (fs.renamed = true ∧ fs.synced = true ∧ v = new) ∨
    (fs.renamed = true ∧ fs.synced = false ∧ ∃ n, v = new.take n ∨ v = new.take n ++ [Frame.torn])

/-- A crash at any point of `publish` leaves the complete old file or the
complete new image, never a prefix of the new one. -/
theorem publish_is_atomic (old new v : List Frame) (k : Nat) (hk : k ≤ publishSteps.length)
    (h : survives (runSteps (publishSteps.take k)) old new v) : v = old ∨ v = new := by
  match k, hk, h with
  | 0, _, h =>
    have e : runSteps (publishSteps.take 0) = ⟨false, false, false, false⟩ := rfl
    rw [e] at h
    simp [survives] at h
    exact Or.inl h
  | 1, _, h =>
    have e : runSteps (publishSteps.take 1) = ⟨false, false, false, false⟩ := rfl
    rw [e] at h
    simp [survives] at h
    exact Or.inl h
  | 2, _, h =>
    have e : runSteps (publishSteps.take 2) = ⟨true, false, false, false⟩ := rfl
    rw [e] at h
    simp [survives] at h
    exact Or.inl h
  | 3, _, h =>
    have e : runSteps (publishSteps.take 3) = ⟨true, true, false, false⟩ := rfl
    rw [e] at h
    simp [survives] at h
    exact Or.inl h
  | 4, _, h =>
    have e : runSteps (publishSteps.take 4) = ⟨true, true, true, false⟩ := rfl
    rw [e] at h
    simp [survives] at h
    exact h
  | 5, _, h =>
    have e : runSteps (publishSteps.take 5) = ⟨true, true, true, true⟩ := rfl
    rw [e] at h
    simp [survives] at h
    exact Or.inr h
  | j + 6, hk, _ =>
    have five : publishSteps.length = 5 := rfl
    exact absurd hk (by omega)

/-! ## A failed publication fences the old descriptor -/

structure Handle where
  failed : Bool
  desc : Nat
  deriving DecidableEq, Repr

/-- `OwnerJournal::compact`: a new descriptor, or the failure latch. -/
def compact (h : Handle) : Option Nat → Handle
  | some d => { h with desc := d }
  | none => { h with failed := true }

/-- Every mutation, `record_checkpoint_floor` included, runs `writable`
before `persist` appends a framed record to the current descriptor; `log`
lists (descriptor, record). -/
def mutate (h : Handle) (log : List (Nat × Nat)) (r : Nat) : Option (List (Nat × Nat)) :=
  if h.failed then none else some (log ++ [(h.desc, r)])

/-- `OwnerJournal::page` answers `Busy` on a failed handle. -/
def readable (h : Handle) : Bool := !h.failed

theorem failed_compaction_fences (h : Handle) (log : List (Nat × Nat)) (r : Nat) :
    mutate (compact h none) log r = none ∧ readable (compact h none) = false := by
  simp [mutate, compact, readable]

theorem compacted_appends_to_replacement (h : Handle) (d : Nat) (log : List (Nat × Nat)) (r : Nat)
    (live : h.failed = false) :
    mutate (compact h (some d)) log r = some (log ++ [(d, r)]) := by
  simp [mutate, compact, live]

/-! ## The next local delta keeps its marks and cadence -/

def overlay (v : Nat → Option Nat) (changes : List (Nat × Nat)) : Nat → Option Nat := fun i =>
  match changes.find? (fun p => p.1 == i) with
  | some p => some p.2
  | none => v i

/-- `Checkpoints::at` on the latest local link: the vector its chain decodes to. -/
def chainVector (links : List Link) : Nat → Option Nat :=
  links.foldl (fun v l => if l.previous.isNone then overlay (fun _ => none) l.changes else overlay v l.changes)
    (fun _ => none)

def localLinks (s : Owner) : List Link := s.links.filter (sameIssuer s.owner s.generation)

/-- `finish_image` and `restore_clock_and_changes`: the marked sources whose
high water differs from the latest local checkpoint's vector. -/
def changedOf (s : Owner) : List (Nat × Nat) :=
  s.sources.filterMap (fun x =>
    if x.marked && chainVector (localLinks s) x.id != some x.high then some (x.id, x.high) else none)

def marksOf (s : Owner) : List (Nat × Nat) := s.sources.filterMap (fun x => if x.marked then some (x.id, x.high) else none)

/-- `Checkpoints::record`: a full checkpoint carries every mark, a delta the
changed sources. -/
def nextChanges (s : Owner) (changed : List (Nat × Nat)) (full : Bool) : List (Nat × Nat) :=
  if full then marksOf s else changed

def latestLocal (s : Owner) : Nat := ((localLinks s).getLast?.map Link.seq).getD 0

def MIN : Int := -(2 ^ 63)

/-- `Checkpoints::next_record_at` (`ENTRIES_PER_CHECKPOINT` and
`CHECKPOINT_INTERVAL_US`). -/
def nextRecordAt (s : Owner) : Option Int :=
  if latestLocal s < s.high then
    if 256 ≤ s.high - latestLocal s then some MIN else some ((s.clock.map (· + 1000000)).getD MIN)
  else none

/-- After compaction and reopen, the next local checkpoint carries the same
changes (full or delta) and falls due at the same time as in the live
journal, whose `changed` map is the marked sources that moved since the
latest local checkpoint (`Marks` below shows `note` and `record` keep that
invariant). The full/delta choice is any function of the restored state. -/
theorem next_delta_survives {range : Nat → Bool} {replay : Owner → Nat → Option Owner} {stream : Nat}
    {s t : Owner} {changed : List (Nat × Nat)} (keyed : Keyed s.shards) (live : changed = changedOf s)
    (depthFull : Owner → Bool)
    (h : openFile range replay stream s.owner (imageFrames stream s) = some t) :
    nextChanges t (changedOf t) (depthFull t) = nextChanges s changed (depthFull s) ∧
      nextRecordAt t = nextRecordAt s := by
  rw [← image_alone stream s] at h
  have e := compact_restores keyed (Or.inl rfl) h
  simp only [replayAll, Option.some.injEq] at e
  subst e
  rw [live]
  exact ⟨rfl, rfl⟩

namespace Marks

/-! The live `changed` map, pointwise. `note` sets a source's new high water,
strictly above its old one, and the source is marked afterwards (every
`Checkpoints::note` call in `OwnerStream::{mark,begin_backfill,ingest}`
passes the source's new high water). `record` overlays `changed` on the
vector (delta) or replaces the vector by every mark (full) and clears
`changed`. The invariant that `restore_clock_and_changes` recomputes holds
after every step. -/

structure Live where
  high : Nat → Nat
  marked : Nat → Bool
  vec : Nat → Option Nat
  changed : Nat → Option Nat

def Inv (l : Live) : Prop :=
  (∀ i, l.changed i = if l.marked i = true ∧ l.vec i ≠ some (l.high i) then some (l.high i) else none) ∧
    (∀ i g, l.vec i = some g → g ≤ l.high i)

def pick (c v : Option Nat) : Option Nat :=
  match c with
  | some h => some h
  | none => v

def note (l : Live) (i h : Nat) : Live :=
  { l with
    high := fun j => if j = i then h else l.high j
    marked := fun j => if j = i then true else l.marked j
    changed := fun j => if j = i then some h else l.changed j }

def recordDelta (l : Live) : Live :=
  { l with vec := fun j => pick (l.changed j) (l.vec j), changed := fun _ => none }

def recordFull (l : Live) : Live :=
  { l with vec := fun j => if l.marked j = true then some (l.high j) else none, changed := fun _ => none }

theorem note_keeps (l : Live) (i h : Nat) (inv : Inv l) (up : l.high i < h) : Inv (note l i h) := by
  refine ⟨fun j => ?_, fun j g hj => ?_⟩
  · by_cases e : j = i
    · have ne : l.vec i ≠ some h := by
        intro hv
        have := inv.2 i h hv
        omega
      simp [note, e, ne]
    · simp only [note, if_neg e]
      exact inv.1 j
  · have hv : l.vec j = some g := hj
    have le := inv.2 j g hv
    show g ≤ (if j = i then h else l.high j)
    by_cases e : j = i
    · rw [if_pos e]
      rw [e] at le
      omega
    · rw [if_neg e]
      exact le

theorem delta_keeps (l : Live) (inv : Inv l) : Inv (recordDelta l) := by
  refine ⟨fun j => ?_, fun j g hj => ?_⟩
  · show (none : Option Nat) =
      if l.marked j = true ∧ pick (l.changed j) (l.vec j) ≠ some (l.high j) then some (l.high j) else none
    have c := inv.1 j
    by_cases m : l.marked j = true ∧ l.vec j ≠ some (l.high j)
    · rw [if_pos m] at c
      rw [c]
      have settled : ¬ (l.marked j = true ∧ pick (some (l.high j)) (l.vec j) ≠ some (l.high j)) :=
        fun k => k.2 rfl
      rw [if_neg settled]
    · rw [if_neg m] at c
      rw [c]
      have settled : ¬ (l.marked j = true ∧ pick none (l.vec j) ≠ some (l.high j)) :=
        fun k => m ⟨k.1, k.2⟩
      rw [if_neg settled]
  · have hv : pick (l.changed j) (l.vec j) = some g := hj
    show g ≤ l.high j
    have c := inv.1 j
    cases hc : l.changed j with
    | some h =>
      rw [hc] at hv c
      have hv' : some h = some g := hv
      have hg : h = g := Option.some.inj hv'
      by_cases m : l.marked j = true ∧ l.vec j ≠ some (l.high j)
      · rw [if_pos m] at c
        have hh : h = l.high j := Option.some.inj c
        omega
      · rw [if_neg m] at c
        cases c
    | none =>
      rw [hc] at hv
      exact inv.2 j g hv

theorem full_keeps (l : Live) : Inv (recordFull l) := by
  refine ⟨fun j => ?_, fun j g hj => ?_⟩
  · show (none : Option Nat) =
      if l.marked j = true ∧ (if l.marked j = true then some (l.high j) else none) ≠ some (l.high j)
      then some (l.high j) else none
    by_cases m : l.marked j = true
    · simp [m]
    · simp [m]
  · have hv : (if l.marked j = true then some (l.high j) else none) = some g := hj
    show g ≤ l.high j
    by_cases m : l.marked j = true
    · rw [if_pos m] at hv
      have hh : l.high j = g := Option.some.inj hv
      omega
    · rw [if_neg m] at hv
      cases hv

end Marks

/-! ## Mutation controls -/

section Controls

def src1 : Src := ⟨1, 0, 0, 2, 0, some 5, 1⟩
def e2 : Entry := ⟨2, 7, 1, 2, 0, 0⟩
def shard7 : Shard := ⟨7, 0, 0, [(1, 1)], [e2]⟩
def base : Link := ⟨2, 9, 0, none, [], 0⟩
def peer : Link := ⟨3, 4, 5, none, [(1, 2)], 0⟩
def live : Owner := ⟨2, 9, 2, 1, some 3, [src1], [shard7], [base, peer], [⟨3, 4, 5⟩]⟩

def anyRange : Nat → Bool := fun _ => true
def noReplay : Owner → Nat → Option Owner := fun s _ => some s

/-- The faithful image opens back to the live owner. -/
theorem control_roundtrip : openFile anyRange noReplay 0 2 (imageFrames 0 live) = some live := by
  decide

/-- Renumber retained positions. -/
def renumber (s : Owner) : Owner :=
  { s with shards := s.shards.map (fun sh => { sh with entries := sh.entries.map (fun e => { e with seq := e.seq + 1 }) }) }

/-- Drop a live floor. -/
def dropFloor (s : Owner) : Owner :=
  { s with shards := s.shards.map (fun sh => { sh with ownerFloor := 0, sourceFloors := [] }) }

/-- Reset the retired floor. -/
def resetRetired (s : Owner) : Owner := { s with retired := 0 }

/-- Reset a source high water. -/
def resetHigh (s : Owner) : Owner := { s with sources := s.sources.map (fun x => { x with high := x.floor }) }

/-- Lose a replicated checkpoint. -/
def loseReplica (s : Owner) : Owner := { s with links := localLinks s }

/-- Each mutated image fails `compact_restores`: it reopens to something
other than the live owner (refused, or a different state). -/
theorem control_mutated_images :
    openFile anyRange noReplay 0 2 (imageFrames 0 (renumber live)) ≠ some live ∧
      openFile anyRange noReplay 0 2 (imageFrames 0 (dropFloor live)) ≠ some live ∧
      openFile anyRange noReplay 0 2 (imageFrames 0 (resetRetired live)) ≠ some live ∧
      openFile anyRange noReplay 0 2 (imageFrames 0 (resetHigh live)) ≠ some live ∧
      openFile anyRange noReplay 0 2 (imageFrames 0 (loseReplica live)) ≠ some live := by
  decide

/-- Replay a truncated snapshot: treat end of file or a torn frame as the end marker. -/
def readBodyLoose (range : Nat → Bool) : Owner → List Frame → Option (Owner × List Frame)
  | s, [] => some (s, [])
  | s, .torn :: _ => some (s, [])
  | s, .whole .endMark :: rest => some (s, rest)
  | s, .whole (.image r) :: rest => if ok range s r then readBodyLoose range (add s r) rest else none
  | _, .whole _ :: _ => none

theorem control_truncated_snapshot :
    readBody anyRange (blank 2 9 2 1 (some 3)) (imageRecs ((records live).take 2)) = none ∧
      readBodyLoose anyRange (blank 2 9 2 1 (some 3)) (imageRecs ((records live).take 2)) =
        some (build (blank 2 9 2 1 (some 3)) ((records live).take 2), []) ∧
      build (blank 2 9 2 1 (some 3)) ((records live).take 2) ≠ live := by
  decide

/-- Append through the old descriptor after a failed rename or directory sync. -/
def compactUnfenced (h : Handle) : Option Nat → Handle
  | some d => { h with desc := d }
  | none => h

theorem control_old_descriptor :
    mutate (compact ⟨false, 1⟩ none) [] 5 = none ∧ mutate (compactUnfenced ⟨false, 1⟩ none) [] 5 = some [(1, 5)] := by
  decide

/-- Rename before syncing the new image: a crash can expose a torn prefix,
which is neither the old file nor the new image. -/
def earlySteps : List Step := [.create, .write, .relink, .syncFile, .syncDir]

theorem control_rename_before_sync :
    survives (runSteps (earlySteps.take 3)) [Frame.whole .endMark] [Frame.whole (.tail 1), Frame.whole (.tail 2)]
        [Frame.whole (.tail 1), Frame.torn] ∧
      [Frame.whole (.tail 1), Frame.torn] ≠ [Frame.whole .endMark] ∧
      [Frame.whole (.tail 1), Frame.torn] ≠ [Frame.whole (.tail 1), Frame.whole (.tail 2)] :=
  ⟨Or.inr (Or.inr ⟨rfl, rfl, 1, Or.inr rfl⟩), by decide, by decide⟩

/-- Forget the changed marks on reopen: the next delta omits a moved source. -/
theorem control_forget_marks :
    changedOf live = [(1, 2)] ∧ nextChanges live [] false ≠ nextChanges live (changedOf live) false := by
  decide

end Controls

end Logkeeper.Feed.OwnerCompact
