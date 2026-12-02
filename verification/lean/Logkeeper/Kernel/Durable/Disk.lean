import Logkeeper.Kernel.Durable.Gate

namespace Logkeeper.Kernel.Durable.Disk

set_option warningAsError true

/-- The durable engine needs only a request interpreter and a distinguished lost image.
    Activity, the reply queue and kept shares live outside `Image`. -/
structure Interpreter (Image Request Reply : Type) where
  step : Image → Request → Image × Reply
  gone : Image
  isGone : Image → Bool
  gone_iff : ∀ i, isGone i = true ↔ i = gone
  goneReply : Request → Reply

def Interpreter.decide (m : Interpreter Image Request Reply) (i : Image) (request : Request) :
    Image × Reply :=
  if m.isGone i then (i, m.goneReply request) else m.step i request

inductive Mutation (Request : Type) where
  | request (request : Request)
  | lose
  deriving Repr, DecidableEq

abbrev Row (Stream Request : Type) := Stream × Mutation Request

def applyLife (m : Interpreter Image Request Reply) (i : Image) : Mutation Request → Image
  | .request r => (m.decide i r).1
  | .lose => m.gone

@[simp] theorem applyLife_gone (m : Interpreter Image Request Reply) (op : Mutation Request) :
    applyLife m m.gone op = m.gone := by
  cases op <;> simp [applyLife, Interpreter.decide, (m.gone_iff _).2 rfl]

variable {Stream : Type}

