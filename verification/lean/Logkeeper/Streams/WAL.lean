import Logkeeper.StreamWAL
import Logkeeper.Kernel.Durable.Atomic
import Logkeeper.Kernel.Durable.Keeper

namespace Logkeeper.Streams

set_option warningAsError true

open Kernel Kernel.Durable

abbrev StreamId := Nat

/-- Select rows by their route, after the shared publication frontier has selected
the durable prefix. The frontier counts all rows, across streams. -/
def walRows (stream : StreamId) (rows : List (StreamId × Row)) : List (StreamId × Row) :=
  rows.filter (fun row => row.1 == stream)

theorem replay_wal_projection (stream : StreamId) (before : Image)
    (rows : List (StreamWAL.Entry StreamId Image)) :
    StreamWAL.replay stream before rows = StreamWAL.replay stream before (walRows stream rows) :=
  StreamWAL.replay_reads_only_its_stream stream before rows

theorem replay_disk_projection (interpreter : Disk.Interpreter Image Request Reply)
    (stream : StreamId) (before : Image) (rows : List (Disk.Row StreamId Request)) :
    Disk.replay interpreter stream before rows =
      Disk.replay interpreter stream before (walRows stream rows) := by
  induction rows generalizing before with
  | nil => rfl
  | cons row rest ih =>
    by_cases routed : row.1 = stream
    · simpa [Disk.replay, Disk.applyRow, walRows, routed] using
        ih (Disk.applyLife interpreter before row.2)
    · simpa [Disk.replay, Disk.applyRow, walRows, routed] using ih before

/-- Each physical keeper has one engine, with a WAL interleaving its stream routes. -/
abbrev SharedWAL (Payload : Type) :=
  Engine.State StreamId (Life Payload) (Invocation Payload) (KReply Payload)

abbrev WALEvent (Payload : Type) := Engine.Event StreamId (Invocation Payload)
abbrev WALEffect (Payload : Type) := Engine.Effect StreamId (Invocation Payload) (KReply Payload)
abbrev WALAction (Payload : Type) := Atomic.Action StreamId (Invocation Payload) (KReply Payload)

def WALAction.stream? : WALAction Payload → Option StreamId
  | .deliver stream _ _ | .lose stream => some stream
  | .restart => none

end Logkeeper.Streams
