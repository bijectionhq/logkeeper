import Logkeeper.StreamWAL
import Logkeeper.Kernel.Durable.Engine

namespace Logkeeper.Kernel.Durable.Replay

set_option warningAsError true

/-- DU10. An intact route header localizes a bad body checksum. The classifier
    otherwise returns an intact frame or marker, or refuses the published range. -/
theorem classify_lost_iff_header_ok_body_bad {S I : Type} (inBounds atStart : Bool)
    (header : StreamWAL.CheckedHeader S) (body : StreamWAL.BodyCheck I) (stream : S) :
    StreamWAL.classifyPublished inBounds atStart header body = .lost stream ↔
    inBounds = true ∧ header = .entry stream ∧ body = .badCrc :=
  StreamWAL.classify_lost_iff_header_ok_body_bad inBounds atStart header body stream


open StreamWAL (Frame frameStream isLost lostIn keeps quarantine scan update PublishEvent PublicationReached)

variable {S I : Type} [DecidableEq S]

inductive StreamScan (I : Type) where
  | openStream (unfinished : Bool) (entriesRev : List I)
  | malformed
  | gone
  deriving Repr, DecidableEq

private def stepNamed (state : StreamScan I) : Frame S I → StreamScan I
  | .lost _ => .gone
  | frame =>
    match state with
    | .gone => .gone
    | .malformed => .malformed
    | .openStream pending entries =>
      match frame with
      | .start _ => if pending then .malformed else .openStream true entries
      | .middle _ => if pending then state else .malformed
      | .finish entry => if pending then .openStream false (entry.2 :: entries) else .malformed
      | .whole entry => if pending then .malformed else .openStream false (entry.2 :: entries)
      | .torn | .damaged => .malformed
      | .lost _ => .gone

private def scanOne (stream : S) (state : StreamScan I) (frame : Frame S I) : StreamScan I :=
  if frameStream frame = some stream then stepNamed state frame else state

private def badBoundary : Frame S I → Bool
  | .torn | .damaged => true
  | _ => false

private def lostOwner : Frame S I → Option S
  | .lost stream => some stream
  | _ => none

structure SegmentScan (S I : Type) where
  refused : Bool
  streams : S → StreamScan I
  named : List S
  losses : List S

private def route (acc : SegmentScan S I) (frame : Frame S I) : SegmentScan S I :=
  ⟨acc.refused || badBoundary frame, fun stream => scanOne stream (acc.streams stream) frame,
    (frameStream frame).toList ++ acc.named, (lostOwner frame).toList ++ acc.losses⟩

/-- The scan walks the published frames once. A failed data checksum poisons its
    own stream's accumulated image. An untrustworthy boundary poisons the segment. -/
def singlePass (frames : List (Frame S I)) (pending : S → Bool) : SegmentScan S I :=
  frames.foldl route ⟨false, (fun stream => .openStream (pending stream) []), [], []⟩

private theorem fold_route_refused (frames : List (Frame S I)) (acc : SegmentScan S I) :
    (frames.foldl route acc).refused = (acc.refused || frames.any badBoundary) := by
  induction frames generalizing acc with
  | nil => simp
  | cons frame tail ih => simp [route, ih, Bool.or_assoc]

theorem single_pass_refuses_bad_boundary (frames : List (Frame S I)) (pending : S → Bool) :
    (singlePass frames pending).refused = frames.any badBoundary := by
  simp [singlePass, fold_route_refused]

private theorem fold_route_at (frames : List (Frame S I)) (acc : SegmentScan S I) (stream : S) :
    (frames.foldl route acc).streams stream = frames.foldl (scanOne stream) (acc.streams stream) := by
  induction frames generalizing acc with
  | nil => rfl
  | cons frame tail ih => simp only [List.foldl_cons, ih, route]

private theorem scan_filter (f : Frame S I → Bool) (frames : List (Frame S I))
    (stream : S) (state : StreamScan I)
    (omitted : ∀ frame ∈ frames, f frame = false → frameStream frame ≠ some stream) :
    frames.foldl (scanOne stream) state = (frames.filter f).foldl (scanOne stream) state := by
  induction frames generalizing state with
  | nil => rfl
  | cons frame tail ih =>
    have rest : ∀ row ∈ tail, f row = false → frameStream row ≠ some stream :=
      fun row member => omitted row (List.mem_cons_of_mem _ member)
    by_cases kept : f frame = true
    · simpa only [List.foldl_cons, List.filter_cons, kept, ite_true] using ih (scanOne stream state frame) rest
    · have rejected : f frame = false := Bool.eq_false_iff.mpr kept
      have unrelated := omitted frame (List.mem_cons_self) rejected
      simp [scanOne, unrelated, rejected, ← ih state rest]