def applyRow [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (stream : Stream) (i : Image) (row : Row Stream Request) : Image :=
  if row.1 = stream then applyLife m i row.2 else i

def replay [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (stream : Stream) (initial : Image) (rows : List (Row Stream Request)) : Image :=
  rows.foldl (applyRow m stream) initial

theorem replay_append [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (stream : Stream) (initial : Image) (a b : List (Row Stream Request)) :
    replay m stream initial (a ++ b) = replay m stream (replay m stream initial a) b := by
  simp [replay, List.foldl_append]

@[simp] theorem replay_gone [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (stream : Stream) (rows : List (Row Stream Request)) :
    replay m stream m.gone rows = m.gone := by
  induction rows with
  | nil => rfl
  | cons row rest ih => simpa [replay, applyRow] using ih

/-- The logical journal retains absolute row positions across checkpoint rotation. A
    checkpoint representation only needs the snapshot and the suffix at that boundary. -/
structure Journal (Stream Image Request : Type) where
  base : Stream → Image
  log : List (Row Stream Request)

def Journal.append (d : Journal Stream Image Request) (rows : List (Row Stream Request)) :
    Journal Stream Image Request := { d with log := d.log ++ rows }

def image [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (ending : Nat) (stream : Stream) : Image :=
  replay m stream (d.base stream) (d.log.take ending)

/-- Recovery truncates the ignored suffix. The successful boot's chosen end becomes
    the baseline for the next process. -/
def Journal.recover (d : Journal Stream Image Request) (ending : Nat) :
    Journal Stream Image Request := { d with log := d.log.take ending }

inductive CrashEnd (s : Gate.State Receipt) (ending : Nat) : Prop where
  | published : ending = s.published → CrashEnd s ending
  | renamed : s.pending = some ending → CrashEnd s ending

theorem CrashEnd.published_le {s : Gate.State Receipt} {ending : Nat}
    (good : Gate.Ordered s) (choice : CrashEnd s ending) : s.published ≤ ending := by
  cases choice with
  | published h => simp [h]
  | renamed h => simpa [h] using good.published

theorem CrashEnd.le_synced {s : Gate.State Receipt} {ending : Nat}
    (good : Gate.Ordered s) (choice : CrashEnd s ending) : ending ≤ s.synced := by
  cases choice with
  | published h => exact h ▸ Nat.le_trans good.published good.pending
  | renamed h => simpa [h] using good.pending

/-- The successful checks performed by the storage shell. A successful file and
    directory sync protect the old end. S3 admits the renamed end as another possible
    observation. S4 makes a damaged header or marker fail its check. S5 gives no bound
    on the content of a failed write's unconfirmed suffix. -/
structure StoragePremise (s : Gate.State Receipt) (written : List RowType)
    (surviving : List RowType) (marker : Nat) (markerChecked : Bool) where
  syncKeeps : markerChecked = true → marker ≤ s.synced →
    surviving.take marker = written.take marker
  dirKeeps : markerChecked = true → s.pending = none → marker = s.published
  renameAtomic : markerChecked = true → CrashEnd s marker
  crcDetects : markerChecked = true → marker ≤ surviving.length

/-- DU5. An intact boot uses exactly the confirmed prefix, and covers every prior
    release at this published frontier. The rest of the physical file is unconstrained. -/
theorem recovery_is_published_prefix {s : Gate.State Receipt} {written surviving : List RowType}
    {marker : Nat} {checked : Bool} (store : StoragePremise s written surviving marker checked)
    (ok : checked = true) (order : Gate.Ordered s) {released : Nat} (covered : released ≤ s.published) :
    surviving.take marker = written.take marker ∧ released ≤ marker ∧ marker ≤ surviving.length := by
  have choice := store.renameAtomic ok
  exact ⟨store.syncKeeps ok (choice.le_synced order),
    Nat.le_trans covered (choice.published_le order), store.crcDetects ok⟩

@[simp] theorem recover_image [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (ending : Nat) (stream : Stream) :
    image m (d.recover ending) ending stream = image m d ending stream := by
  simp [Journal.recover, image, List.take_take]

theorem image_append_of_le [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (rows : List (Row Stream Request))
    {ending : Nat} (covered : ending ≤ d.log.length) (stream : Stream) :
    image m (d.append rows) ending stream = image m d ending stream := by
  simp [image, Journal.append, List.take_append_of_le_length covered]

theorem image_append_full [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (rows : List (Row Stream Request)) (stream : Stream) :
    image m (d.append rows) (d.log.length + rows.length) stream =
      replay m stream (image m d d.log.length stream) rows := by
  have full : (d.log ++ rows).take (d.log.length + rows.length) = d.log ++ rows :=
    List.take_of_length_le (by simp)
  simp [image, Journal.append, full, replay_append]

/-- DU11. A loss decision changes the image for only its own stream. -/
theorem lose_other_stream [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) {lost stream : Stream} (other : stream ≠ lost) :
    image m (d.append [(lost, .lose)]) (d.log.length + 1) stream = image m d d.log.length stream := by
  rw [← show [(lost, (Mutation.lose : Mutation Request))].length = 1 from rfl, image_append_full]
  simp [replay, applyRow, Ne.symm other]

theorem lose_stream [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (stream : Stream) :
    image m (d.append [(stream, .lose)]) (d.log.length + 1) stream = m.gone := by
  rw [← show [(stream, (Mutation.lose : Mutation Request))].length = 1 from rfl, image_append_full]
  simp [replay, applyRow, applyLife]

theorem replay_losses [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (stream : Stream) (initial : Image) (lost : List Stream) :
    replay m stream initial (lost.map fun other => (other, .lose)) =
      if stream ∈ lost then m.gone else initial := by
  induction lost generalizing initial with
  | nil => simp [replay]
  | cons other rest ih =>
    change replay m stream (applyRow m stream initial (other, .lose)) _ = _
    by_cases same : other = stream
    · subst other
      simp [applyRow, applyLife]
    · simp [applyRow, same, Ne.symm same, ih]

/-- S5 gives no constraint on the failed sync's suffix. Its prefix is still
    protected by past successful syncs, unless integrity checks refuse boot. -/
def FailedSyncObservation (written surviving : List RowType) (published : Nat) : Prop :=
  surviving.take published = written.take published

theorem failed_suffix_unconstrained (written suffix : List RowType) {published : Nat}
    (fits : published ≤ written.length) :
    FailedSyncObservation written (written.take published ++ suffix) published := by
  unfold FailedSyncObservation
  rw [List.take_append_of_le_length (by simp [List.length_take, fits]), List.take_take]
  simp

/-- A published prefix is the simulation boundary, including across restart or
    physical checkpoint replacement. -/
def Extends (before after : Journal Stream Image Request) (old new : Nat) : Prop :=
  before.base = after.base ∧ before.log.take old <+: after.log.take new

theorem Extends.trans {a b c : Journal Stream Image Request} {old mid new : Nat}
    (first : Extends a b old mid) (second : Extends b c mid new) : Extends a c old new :=
  ⟨first.1.trans second.1, first.2.trans second.2⟩

theorem Extends.refl (d : Journal Stream Image Request) (ending : Nat) : Extends d d ending ending :=
  ⟨rfl, List.prefix_rfl⟩

/-- DU6. The surviving stream has exactly the released image followed by the
    intervening operations. A stream whose damage was detected reaches `Gone`. -/
theorem released_replies_survive [DecidableEq Stream] (m : Interpreter Image Request Reply)
    {before after : Journal Stream Image Request} {cover ending : Nat} (stream : Stream)
    (history : Extends before after cover ending) :
    image m after ending stream = m.gone ∨
      ∃ suffix, after.log.take ending = before.log.take cover ++ suffix ∧
        image m after ending stream = replay m stream (image m before cover stream) suffix := by
  obtain ⟨base, suffix, log⟩ := history
  exact Or.inr ⟨suffix, log.symm, by simp [image, ← log, replay_append, base]⟩

/-- DU12. Once loss is part of the observable image, no suffix can restore the
    identity, and a request naming it cannot produce a vote or an acceptance. -/
theorem gone_absorbing [DecidableEq Stream] (m : Interpreter Image Request Reply)
    {before after : Journal Stream Image Request} {cover ending : Nat} (stream : Stream)
    (history : Extends before after cover ending) (gone : image m before cover stream = m.gone) :
    image m after ending stream = m.gone := by
  rcases released_replies_survive m stream history with loss | ⟨suffix, _, replayed⟩
  · exact loss
  · simp [replayed, gone]

theorem gone_silent (m : Interpreter Image Request Reply) {i : Image} (r : Request)
    (gone : i = m.gone) : m.decide i r = (m.gone, m.goneReply r) := by
  simp [Interpreter.decide, gone, (m.gone_iff _).2 rfl]

/-- Only persisted images enter the checkpoint row. There is no field for activity,
    held replies, or cached shares. The row representation is before byte encoding. -/
structure SnapshotRow (Image : Type) where
  durable : Image

def snapshot (i : Image) : SnapshotRow Image := ⟨i⟩
def load (row : SnapshotRow Image) : Image := row.durable

@[simp] theorem load_snapshot (i : Image) : load (snapshot i) = i := rfl

/-- DU15. At an entry boundary the old baseline plus the full prefix and the new
    snapshot plus its suffix have exactly the same per-stream image. -/
theorem checkpoint_transparent [DecidableEq Stream] (m : Interpreter Image Request Reply)
    (d : Journal Stream Image Request) (boundary ending : Nat) (atBoundary : boundary ≤ ending)
    (stream : Stream) :
    replay m stream (load (snapshot (image m d boundary stream)))
      ((d.log.take ending).drop boundary) = image m d ending stream := by
  rw [load_snapshot, image, ← replay_append]
  congr 1
  have split := List.take_append_drop boundary (d.log.take ending)
  simpa [List.take_take, Nat.min_eq_left atBoundary] using split

end Logkeeper.Kernel.Durable.Disk