/-- DU14. For a stream with a trustworthy route, single-pass recovery has
    exactly the fragment state and entries of scanning after filtering out all
    damaged streams. -/
theorem single_pass_eq_filter_then_scan (frames : List (Frame S I)) (pending : S → Bool)
    (stream : S) (intact : lostIn frames stream = false) :
    (singlePass frames pending).streams stream =
      (quarantine frames).foldl (scanOne stream) (.openStream (pending stream) []) := by
  rw [singlePass, fold_route_at]
  apply scan_filter
  intro frame _ omitted named
  simp [keeps, named, intact] at omitted

/-- The order of completed records for a stream in the segment. -/
def entriesFor (stream : S) (entries : List (S × I)) : List I :=
  entries.filterMap fun row => if row.1 = stream then some row.2 else none

private theorem scan_sound_for (frames : List (Frame S I)) (pending : S → Bool)
    (stream : S) (seen : List I) {entries : List (S × I)} {remaining : S → Bool}
    (ok : scan false pending frames = some (entries, remaining)) :
    frames.foldl (scanOne stream) (.openStream (pending stream) seen) =
      .openStream (remaining stream) ((entriesFor stream entries).reverse ++ seen) := by
  induction frames generalizing pending entries remaining seen with
  | nil =>
    simp only [scan, Option.some.injEq, Prod.mk.injEq] at ok
    obtain ⟨rfl, rfl⟩ := ok
    rfl
  | cons frame tail ih =>
    cases frame with
    | torn => simp [scan] at ok
    | damaged => simp [scan] at ok
    | lost => simp [scan] at ok
    | start owner =>
      cases openOwner : pending owner with
      | true => simp [scan, openOwner] at ok
      | false =>
        have readTail : scan false (update pending owner true) tail = some (entries, remaining) := by
          simpa [scan, openOwner] using ok
        have routeStart : scanOne stream (.openStream (pending stream) seen) (.start owner) =
            .openStream (update pending owner true stream) seen := by
          by_cases same : owner = stream
          · subst owner; simp [scanOne, stepNamed, frameStream, openOwner, update]
          · simp [scanOne, frameStream, same, update, Ne.symm same]
        simpa only [List.foldl_cons, routeStart] using ih _ _ readTail
    | middle owner =>
      cases openOwner : pending owner with
      | false => simp [scan, openOwner] at ok
      | true =>
        have readTail : scan false pending tail = some (entries, remaining) := by
          simpa [scan, openOwner] using ok
        have routeMiddle : scanOne stream (.openStream (pending stream) seen) (.middle owner) =
            .openStream (pending stream) seen := by
          by_cases same : owner = stream
          · subst owner; simp [scanOne, stepNamed, frameStream, openOwner]
          · simp [scanOne, frameStream, same]
        simpa only [List.foldl_cons, routeMiddle] using ih _ _ readTail
    | finish row =>
      obtain ⟨owner, payload⟩ := row
      cases openOwner : pending owner with
      | false => simp [scan, openOwner] at ok
      | true =>
        cases readTail : scan false (update pending owner false) tail with
        | none => simp [scan, openOwner, readTail] at ok
        | some rest =>
          cases rest with
          | mk previous after =>
            simp only [scan, openOwner, ite_true, readTail, Option.map_some, Option.some.injEq,
              Prod.mk.injEq] at ok
            obtain ⟨rfl, rfl⟩ := ok
            by_cases same : owner = stream
            · subst owner
              simpa [scanOne, frameStream, stepNamed, openOwner, update, entriesFor, List.append_assoc]
                using ih (update pending stream false) (payload :: seen) readTail
            · simpa [scanOne, frameStream, update, same, Ne.symm same, entriesFor]
                using ih (update pending owner false) seen readTail
    | whole row =>
      obtain ⟨owner, payload⟩ := row
      cases openOwner : pending owner with
      | true => simp [scan, openOwner] at ok
      | false =>
        cases readTail : scan false pending tail with
        | none => simp [scan, openOwner, readTail] at ok
        | some rest =>
          cases rest with
          | mk previous after =>
            simp [scan, openOwner, readTail] at ok
            obtain ⟨rfl, rfl⟩ := ok
            by_cases same : owner = stream
            · subst owner
              simpa [scanOne, frameStream, stepNamed, openOwner, entriesFor, List.append_assoc]
                using ih pending (payload :: seen) readTail
            · simpa [scanOne, frameStream, same, entriesFor] using ih pending seen readTail

/-- DU14 in terms of the byte-model scanner. On each intact stream, the
    completed entries and continuation state agree with `scan ∘ quarantine`. -/
theorem single_pass_eq_quarantine_scan (frames : List (Frame S I)) (pending : S → Bool)
    (stream : S) (intact : lostIn frames stream = false)
    {entries : List (S × I)} {remaining : S → Bool}
    (accepted : scan false pending (quarantine frames) = some (entries, remaining)) :
    (singlePass frames pending).streams stream =
      .openStream (remaining stream) ((entriesFor stream entries).reverse) := by
  rw [single_pass_eq_filter_then_scan frames pending stream intact]
  simpa using scan_sound_for (quarantine frames) pending stream [] accepted

private theorem stream_loss_persists (stream : S) (frames : List (Frame S I)) :
    frames.foldl (scanOne stream) .gone = .gone := by
  induction frames with
  | nil => rfl
  | cons frame tail ih =>
    have stays : scanOne stream .gone frame = .gone := by
      cases frame <;> simp [scanOne, stepNamed]
    simpa only [List.foldl_cons, stays] using ih

private theorem fold_loss (stream : S) (frames : List (Frame S I)) (state : StreamScan I)
    (lost : lostIn frames stream = true) : frames.foldl (scanOne stream) state = .gone := by
  induction frames generalizing state with
  | nil => simp [lostIn] at lost
  | cons frame tail ih =>
    by_cases this : isLost stream frame = true
    · cases frame <;> simp [isLost] at this
      rename_i other
      subst other
      simpa [scanOne, frameStream, stepNamed] using
        stream_loss_persists stream tail
    · have later : lostIn tail stream = true := by simpa [lostIn, this] using lost
      exact ih _ later

theorem replay_marks_lost_stream (frames : List (Frame S I)) (pending : S → Bool)
    (stream : S) (lost : lostIn frames stream = true) :
    (singlePass frames pending).streams stream = .gone := by
  rw [singlePass, fold_route_at]
  exact fold_loss stream frames _ lost

/-- Start and intermediate fragments carry no complete entry, even when the
    marker gives a name to the physical segment containing them. -/
private theorem scan_middles (stream : S) (pending : S → Bool) (opened : pending stream = true)
    (count : Nat) (tail : List (Frame S I)) :
    scan false pending (List.replicate count (.middle stream) ++ tail) = scan false pending tail := by
  induction count with
  | zero => rfl
  | succ n ih => simp [List.replicate_succ, scan, opened, ih]

def fragments (stream : S) (value : I) (middles : Nat) : List (Frame S I) :=
  .start stream :: (List.replicate middles (.middle stream) ++ [.finish (stream, value)])

/-- DU7. A crash prefix ending before the final fragment applies no part of the
    entry. The first prefix containing that fragment applies the whole entry once. -/
theorem entry_atomicity (stream : S) (value : I) (middles ending : Nat) :
    (scan false (fun _ => false) ((fragments stream value middles).take ending)).map Prod.fst =
      some (if middles + 2 ≤ ending then [(stream, value)] else []) := by
  cases ending with
  | zero => simp [scan]
  | succ ending =>
    simp only [fragments, List.take_succ_cons, scan, Bool.false_eq_true, ite_false]
    by_cases full : middles + 1 ≤ ending
    · have takeAll : (List.replicate middles (Frame.middle stream) ++ [Frame.finish (stream, value)]).take ending =
          List.replicate middles (.middle stream) ++ [.finish (stream, value)] :=
        List.take_of_length_le (by simpa using full)
      rw [takeAll, scan_middles _ _ (by simp [update])]
      simp [scan, update, show middles + 2 ≤ ending + 1 by omega]
    · have before : ending ≤ middles := by omega
      rw [List.take_append_of_le_length (by simpa using before), List.take_replicate]
      have incomplete := scan_middles stream (update (fun _ => false) stream true)
        (by simp [update]) (min ending middles) ([] : List (Frame S I))
      rw [List.append_nil] at incomplete
      simp [incomplete, scan, show ¬ middles + 2 ≤ ending + 1 by omega]

/-- DU16. The checkpoint machine can retire its old files only after the new
    index is named durably. -/
theorem retire_after_publish {before after : StreamWAL.Publication}
    (retired : StreamWAL.publishEvent before .retireFiles = some after) : before.indexNamed = true := by
  simp only [StreamWAL.publishEvent] at retired
  split at retired
  · assumption
  · simp at retired

/-- Old and new checkpoint paths remain equivalent while the INDEX rename
    can select either. Logical row positions locate a complete-entry boundary. -/
def reopenCheckpoint (m : Disk.Interpreter Image Request Reply) (disk : Disk.Journal S Image Request)
    (boundary ending : Nat) (newIndex : Bool) (stream : S) : Image :=
  if newIndex then
    let row := Disk.snapshot (Disk.image m disk boundary stream)
    Disk.replay m stream (Disk.load row) ((disk.log.take ending).drop boundary)
  else Disk.image m disk ending stream

theorem checkpoint_crash_transparent (m : Disk.Interpreter Image Request Reply)
    (disk : Disk.Journal S Image Request) {publication : StreamWAL.Publication} {newIndex : Bool}
    (_selected : StreamWAL.CrashChoice publication newIndex) {boundary ending : Nat}
    (complete : boundary ≤ ending) (stream : S) :
    reopenCheckpoint m disk boundary ending newIndex stream = Disk.image m disk ending stream := by
  cases newIndex
  · rfl
  · exact Disk.checkpoint_transparent m disk boundary ending complete stream

def lostStreams (frames : List (Frame S I)) : List S :=
  frames.filterMap lostOwner

@[simp] theorem mem_lostStreams (frames : List (Frame S I)) (stream : S) :
    stream ∈ lostStreams frames ↔ lostIn frames stream = true := by
  unfold lostStreams lostIn
  rw [List.mem_filterMap, List.any_eq_true]
  constructor <;> rintro ⟨frame, member, routed⟩ <;> refine ⟨frame, member, ?_⟩
  all_goals cases frame <;> simp [isLost, lostOwner] at routed ⊢
  all_goals exact routed

private theorem fold_route_losses (frames : List (Frame S I)) (acc : SegmentScan S I) (stream : S) :
    stream ∈ (frames.foldl route acc).losses ↔ stream ∈ acc.losses ∨ stream ∈ lostStreams frames := by
  induction frames generalizing acc with
  | nil => simp [lostStreams]
  | cons frame tail ih =>
    simp only [List.foldl_cons, ih, route, List.mem_append, lostStreams, List.filterMap_cons]
    cases lostOwner frame <;> simp [or_assoc, or_left_comm, or_comm]

@[simp] theorem single_pass_named_losses (frames : List (Frame S I)) (pending : S → Bool) (stream : S) :
    stream ∈ (singlePass frames pending).losses ↔ lostIn frames stream = true := by
  simp [singlePass, fold_route_losses]

/-- A boot with a bad global boundary or a malformed intact stream refuses the
    old identity. With checked boundaries only the authenticated lost stream
    routes enter the recovery-time Lose round. -/
def checkedBoot (before : Engine.State S Image Request Reply) (ending : Nat)
    (frames : List (Frame S I)) : Option (Engine.State S Image Request Reply) :=
  let result := singlePass frames (fun _ => false)
  let malformed := result.named.any fun stream => match result.streams stream with
    | .malformed => true
    | _ => false
  if (ending = before.gate.published ∨ before.gate.pending = some ending) ∧
      !result.refused ∧ !malformed then
    some (before.boot ending result.losses)
  else none

theorem damaged_header_refuses_boot (before : Engine.State S Image Request Reply) (ending : Nat)
    (frames : List (Frame S I)) (damaged : Frame.damaged ∈ frames) :
    checkedBoot before ending frames = none := by
  have refused : (singlePass frames (fun _ => false)).refused = true := by
    rw [single_pass_refuses_bad_boundary]
    exact List.any_eq_true.mpr ⟨.damaged, damaged, rfl⟩
  simp [checkedBoot, refused]

theorem checked_boot_image (m : Disk.Interpreter Image Request Reply)
    (before : Engine.State S Image Request Reply) {after : Engine.State S Image Request Reply}
    (ending : Nat) (frames : List (Frame S I)) (stream : S)
    (booted : checkedBoot before ending frames = some after) :
    Disk.image m after.disk after.gate.published stream =
      if lostIn frames stream then m.gone else Disk.image m before.disk ending stream := by
  dsimp only [checkedBoot] at booted
  split at booted
  · cases booted
    simpa only [single_pass_named_losses] using
      Engine.boot_image m before ending (singlePass frames (fun _ => false)).losses stream
  · simp at booted

end Logkeeper.Kernel.Durable.Replay
