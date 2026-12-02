--------------------------- MODULE StreamJournal ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANT Scenario, Fault
Streams == {"a", "b"}
Keepers == 1..4
Originals == 1..3
OldEnsemble == <<1,2,3>>
NewEnsemble == <<4,2,3>>
Members(ensemble) == {ensemble[i] : i \in 1..Len(ensemble)}
Stream == "a"
Null == "none"
History(epoch, payload) == [epoch |-> epoch, payload |-> payload]
X == <<History(1, "x")>>
Y == <<History(2, "y")>>
XY == X \o Y
Empty == [created |-> FALSE, deleted |-> FALSE, promised |-> 0,
          identity |-> 0, synced |-> 0, history |-> <<>>, head |-> 0, floor |-> 1,
          stage |-> <<>>, staging |-> FALSE, ensemble |-> OldEnsemble, learner |-> FALSE]
Live(k) == k.created /\ ~k.deleted
Prefix(a,b) == Len(a) <= Len(b) /\ a = SubSeq(b,1,Len(a))
Cut(k) == SubSeq(k.history,1,k.head)
EpochOK(k,e) == k.promised = e /\ k.synced = e
\* The identity comes from the authenticated transport envelope.
Request(verb,e,h,pos,records,c,complete) ==
    [verb |-> verb, epoch |-> e, identity |-> h, pos |-> pos,
     records |-> records, head |-> c, max |-> 0, complete |-> complete,
     origin |-> OldEnsemble, to |-> OldEnsemble]
Simple(v) == Request(v,0,0,0,<<>>,0,FALSE)
Seal(e,h) == Request("seal",e,h,0,<<>>,0,FALSE)
SealAt(e,h,ensemble) == [Seal(e,h) EXCEPT !.origin = ensemble]
ReplaceTo(e,origin,to) ==
    [Request("replace",e,e,0,<<>>,0,FALSE) EXCEPT !.origin = origin, !.to = to]
Sync(e,pos,records,complete) == Request("sync",e,e,pos,records,0,complete)
SyncThrough(e,pos,records,head) == [Sync(e,pos,records,TRUE) EXCEPT !.head = head]
AppendTo(e,pos,records,c) == Request("append",e,e,pos,records,c,FALSE)
Trim(e,pos) == Request("trim",e,e,pos,<<>>,0,FALSE)
Check(e) == Request("check",e,0,0,<<>>,0,FALSE)
Read(pos,n) == [Request("read",0,0,pos,<<>>,0,FALSE) EXCEPT !.max = n]
Max(a,b) == IF a >= b THEN a ELSE b
SyncBase(k) == IF k.staging THEN k.stage ELSE k.history
SyncHistory(k,r) == SubSeq(SyncBase(k),1,r.pos-1) \o r.records
NextPosition(k,r) == r.pos = Len(k.history) + 1
Identical(k,r) ==
    /\ r.pos \in k.floor..Len(k.history)
    /\ r.records = SubSeq(k.history,r.pos,r.pos)
Page(k,r,through) == [floor |-> k.floor, head |-> k.head,
                  records |-> SubSeq(k.history,r.pos,
                                      IF through < r.pos+r.max THEN through ELSE r.pos+r.max-1)]
Refuse(k) == [ok |-> FALSE, image |-> k, value |-> Null]
Reply(k,v) == [ok |-> TRUE, image |-> k, value |-> v]
Stay(k) == Reply(k,Null)

RecordBytes(record) == IF record.payload = "oversized" THEN 2 ELSE 1
Capacity(k,r) ==
    IF \E i \in 1..Len(r.records) : RecordBytes(r.records[i]) > 1 THEN "too-large"
    ELSE IF Len(k.history) + 1 - k.floor + Len(r.records) > 1 THEN "full" ELSE Null

Decide(id,k,r) ==
    LET e == r.epoch IN
    CASE r.verb = "create" ->
        IF ~k.deleted \/ Fault = "recreate"
        THEN IF Live(k) THEN Stay(k)
             ELSE Stay([k EXCEPT !.created = TRUE, !.deleted = FALSE,
                                 !.ensemble = r.origin, !.learner = id \notin Members(r.origin)])
        ELSE Refuse(k)
      [] ~Live(k) -> Refuse(k)
      [] r.verb = "seal" ->
        IF r.origin # k.ensemble /\ Fault # "stale-route"
        THEN [Refuse(k) EXCEPT !.value = k.ensemble]
        ELSE IF e > k.promised \/ (e = k.promised /\ (r.identity = k.identity \/ Fault = "seal-tie"))
           \/ Fault = "seal-lower"
        THEN Reply(IF e = k.promised /\ r.identity = k.identity THEN k
                   ELSE [k EXCEPT !.promised = e, !.identity = r.identity, !.staging = FALSE], k)
        ELSE Refuse(k)
      [] r.verb = "sync" ->
        LET h == SyncHistory(k,r) IN
        IF /\ (e = k.promised \/ Fault = "sync-promise")
           /\ r.pos \in 1..(Len(SyncBase(k))+1)
           /\ (Prefix(Cut(k),h) \/ Fault = "sync-truncate")
           /\ (~r.complete \/ e # k.synced \/ k.history = h)
           /\ r.head <= Len(h)
        THEN Stay(IF r.complete \/ Fault = "sync-incomplete"
                  THEN [k EXCEPT !.history = h, !.synced = e, !.staging = FALSE,
                                 !.head = Max(@,r.head)]
                  ELSE [k EXCEPT !.stage = h, !.staging = TRUE])
        ELSE Refuse(k)
      [] r.verb = "append" ->
        IF /\ (k.promised = e \/ Fault = "append-promise")
           /\ (k.synced = e \/ Fault = "append-unsynced")
           /\ (~k.learner \/ Fault = "learner-append")
           /\ (NextPosition(k,r) \/ Identical(k,r)
                \/ Fault = "append-gap" \/ (Fault = "append-conflict" /\ r.pos \in k.floor..Len(k.history)))
           /\ r.head <= Max(Len(k.history),r.pos)
        THEN LET limit == IF Scenario = "capacity" /\ (NextPosition(k,r) \/ Fault = "charge-duplicate")
                          THEN Capacity(k,r) ELSE Null
             IN IF limit # Null THEN [Refuse(k) EXCEPT !.value = limit]
                ELSE Stay([k EXCEPT
                      !.history = IF NextPosition(k,r) \/ Fault = "append-gap"
                                  THEN @ \o r.records
                                  ELSE IF Fault = "append-conflict" THEN r.records
                                       ELSE IF Fault = "append-retry" THEN <<>> ELSE @,
                      !.head = Max(@,r.head), !.staging = FALSE])
        ELSE Refuse(k)
      [] r.verb = "trim" ->
        IF (EpochOK(k,e) \/ Fault = "trim-epoch") /\
           (r.pos <= k.head \/ Fault = "trim-above")
        THEN Stay([k EXCEPT !.floor = Max(@,r.pos+1)]) ELSE Refuse(k)
      [] r.verb = "check" ->
        Reply(IF Fault = "check-mutates" THEN [k EXCEPT !.head = Len(k.history)] ELSE k,k)
      [] r.verb = "read" ->
        IF r.pos >= k.floor \/ Fault = "read-below"
        THEN Reply(k,Page(k,r,IF Fault = "read-uncommitted" THEN Len(k.history) ELSE k.head))
        ELSE Refuse(k)
      [] r.verb = "replace" ->
        IF ~EpochOK(k,e) \/ k.identity # r.identity THEN Refuse(k)
        ELSE IF k.ensemble = r.to THEN Stay(k)
        ELSE IF k.ensemble # r.origin THEN [Refuse(k) EXCEPT !.value = k.ensemble]
        ELSE IF /\ Len(r.to) = 3 /\ Cardinality(Members(r.to)) = 3
                /\ Members(r.to) \subseteq Keepers /\ id \in Members(r.to)
                /\ Cardinality({i \in 1..3 : r.origin[i] # r.to[i]}) = 1
             THEN Stay([k EXCEPT !.ensemble = r.to, !.learner = FALSE])
             ELSE Refuse(k)
      [] r.verb = "delete" ->
        Stay(IF Fault = "delete-forgets" THEN Empty ELSE [k EXCEPT !.deleted = TRUE])

VARIABLES store, pc, event, writer, wal, head
legacy == <<store,pc,event,writer,wal,head>>
Frame(s,k) == [stream |-> s, image |-> k]
NoEvent == [before |-> Empty, request |-> Simple("none"), result |-> Refuse(Empty)]
InitialWriter ==
    [epoch |-> 0, seed |-> <<>>, committed |-> <<>>, acknowledged |-> 0,
     cuts |-> <<0>>, voters |-> Originals, live |-> Originals, learner |-> FALSE,
     lost |-> FALSE, repaired |-> FALSE, zombie |-> FALSE, tried |-> FALSE,
     retried |-> FALSE, rankOK |-> TRUE, sealedEnd |-> 0, sealPrior |-> 0,
     pending |-> <<>>, refused |-> {}, uncertain |-> FALSE, discarded |-> FALSE]
LegacyInit ==
    /\ store = [k \in Keepers |-> [s \in Streams |-> Empty]]
    /\ pc = 1
    /\ event = NoEvent
    /\ writer = InitialWriter
    /\ wal = [covered |-> <<>>, pending |-> <<>>, replies |-> {}, torn |-> {},
               batched |-> FALSE]
    /\ head = [start |-> 0, opened |-> 0, epoch |-> 0, samples |-> [k \in Keepers |-> Empty],
                answered |-> {}, returned |-> 0, finish |-> 0, mode |-> Null,
                cached |-> [k \in Keepers |-> Empty]]

Observe(k,s,r) ==
    LET before == store[k][s]
        result == Decide(k,before,r)
    IN /\ store' = [store EXCEPT ![k][s] = result.image]
       /\ event' = [before |-> before, request |-> r, result |-> result]

Do(k,s,r) ==
    /\ Observe(k,s,r)
    /\ pc' = pc + 1
    /\ UNCHANGED <<writer,wal,head>>

Advance ==
    /\ pc' = pc + 1
    /\ UNCHANGED <<store,event,wal,head>>

\* Shared decisions exercised by both the protocol and rule probes.
\* Probes issue legal and illegal messages to one keeper in a fixed order.
RuleRequests ==
    <<Simple("create"), Seal(1,1), AppendTo(1,1,X,0), Seal(1,2),
      Sync(2,1,<<>>,TRUE), Sync(1,1,<<>>,FALSE), Sync(1,1,<<>>,TRUE),
      AppendTo(1,3,X,0), AppendTo(1,1,X,0), Read(1,2), Check(1), Trim(1,1),
      AppendTo(1,1,<<History(1,"z")>>,0), AppendTo(1,1,X,1), Seal(2,2),
      AppendTo(1,2,X,0), Seal(1,1), Sync(2,1,<<>>,TRUE), Sync(2,2,<<>>,TRUE),
      Trim(1,1), Trim(2,1), Read(1,2), Simple("delete"), Simple("create"),
      Read(2,1)>>
Rules ==
    /\ pc \in 1..Len(RuleRequests)
    /\ Do(1,Stream,RuleRequests[pc])

\* Epoch 1 writes at two zones. The third keeper is ready but is missing x.
Startup ==
    <<Simple("create"),Seal(1,1),Sync(1,1,<<>>,TRUE)>>
StartupStep ==
    /\ pc \in 1..9
    /\ \E k \in Originals, i \in 1..3 :
         /\ pc = (i-1)*3+k
         /\ Do(k,Stream,Startup[i])

LastEpoch(k) == IF k.history = <<>> THEN 0 ELSE k.history[Len(k.history)].epoch
RankLE(a,b) == a.synced < b.synced \/ (a.synced = b.synced /\ Len(a.history) <= Len(b.history))
Pick(a,b) ==
    IF IF Fault = "last-entry" THEN LastEpoch(a) <= LastEpoch(b) ELSE RankLE(a,b)
    THEN b ELSE a

RankProbe ==
    CASE pc = 10 -> Do(1,Stream,AppendTo(1,1,X,0))
      [] pc = 11 -> Do(2,Stream,Seal(2,2))
      [] pc = 12 -> Do(3,Stream,Seal(2,2))
      [] pc = 13 -> Do(2,Stream,Sync(2,1,<<>>,TRUE))
      [] pc = 14 -> Do(3,Stream,Sync(2,1,<<>>,TRUE))
      [] pc = 15 -> Do(1,Stream,Seal(3,3))
      [] pc = 16 -> Do(2,Stream,Seal(3,3))
      [] pc = 17 ->
        LET a == store[1][Stream] b == store[2][Stream] best == Pick(a,b)
        IN /\ writer' = [writer EXCEPT !.rankOK = RankLE(a,best) /\ RankLE(b,best)]
           /\ pc' = 18
           /\ UNCHANGED <<store,event,wal,head>>
      [] OTHER -> FALSE

\* Durable accepts choose at the second keeper independently of reply delivery.
RecordChoice(w,h) ==
    [w EXCEPT !.committed = h, !.cuts = Append(@,Len(h))]
FirstAppend ==
    /\ pc \in {10,11}
    /\ LET k == pc-9
           before == store[k][Stream]
           request == AppendTo(1,1,X,IF Fault = "uncommitted-watermark" THEN 1 ELSE 0)
           result == Decide(k,before,request)
           other == Decide(2,store[2]["b"],Simple("create")).image
       IN /\ result.ok
          /\ event' = [before |-> before, request |-> request, result |-> result]
          /\ IF pc = 10 THEN
                 /\ store' = [store EXCEPT ![k][Stream] = result.image]
                 /\ writer' = IF Fault = "single-accept"
                               THEN RecordChoice([writer EXCEPT !.epoch = 1],X)
                               ELSE [writer EXCEPT !.epoch = 1]
                 /\ head' = [head EXCEPT !.cached = [i \in Keepers |-> store[i][Stream]]]
                 /\ UNCHANGED wal
             ELSE
                 /\ store' = [store EXCEPT ![2][Stream] = result.image, ![2]["b"] = other]
                 /\ writer' = RecordChoice([writer EXCEPT !.lost = TRUE],X)
                 /\ wal' = [wal EXCEPT !.covered = <<Frame(Stream,result.image),Frame("b",other)>>,
                               !.replies = {Frame(Stream,result.image),Frame("b",other)},
                               !.batched = TRUE]
                 /\ UNCHANGED head
    /\ pc' = pc+1

Retry ==
    /\ pc = 12
    /\ wal.pending = <<>>
    /\ Observe(2,Stream,AppendTo(1,1,X,1))
    /\ writer' = [writer EXCEPT !.acknowledged = 1, !.retried = TRUE]
    /\ pc' = 13
    /\ UNCHANGED <<wal,head>>

LoseAZ ==
    /\ pc = 13
    /\ writer' = [writer EXCEPT !.live = {2,3}, !.voters = {2,3}]
    /\ pc' = 14
    /\ IF Fault = "empty-rejoin"
       THEN store' = [store EXCEPT ![2][Stream] = Decide(2,Empty,Simple("create")).image]
       ELSE UNCHANGED store
    /\ UNCHANGED <<event,wal,head>>

BeginReplacement ==
    /\ pc = 14
    /\ Observe(4,Stream,Simple("create"))
    /\ writer' = [writer EXCEPT !.learner = TRUE, !.live = {2,3,4},
                    !.voters = IF Fault = "learner-votes" THEN {2,3,4} ELSE @]
    /\ pc' = 15
    /\ UNCHANGED <<wal,head>>

Elect ==
    CASE pc = 15 -> Do(2,Stream,Seal(2,2))
      [] pc = 16 -> Do(3,Stream,Seal(2,2))
      [] pc = 17 ->
         LET a == store[2][Stream] b == store[3][Stream] winner == Pick(a,b)
         IN /\ writer' = [writer EXCEPT !.seed = winner.history,
                   !.rankOK = RankLE(a,winner) /\ RankLE(b,winner)]
            /\ pc' = 18
            /\ UNCHANGED <<store,event,wal,head>>
      [] pc = 18 -> Do(2,Stream,Sync(2,1,writer.seed,TRUE))
      [] pc = 19 ->
         /\ Observe(3,Stream,Sync(2,1,IF Fault = "skip-repair" THEN <<>> ELSE writer.seed,TRUE))
         /\ writer' = [writer EXCEPT !.epoch = 2, !.sealedEnd = IF Fault = "seal-short" THEN 0 ELSE Len(writer.seed),
                         !.sealPrior = writer.acknowledged, !.repaired = TRUE]
         /\ pc' = 20
         /\ UNCHANGED <<wal,head>>
      [] OTHER -> FALSE

wasAccepted(k,r) == Decide(k,store[k][Stream],r).ok

Zombie ==
    /\ pc \in 17..28
    /\ ~writer.tried
    /\ \E k \in {2,3} :
         LET r == AppendTo(1,2,<<History(1,"z")>>,1)
         IN /\ Observe(k,Stream,r)
            /\ writer' = [writer EXCEPT !.tried = TRUE, !.zombie = wasAccepted(k,r)]
    /\ UNCHANGED <<pc,wal,head>>

Replacement ==
    CASE pc = 20 -> Do(4,Stream,Seal(2,2))
      [] pc = 21 -> Do(4,Stream,Sync(2,1,writer.seed,TRUE))
      [] pc = 22 ->
         /\ writer' = [writer EXCEPT !.voters = {2,3,4}, !.learner = FALSE]
         /\ pc' = 23
         /\ LET replace == ReplaceTo(2,OldEnsemble,NewEnsemble) IN
              store' = [k \in Keepers |-> IF k = 1 THEN store[k]
                  ELSE [store[k] EXCEPT ![Stream] = Decide(k,store[k][Stream],replace).image]]
         /\ UNCHANGED <<event,wal,head>>
      [] OTHER -> FALSE

SecondAppend ==
    CASE pc = 23 ->
       \E k \in writer.voters :
          /\ Observe(k,Stream,AppendTo(2,2,Y,1))
          /\ pc' = 24
          /\ UNCHANGED <<writer,wal,head>>
      [] pc = 24 ->
       \E k \in writer.voters :
          /\ store[k][Stream].history = X
          /\ Observe(k,Stream,AppendTo(2,2,Y,1))
          /\ writer' = RecordChoice([writer EXCEPT !.acknowledged = 2],XY)
          /\ pc' = 25
          /\ UNCHANGED <<wal,head>>
      [] pc \in 25..27 -> Do(pc-23,Stream,AppendTo(2,2,Y,2))
      [] OTHER -> FALSE

StartHead ==
    /\ Scenario = "protocol"
    /\ pc \in 12..28
    /\ head.start = 0
    /\ \E mode \in {"writer","non-writer"} :
        head' = [head EXCEPT !.start = Len(writer.cuts), !.mode = mode]
    /\ UNCHANGED <<store,pc,event,writer,wal>>

OpenRound ==
    /\ head.start > 0
    /\ head.opened = 0
    /\ IF Fault = "stale-head" /\ writer.epoch = 1
       THEN head' = [head EXCEPT !.opened = 1, !.epoch = 1,
                                !.answered = {1,2}, !.samples = head.cached]
       ELSE head' = [head EXCEPT !.opened = Len(writer.cuts), !.epoch = writer.epoch]
    /\ UNCHANGED <<store,pc,event,writer,wal>>

Sample ==
    /\ head.opened > 0
    /\ head.finish = 0
    /\ \E k \in (writer.live \cap writer.voters) \ head.answered :
        LET checked == Decide(k,store[k][Stream], Check(head.epoch))
            image == checked.value
        IN /\ checked.ok
           /\ EpochOK(image,head.epoch)
           /\ head' = [head EXCEPT !.answered = @ \cup {k},
                          !.samples[k] = image]
    /\ UNCHANGED <<store,pc,event,writer,wal>>

FinishHead ==
    /\ head.finish = 0
    /\ Cardinality(head.answered \cap writer.voters) >= 2
    /\ \A k \in head.answered : EpochOK(head.samples[k],head.epoch)
    /\ LET end == CHOOSE n \in {Len(head.samples[k].history) : k \in head.answered} :
                    \A k \in head.answered : Len(head.samples[k].history) <= n
           known == writer.acknowledged
           result == IF head.mode = "writer" THEN known ELSE end
       IN /\ ((head.mode = "writer" /\ head.epoch = writer.epoch /\
                (known >= end \/ Fault = "writer-known-only")) \/
                (head.mode = "non-writer" /\ Cardinality({k \in head.answered \cap writer.voters : head.samples[k].head >= end}) >= 2))
          /\ head' = [head EXCEPT !.returned = result, !.finish = Len(writer.cuts)]
    /\ UNCHANGED <<store,pc,event,writer,wal>>

\* Study 117's covering frontier, specialized to one keeper with two streams.
\* Queued frames contain already-decided images. One barrier covers both.
WalWrite(k,s,r) ==
    /\ ~\E i \in 1..Len(wal.pending) : wal.pending[i].stream = s
    /\ LET result == Decide(k,store[k][s],r) IN
        /\ result.ok
        /\ wal' = [wal EXCEPT !.pending = Append(@,Frame(s,result.image))]
    /\ UNCHANGED <<store,pc,event,writer,head>>
WalWriteNext ==
    /\ wal.torn = {}
    /\ \E s \in Streams :
       IF ~store[1][s].created THEN WalWrite(1,s,Simple("create"))
       ELSE IF store[1][s].promised = 0 THEN WalWrite(1,s,Seal(1,1))
       ELSE FALSE
WalFlush ==
    /\ Len(wal.pending) > 0
    /\ Len(wal.covered) <= 2
    /\ wal' = [wal EXCEPT !.covered = @ \o wal.pending, !.pending = <<>>,
                  !.batched = @ \/ Len(wal.pending) = 2]
    /\ store' = [store EXCEPT ![1] = [s \in Streams |->
                  IF \E i \in 1..Len(wal.pending) : wal.pending[i].stream = s
                  THEN wal.pending[CHOOSE i \in 1..Len(wal.pending) : wal.pending[i].stream = s].image
                  ELSE @[s]]]
    /\ UNCHANGED <<pc,event,writer,head>>
WalReply ==
    /\ \E row \in {wal.covered[i] : i \in 1..Len(wal.covered)} \cup
          (IF Fault = "early-wal-reply" THEN {wal.pending[i] : i \in 1..Len(wal.pending)} ELSE {}) :
         /\ row \notin wal.replies
         /\ wal' = [wal EXCEPT !.replies = @ \cup {row}]
    /\ UNCHANGED <<store,pc,event,writer,head>>
Recover(s,rows) ==
    LET matches == {i \in 1..Len(rows) : rows[i].stream = s} IN
        IF matches = {} THEN Empty
        ELSE rows[CHOOSE i \in matches : \A j \in matches : j <= i].image
WalTear(k) ==
    /\ Len(wal.pending) > 0
    /\ LET rows == IF Fault = "cross-frontier"
                   THEN SubSeq(wal.covered,1,Len(wal.covered)-1) ELSE wal.covered
       IN /\ wal' = [wal EXCEPT !.covered = rows, !.pending = <<>>,
                      !.torn = {wal.pending[i].stream : i \in 1..Len(wal.pending)}]
          /\ store' = [store EXCEPT ![k] = [s \in Streams |->
                   Recover(IF Fault = "wrong-stream" THEN
                             (IF s = "a" THEN "b" ELSE "a") ELSE s,rows)]]
    /\ UNCHANGED <<pc,event,writer,head>>

ProtocolWal ==
    /\ pc = 12
    /\ wal.torn = {}
    /\ WalWrite(2,Stream,AppendTo(1,1,X,1))
       \/ WalWrite(2,"b",Seal(1,1))
       \/ (Len(wal.pending) = 2 /\ WalTear(2))

Protocol ==
    StartupStep \/ FirstAppend \/ Retry \/ LoseAZ \/ BeginReplacement \/ Elect \/
    Zombie \/ Replacement \/ SecondAppend \/ StartHead \/ OpenRound \/ Sample \/
    FinishHead \/ ProtocolWal

\* One disk is permanently lost. Both surviving members publish the adopted tail,
\* then install independently. Requests and a retry can observe the split.
Survivors == {2,3}
OnRoute(route) == {k \in writer.live \cap Members(route) :
    LET image == store[k][Stream] IN
      Live(image) /\ ~image.learner /\ (image.ensemble = route \/ Fault = "count-wrong-route")}
Installed == OnRoute(NewEnsemble) \cap Survivors
PreparedCount == Cardinality({k \in writer.live :
    Prefix(X,store[k][Stream].history) /\ store[k][Stream].head >= 1})
Copies(history) == {k \in writer.live : Prefix(history,store[k][Stream].history)}

ReplacementLoss ==
    /\ pc = 13
    /\ pc' = 14
    /\ writer' = [writer EXCEPT !.live = Survivors, !.voters = Survivors]
    /\ store' = [store EXCEPT ![1][Stream] = Empty]
    /\ UNCHANGED <<event,wal,head>>

ReplacementPrepare ==
    CASE pc \in 14..15 -> Do(pc-12,Stream,Seal(2,2))
      [] pc = 16 ->
         LET choice == Pick(store[2][Stream],store[3][Stream]).history IN
         /\ Observe(2,Stream,Sync(2,1,choice,TRUE))
         /\ writer' = [writer EXCEPT !.seed = choice]
         /\ pc' = 17
         /\ UNCHANGED <<head,wal>>
      [] pc = 17 -> Do(3,Stream,Sync(2,1,IF Fault = "skip-repair" THEN <<>> ELSE writer.seed,TRUE))
      [] pc = 18 -> Do(2,Stream,AppendTo(2,2,<<>>,1))
      [] pc = 19 -> Do(3,Stream,AppendTo(2,Len(store[3][Stream].history)+1,<<>>,
                                                     Len(store[3][Stream].history)))
      [] pc = 20 -> Do(4,Stream,Simple("create"))
      [] pc = 21 -> Do(4,Stream,Seal(2,2))
      [] pc = 22 -> Do(4,Stream,SyncThrough(2,1,writer.seed,Len(writer.seed)))
      [] OTHER -> FALSE

InstallSurvivor ==
    /\ pc \in 23..24
    /\ \E k \in Survivors \ Installed :
         Do(k,Stream,ReplaceTo(2,OldEnsemble,NewEnsemble))

SplitProbe ==
    /\ pc = 24
    /\ ~writer.tried
    /\ \E k \in Installed :
         /\ Observe(k,Stream,SealAt(3,3,OldEnsemble))
         /\ writer' = [writer EXCEPT !.tried = TRUE]
    /\ UNCHANGED <<pc,wal,head>>

ResumeInstall ==
    /\ pc = 24
    /\ writer.tried
    /\ ~writer.zombie
    /\ \E k \in Installed :
         /\ Observe(k,Stream,SealAt(2,2,NewEnsemble))
         /\ writer' = [writer EXCEPT !.zombie = TRUE]
    /\ UNCHANGED <<pc,wal,head>>

LearnerProbe ==
    /\ pc \in 23..24
    /\ Observe(4,Stream,AppendTo(2,2,Y,1))
    /\ UNCHANGED <<pc,wal,head,writer>>

DelayedOldAppend ==
    /\ pc = 16
    /\ \E k \in Survivors : Observe(k,Stream,AppendTo(1,2,<<History(1,"z")>>,1))
    /\ UNCHANGED <<pc,wal,head,writer>>

BeforePublicationRead ==
    /\ pc = 31
    /\ Observe(2,Stream,Read(1,2))
    /\ UNCHANGED <<pc,wal,head,writer>>

InstallLearner ==
    /\ pc \in 23..25
    /\ Installed = Survivors \/ Fault = "early-learner-install"
    /\ Observe(4,Stream,ReplaceTo(2,OldEnsemble,NewEnsemble))
    /\ writer' = [writer EXCEPT !.live = Members(NewEnsemble), !.repaired = TRUE]
    /\ pc' = 26
    /\ UNCHANGED <<wal,head>>

ReplacementSecondLoss ==
    /\ pc = 26
    /\ \E k \in writer.live :
         /\ store' = [store EXCEPT ![k][Stream] = Empty]
         /\ writer' = [writer EXCEPT !.live = @ \ {k}]
    /\ pc' = 36
    /\ UNCHANGED <<event,wal,head>>

AfterReplacement ==
    LET suffix == <<History(3,"y")>>
        history == X \o suffix
    IN CASE pc = 26 -> Do(2,Stream,SealAt(3,3,NewEnsemble))
         [] pc = 27 -> Do(4,Stream,SealAt(3,3,NewEnsemble))
         [] pc = 28 -> Do(2,Stream,SyncThrough(3,2,<<>>,1))
         [] pc = 29 -> Do(4,Stream,SyncThrough(3,2,<<>>,1))
         [] pc = 30 -> Do(2,Stream,AppendTo(3,2,suffix,1))
         [] pc = 31 ->
              /\ Observe(4,Stream,AppendTo(3,2,suffix,1))
              /\ writer' = RecordChoice([writer EXCEPT !.epoch = 3], history)
              /\ pc' = 32
              /\ UNCHANGED <<wal,head>>
         [] pc = 32 -> Do(2,Stream,AppendTo(3,3,<<>>,2))
         [] pc = 33 ->
              /\ Observe(4,Stream,AppendTo(3,3,<<>>,2))
              /\ writer' = [writer EXCEPT !.acknowledged = 2]
              /\ pc' = 34
              /\ UNCHANGED <<wal,head>>
         [] pc = 34 -> \E k \in writer.live : Do(k,Stream,Read(1,2))
         [] OTHER -> FALSE

ChangingEnsemble ==
    StartupStep \/ FirstAppend \/ Retry \/ ReplacementLoss \/ ReplacementPrepare \/
    InstallSurvivor \/ SplitProbe \/ ResumeInstall \/ LearnerProbe \/ InstallLearner \/
    DelayedOldAppend \/ ReplacementSecondLoss \/ AfterReplacement \/ BeforePublicationRead

\* A lower writer already has keeper 1's accept. Keeper 3 can still accept
\* that delayed append after the new writer has synced keepers 1 and 2.
Handoff ==
    CASE pc = 10 -> Do(1,Stream,AppendTo(1,1,X,0))
      [] pc = 11 -> Do(1,Stream,Seal(2,2))
      [] pc = 12 -> Do(2,Stream,Seal(2,2))
      [] pc = 13 ->
         /\ writer' = [writer EXCEPT !.seed = Pick(store[1][Stream],store[2][Stream]).history]
         /\ Advance
      [] pc = 14 -> Do(1,Stream,Sync(2,1,writer.seed,TRUE))
      [] pc = 15 ->
         /\ Observe(2,Stream,Sync(2,1,writer.seed,TRUE))
         /\ LET sealed == [writer EXCEPT !.epoch = 2]
             IN writer' = IF Fault = "seal-observed-only" THEN sealed
                          ELSE RecordChoice([sealed EXCEPT !.sealedEnd = Len(writer.seed)],writer.seed)
         /\ pc' = pc+1
         /\ UNCHANGED <<wal,head>>
      [] pc = 16 ->
         /\ Observe(3,Stream,AppendTo(1,1,X,0))
         /\ LET late == [writer EXCEPT !.tried = TRUE] IN
             writer' = IF writer.committed = <<>> THEN RecordChoice(late,X) ELSE late
         /\ pc' = pc+1
         /\ UNCHANGED <<wal,head>>
      [] OTHER -> FALSE

TrimRead ==
    CASE pc \in {10,12} -> Do(pc-9,Stream,AppendTo(1,1,X,0))
      [] pc = 11 ->
           /\ Observe(2,Stream,AppendTo(1,1,X,0))
           /\ writer' = RecordChoice(writer,X)
           /\ pc' = pc+1
           /\ UNCHANGED <<wal,head>>
      [] pc \in 13..15 -> Do(pc-12,Stream,AppendTo(1,1,X,1))
      [] pc \in 16..17 -> Do(pc-15,Stream,Trim(1,1))
      [] pc = 18 -> Do(3,Stream,AppendTo(1,2,<<History(1,"y")>>,1))
      [] pc = 19 -> \E source \in Originals, pos \in 1..2 : Do(source,Stream,Read(pos,2))
      [] OTHER -> FALSE

\* One committed record fills the quota. Two pending positions share the same
\* refusal round. A timed-out request can arrive after Trim frees space.
PendingRecords(payload) == <<History(1,payload),History(1,"suffix")>>
DiscardPending ==
    /\ pc \in 19..20
    /\ IF Fault = "discard-minority" THEN Cardinality(writer.refused) >= 2
       ELSE writer.refused = Originals
    /\ ~writer.uncertain \/ Fault = "discard-uncertain"
    /\ writer' = [writer EXCEPT !.pending = <<>>, !.discarded = TRUE]
    /\ pc' = 21
    /\ UNCHANGED <<store,event,wal,head>>

CapacityAppend ==
    CASE pc \in 10..12 -> Do(pc-9,Stream,AppendTo(1,1,X,0))
      [] pc \in 13..15 -> Do(pc-12,Stream,AppendTo(1,1,X,1))
      [] pc = 16 ->
         /\ \E payload \in {"pending","oversized"}, uncertain \in BOOLEAN :
              /\ uncertain => payload = "pending"
              /\ writer' = [writer EXCEPT !.pending = PendingRecords(payload), !.uncertain = uncertain]
              /\ IF uncertain THEN Observe(1,Stream,AppendTo(1,2,<<History(1,payload)>>,1))
                 ELSE UNCHANGED <<store,event>>
         /\ pc' = pc+1
         /\ UNCHANGED <<wal,head>>
      [] pc \in 17..19 ->
         LET k == pc-16
             request == AppendTo(1,2,SubSeq(writer.pending,1,1),1)
             result == Decide(k,store[k][Stream],request)
         IN /\ Observe(k,Stream,request)
            /\ result.value \in {"full","too-large"}
            /\ writer' = [writer EXCEPT !.refused = @ \cup {k}]
            /\ pc' = pc+1
            /\ UNCHANGED <<wal,head>>
      [] pc = 20 /\ writer.uncertain ->
         /\ Advance
         /\ UNCHANGED writer
      [] pc \in 21..23 -> Do(pc-20,Stream,Trim(1,1))
      [] pc = 24 ->
         /\ writer' = IF writer.discarded THEN [writer EXCEPT !.pending = <<History(1,"replacement")>>]
                       ELSE writer
         /\ Advance
      [] pc \in 25..26 -> Do(1,Stream,AppendTo(1,2,SubSeq(writer.pending,1,1),1))
      [] OTHER -> FALSE

LegacyNext ==
    CASE Scenario = "rules" -> Rules
      [] Scenario = "rank" -> StartupStep \/ RankProbe
      [] Scenario = "protocol" -> Protocol
      [] Scenario = "replacement" -> ChangingEnsemble
      [] Scenario = "handoff" -> StartupStep \/ Handoff
      [] Scenario = "retention" -> StartupStep \/ TrimRead
      [] Scenario = "capacity" -> StartupStep \/ CapacityAppend \/ DiscardPending
      [] Scenario = "wal" -> WalWriteNext \/ WalFlush \/ WalReply \/ WalTear(1)
\* ---------------------------------------------------------------------------
\* Writer-driven endgame (writer-driven-endgame.md sections 3 to 5 and 9).
\* A keeper log holds entries: records, which take LSNs, and links, which take
\* none and record `at`, the record count before them. The ensemble named by
\* the last link before an entry governs it. Keepers 1..3 form the genesis
\* ensemble. The epoch-1 writer adds the spare, keeper 4, through a learner
\* lane and a barrier, then appends Reconfigure. In `takeover`, an epoch-2
\* proposer (the repairer) may seal at any point and adopt pending links.
\* An attacker holds a minority of every ensemble's keys, so one genuine share
\* from a member already completes a certificate (section 1, trust model).
\* ---------------------------------------------------------------------------
VARIABLES ks, ps, votes, signed, fenced
endgame == <<ks,ps,votes,signed,fenced>>
vars == <<legacy,endgame>>

Endgame == Scenario \in {"reconfigure", "takeover"}
\* `reconfigure` checks signing, publication and the piggyback in the live
\* writer's change, with two records. `takeover` checks elections, adoption and
\* Fenced, with one lost reply and one record after the link, and leaves heads
\* uncertified.
Signing == Scenario = "reconfigure"
LostReplies == Scenario = "takeover"
EKeepers == 1..4
EEpochs == 1..2
Genesis == <<1,2,3>>
Spare == 4
Joined == <<1,2,4>>
MaxRecords(e) == IF e = 1 /\ Signing THEN 2 ELSE IF e = 1 THEN 1 ELSE 0

\* Content-addressed stream IDs (section 4.2): StreamId = H(genesis), so
\* uniqueness rests on collision resistance. That is an assumption, stated
\* here over the geneses a writer and the repairer can build with fresh nonces.
\* The model then has one stream, and the Lean module proves the rest.
Geneses == [creator : {"writer","repairer"}, nonce : 1..2, ensemble : {Genesis}]
StreamId(g) == g
ASSUME CollisionResistance == \A a, b \in Geneses : StreamId(a) = StreamId(b) => a = b

ERec(e,n) == [kind |-> "rec", epoch |-> e, id |-> n, lk |-> "", ens |-> Genesis, at |-> 0]
ELink(lk,e,ens,at) == [kind |-> "link", epoch |-> e, id |-> 0, lk |-> lk, ens |-> ens, at |-> at]
IsRec(x) == x.kind = "rec"
IsLink(x) == x.kind = "link"
IsReconf(x) == IsLink(x) /\ x.lk = "reconf"
RecsOf(h) == SelectSeq(h,IsRec)
LinksOf(h) == SelectSeq(h,IsLink)
ETail(h) == Len(RecsOf(h))
ChainTail(h) == Len(LinksOf(h))
HasReconf(h) == \E i \in 1..Len(h) : IsReconf(h[i])
RECURSIVE EnsAfter(_,_)
EnsAfter(h,n) == IF n = 0 THEN Genesis ELSE IF IsLink(h[n]) THEN h[n].ens ELSE EnsAfter(h,n-1)
Gov(h,i) == EnsAfter(h,i-1)
LinkEns(h,j) == IF j = 0 THEN Genesis ELSE LinksOf(h)[j].ens
LinkAt(h,j) == IF j = 0 THEN 0 ELSE LinksOf(h)[j].at
LinkDigest(h,j) == IF j = 0 THEN <<>> ELSE <<LinksOf(h)[j]>>
Quorum2(S,ens) == Cardinality(S \cap Members(ens)) >= 2

\* Commit is per entry against that entry's governing ensemble, prefix-closed.
\* A Reconfigure link also needs a majority of the ensemble it names, so the
\* incoming ensemble holds the committed link (with the outgoing member lost,
\* the two survivors are a majority of both).
EntryQuorum(h,i,S) ==
    /\ Quorum2(S,Gov(h,i))
    /\ IsReconf(h[i]) /\ Fault # "link-outgoing-only" => Quorum2(S,h[i].ens)
PrefixLen(h,Ok(_)) ==
    CHOOSE n \in 0..Len(h) : (\A i \in 1..n : Ok(i)) /\ (n = Len(h) \/ ~Ok(n+1))
Voters(e,i) == {k \in EKeepers : Len(votes[k][e]) >= i}
ChosenLen(e) == PrefixLen(ps[e].issued, LAMBDA i : EntryQuorum(ps[e].issued,i,Voters(e,i)))
Chosen(e) == SubSeq(ps[e].issued,1,ChosenLen(e))
Committed == IF Len(Chosen(2)) >= Len(Chosen(1)) THEN Chosen(2) ELSE Chosen(1)
Acked(e,i) == {k \in EKeepers : ps[e].acks[k] >= i}
SeenLen(e) == PrefixLen(ps[e].issued, LAMBDA i : EntryQuorum(ps[e].issued,i,Acked(e,i)))
Seen(e) == SubSeq(ps[e].issued,1,SeenLen(e))

\* A head statement: size, link index, the records it covers (its root) and
\* the link's digest.
Statement(h,size,link) ==
    [size |-> size, link |-> link, recs |-> SubSeq(RecsOf(h),1,size), digest |-> LinkDigest(h,link)]
NoCert == Statement(<<>>,0,0)
Newer(a,b) == a.size > b.size \/ (a.size = b.size /\ a.link > b.link)
\* Section 3.1: a publication is one cut of the entry sequence.
CutOK(h,size,link) ==
    /\ size <= ETail(h) /\ link <= ChainTail(h)
    /\ \A j \in (link+1)..ChainTail(h) : LinkAt(h,j) >= size
    /\ LinkAt(h,link) <= size

EKeeper(p) == [joined |-> p > 0, promised |-> p, synced |-> p, log |-> <<>>,
               head |-> 0, chead |-> 0, cert |-> NoCert]
NoReport == [synced |-> 0, log |-> <<>>]
Off == [phase |-> "off", start |-> 0, startEns |-> Genesis, prom |-> {},
        reports |-> [k \in EKeepers |-> NoReport], issued |-> <<>>,
        acks |-> [k \in EKeepers |-> 0], maybe |-> [k \in EKeepers |-> 0],
        refused |-> {}, learner |-> FALSE, barrier |-> FALSE, admitted |-> 0,
        cert |-> NoCert]

EndgameInit ==
    /\ ks = [k \in EKeepers |-> EKeeper(IF k \in Members(Genesis) THEN 1 ELSE 0)]
    /\ ps = [e \in EEpochs |-> IF e = 1 THEN [Off EXCEPT !.phase = "live"] ELSE Off]
    /\ votes = [k \in EKeepers |-> [e \in EEpochs |-> <<>>]]
    /\ signed = {}
    /\ fenced = {}

\* One reply in the run may go missing. A lost keeper needs no action: every
\* behaviour with a lost keeper is one in which it is never reached again.
Unanswered == Cardinality({<<e,k>> \in EEpochs \X EKeepers : ps[e].maybe[k] > 0})
Lanes(e) ==
    {k \in EKeepers : \E n \in 0..Len(ps[e].issued) : k \in Members(EnsAfter(ps[e].issued,n))}
    \cup (IF ps[e].learner THEN {Spare} ELSE {})

\* A keeper signs every committed state it reaches, and its reply carries the
\* share, so two members of the link's ensemble in one state certify it.
CommittedStatement(kp) == Statement(kp.log,kp.head,kp.chead)
WithCert(p,k,stmt,member) ==
    LET signers == {k} \cup {j \in EKeepers \ {k} : CommittedStatement(ks[j]) = stmt}
    IN IF member /\ Quorum2(signers,LinkEns(p.issued,stmt.link)) /\ Newer(stmt,p.cert)
       THEN [p EXCEPT !.cert = stmt] ELSE p

\* One request on a lane: Sync on first contact after the promise, Append
\* afterwards. It carries every assigned entry, the publication cut and the
\* newest certified head (the piggyback). The reply carries the keeper's share.
ESend(e,k) ==
    LET p == ps[e]
        kp == ks[k]
        h == p.issued
        seen == Seen(e)
    IN /\ p.phase = "live"
       /\ k \in Lanes(e)
       /\ kp.joined
       /\ \E lag \in BOOLEAN, delivered \in BOOLEAN :
          LET cut == ETail(seen)
              chain == IF lag THEN ChainTail(seen) - 1 ELSE ChainTail(seen)
              sync == kp.synced < e
              newlog == IF sync \/ Len(h) > Len(kp.log) THEN h ELSE kp.log
              accept ==
                  /\ kp.promised = e
                  /\ sync => /\ Prefix(SubSeq(RecsOf(kp.log),1,kp.head),RecsOf(h))
                             /\ Prefix(SubSeq(LinksOf(kp.log),1,kp.chead),LinksOf(h))
                  /\ CutOK(newlog,cut,chain) \/ Fault = "head-old-link"
              nhead == IF Signing THEN Max(kp.head,cut) ELSE 0
              nchead == IF Signing THEN Max(kp.chead,chain) ELSE 0
              stmt == IF Fault = "sign-tail"
                      THEN Statement(newlog,ETail(newlog),ChainTail(newlog))
                      ELSE Statement(newlog,nhead,nchead)
              member == Signing /\ k \in Members(LinkEns(newlog,stmt.link))
              cert == IF Newer(p.cert,kp.cert) THEN p.cert ELSE kp.cert
          IN /\ lag => Signing /\ ETail(seen) > LinkAt(seen,ChainTail(seen))
             /\ ~delivered => LostReplies /\ Unanswered = 0
             /\ IF accept
                THEN /\ ks' = [ks EXCEPT ![k] = [kp EXCEPT !.synced = e, !.log = newlog,
                                  !.head = nhead, !.chead = nchead, !.cert = cert]]
                     /\ votes' = [votes EXCEPT ![k][e] = newlog]
                     /\ signed' = IF member THEN signed \cup {stmt} ELSE signed
                     /\ ps' = [ps EXCEPT ![e] =
                          IF delivered
                          THEN WithCert([p EXCEPT !.acks[k] = Len(newlog),
                                  !.admitted = IF k = Spare /\ Len(newlog) = Len(h) THEN Len(h) ELSE @],
                                  k,stmt,member)
                          ELSE [p EXCEPT !.maybe[k] = Len(h)]]
                ELSE /\ ps' = [ps EXCEPT ![e] =
                          IF delivered
                          THEN IF kp.promised > e THEN [p EXCEPT !.refused = @ \cup {k}] ELSE p
                          ELSE [p EXCEPT !.maybe[k] = Len(h)]]
                     /\ UNCHANGED <<ks,votes,signed>>
    /\ UNCHANGED fenced

EIssue(e) ==
    LET h == ps[e].issued IN
    /\ ps[e].phase = "live"
    /\ ~ps[e].barrier
    /\ Signing \/ HasReconf(h)
    /\ Len(SelectSeq(h, LAMBDA x : IsRec(x) /\ x.epoch = e)) < MaxRecords(e)
    /\ ps' = [ps EXCEPT ![e].issued =
                Append(@,ERec(e,Len(SelectSeq(h, LAMBDA x : IsRec(x) /\ x.epoch = e))+1))]
    /\ UNCHANGED <<ks,votes,signed,fenced>>

\* Section 5.3 steps 2 and 3: Join, promise and catch-up Sync of the spare.
EJoin ==
    LET p == ps[1] IN
    /\ p.phase = "live" /\ ~p.learner /\ ~ks[Spare].joined
    /\ ks' = [ks EXCEPT ![Spare] = [@ EXCEPT !.joined = TRUE, !.promised = 1, !.synced = 1,
                 !.log = p.issued,
                 !.head = IF Signing THEN ETail(Seen(1)) ELSE 0,
                 !.chead = IF Signing THEN ChainTail(Seen(1)) ELSE 0]]
    /\ votes' = [votes EXCEPT ![Spare][1] = p.issued]
    /\ ps' = [ps EXCEPT ![1] = [p EXCEPT !.learner = TRUE, !.acks[Spare] = Len(p.issued),
                                          !.admitted = Len(p.issued)]]
    /\ UNCHANGED <<signed,fenced>>

\* Step 4: hold new admissions until the learner holds the assigned tail.
EBarrier ==
    LET p == ps[1] IN
    /\ Fault # "no-barrier"
    /\ p.phase = "live" /\ p.learner /\ ~p.barrier /\ ~HasReconf(p.issued)
    /\ ps' = [ps EXCEPT ![1].barrier = TRUE]
    /\ UNCHANGED <<ks,votes,signed,fenced>>

\* The admission attests the whole assigned tail; Reconfigure goes at that tail.
EReconfigure ==
    LET p == ps[1] IN
    /\ p.phase = "live" /\ p.learner /\ ~HasReconf(p.issued)
    /\ Fault = "no-barrier" \/ (p.barrier /\ p.admitted = Len(p.issued))
    /\ ps' = [ps EXCEPT ![1] = [p EXCEPT !.barrier = FALSE,
                 !.issued = Append(@,ELink("reconf",1,Joined,ETail(p.issued)))]]
    /\ UNCHANGED <<ks,votes,signed,fenced>>

\* The epoch-2 proposer starts from a committed chain index it has verified.
EBegin ==
    /\ Scenario = "takeover"
    /\ ps[2].phase = "off"
    /\ \E s \in 0..ChainTail(Committed) :
         /\ ps' = [ps EXCEPT ![2] = [Off EXCEPT !.phase = "seal", !.start = s,
                                                 !.startEns = LinkEns(Committed,s)]]
    /\ UNCHANGED <<ks,votes,signed,fenced>>

\* Seal: a keeper that committed a link moving the ensemble after the
\* proposer's start refuses Stale; newer links on the start ensemble move no
\* member, so it promises and the election adopts them. A promise can land
\* while its reply goes missing.
EPromise(k) ==
    LET p == ps[2] kp == ks[k] IN
    /\ p.phase = "seal" /\ k \notin p.prom /\ kp.joined /\ kp.promised <= 2
    /\ \A j \in (p.start+1)..kp.chead : LinkEns(kp.log,j) = p.startEns
    /\ ks' = [ks EXCEPT ![k].promised = 2]
    /\ \E delivered \in BOOLEAN :
         /\ ~delivered => LostReplies /\ Unanswered = 0
         /\ ps' = IF delivered
                  THEN [ps EXCEPT ![2].prom = @ \cup {k},
                                  ![2].reports[k] = [synced |-> kp.synced, log |-> kp.log]]
                  ELSE [ps EXCEPT ![2].maybe[k] = 1]
    /\ UNCHANGED <<votes,signed,fenced>>

RankLT(a,b) ==
    \/ a.synced < b.synced
    \/ a.synced = b.synced /\ ETail(a.log) < ETail(b.log)
    \/ /\ Fault # "seal-ignores-chain-tail"
       /\ a.synced = b.synced /\ ETail(a.log) = ETail(b.log)
       /\ ChainTail(a.log) < ChainTail(b.log)

\* Ranking by (synced, tail, chain_tail). The election needs a majority of the
\* start ensemble and of every ensemble that a link in the winner names, then
\* appends the Seal link under the winner's final ensemble.
EElect ==
    LET p == ps[2] IN
    /\ p.phase = "seal"
    /\ \E w \in p.prom :
         LET W == p.reports[w].log IN
         /\ \A k \in p.prom : ~RankLT(p.reports[w],p.reports[k])
         /\ Quorum2(p.prom,p.startEns)
         /\ Fault # "seal-chain-head-only" =>
                \A j \in (p.start+1)..ChainTail(W) : Quorum2(p.prom,LinkEns(W,j))
         /\ ps' = [ps EXCEPT ![2] = [p EXCEPT !.phase = "live",
                      !.issued = Append(W,ELink("seal",2,EnsAfter(W,Len(W)),ETail(W)))]]
    /\ UNCHANGED <<ks,votes,signed,fenced>>

\* Fenced only when a majority of the governing ensemble refused and no lane
\* may hold the entry (af9a1dc4). The writer then retires its lanes.
EFence(e) ==
    LET p == ps[e] h == p.issued IN
    /\ p.phase = "live"
    /\ \E i \in (SeenLen(e)+1)..Len(h) :
         /\ Quorum2(p.refused,Gov(h,i))
         /\ \A k \in EKeepers : p.acks[k] < i /\ p.maybe[k] < i
         /\ fenced' = fenced \cup {h[i]}
    /\ ps' = [ps EXCEPT ![e].phase = "fenced"]
    /\ UNCHANGED <<ks,votes,signed>>

EndgameNext ==
    \/ \E e \in EEpochs : EIssue(e) \/ EFence(e) \/ \E k \in EKeepers : ESend(e,k)
    \/ EJoin \/ EBarrier \/ EReconfigure
    \/ EBegin \/ EElect \/ \E k \in EKeepers : EPromise(k)

Init == LegacyInit /\ EndgameInit
Next == IF Endgame THEN EndgameNext /\ UNCHANGED legacy ELSE LegacyNext /\ UNCHANGED endgame
Spec == Init /\ [][Next]_vars

CheckRule(verb) == event.request.verb = verb /\ event.result.ok
CreateGuard == CheckRule("create") => ~event.before.deleted
SealOrder == CheckRule("seal") => event.before.promised <= event.request.epoch
SealHolder == (CheckRule("seal") /\ event.before.promised = event.request.epoch)
                => event.before.identity = event.request.identity
SyncPromise == CheckRule("sync") => event.before.promised = event.request.epoch
SyncRetainsCommit == CheckRule("sync") => Prefix(Cut(event.before),event.result.image.history)
SyncComplete == (CheckRule("sync") /\ ~event.request.complete)
                 => /\ event.result.image.synced = event.before.synced
                    /\ event.result.image.history = event.before.history
AppendPromise == CheckRule("append") => event.before.promised = event.request.epoch
AppendSynced == CheckRule("append") => event.before.synced = event.request.epoch
AppendCondition == CheckRule("append") =>
    NextPosition(event.before,event.request) \/ Identical(event.before,event.request)
AppendRetry == (CheckRule("append") /\ Identical(event.before,event.request)) =>
    event.before.history = event.result.image.history
TrimEpoch == CheckRule("trim") => EpochOK(event.before,event.request.epoch)
TrimCommit == CheckRule("trim") => event.request.pos <= event.before.head
CheckPure == CheckRule("check") => event.result.image = event.before
ReadFloor == CheckRule("read") => event.before.floor <= event.request.pos
ReadExact == CheckRule("read") =>
    Page(event.before,event.request,event.before.head) = event.result.value
DeleteTerminal == CheckRule("delete") => event.result.image.deleted
WinnerRank == writer.rankOK
LearnerExcluded == writer.learner => 4 \notin writer.voters
KeeperBounds == \A k \in Keepers, s \in Streams :
    LET st == store[k][s] IN st.floor \in 1..(st.head+1) /\ st.head <= Len(st.history)
CommittedPrefix == Scenario = "protocol" =>
    /\ writer.committed \in {<<>>,X,XY}
    /\ \A k \in writer.live : Prefix(Cut(store[k][Stream]),writer.committed)
    /\ writer.acknowledged <= Len(writer.committed)
QuorumCommit == (Scenario = "protocol" /\ (pc < 14 \/ writer.repaired)) =>
    Cardinality({k \in writer.voters : Prefix(writer.committed,store[k][Stream].history)}) >= 2
ServedSeal == writer.epoch = 2 =>
    /\ writer.sealPrior <= writer.sealedEnd
    /\ \A k \in {2,3} : store[k][Stream].promised >= 2
    /\ ~writer.zombie
HeadLinearizable == head.finish # 0 =>
    /\ head.opened >= head.start
    /\ \E i \in head.start..head.finish : writer.cuts[i] = head.returned
ReplyDurable == wal.replies \subseteq {wal.covered[i] : i \in 1..Len(wal.covered)}
ExactDemux ==
    /\ Scenario = "wal" => \A s \in Streams : store[1][s] = Recover(s,wal.covered)
    /\ (Scenario = "protocol" /\ pc = 12) =>
        \A s \in Streams : store[2][s] = Recover(s,wal.covered)

RecoverableAfterLoss == (Scenario = "protocol" /\ writer.live # Originals) =>
    \E k \in writer.voters : Prefix(writer.committed,store[k][Stream].history)
BothSurvivorsAfterLoss == (Scenario = "protocol" /\ pc >= 14) =>
    \A k \in {2,3} : Prefix(X,store[k][Stream].history)
BothSurvivorsAfterRepair == writer.repaired =>
    \A k \in {2,3} : Prefix(X,store[k][Stream].history)
DelayedAppendAlreadyCommitted == (Scenario = "handoff" /\ writer.tried) =>
    Len(writer.committed) <= writer.sealedEnd
RetentionReadCommitted == (Scenario = "retention" /\ pc = 20 /\ event.result.ok) =>
    LET page == event.result.value
        pos == event.request.pos
        upper == pos + event.request.max - 1
    IN /\ page.head <= Len(writer.committed)
       /\ page.records = SubSeq(writer.committed,pos,IF upper < page.head THEN upper ELSE page.head)
NoTrimReadWitness == ~(Scenario = "retention" /\ pc = 20
    /\ store[1][Stream].floor = 2 /\ store[2][Stream].floor = 2
    /\ event.before.floor = 1 /\ Len(event.before.history) = 2 /\ event.request.pos = 1
    /\ event.result.ok /\ event.result.value.records = X)
DiscardSafe == writer.discarded => writer.refused = Originals /\ ~writer.uncertain
CapacityDuplicate == (Scenario = "capacity" /\ pc \in {14,15,16,27}) =>
    event.result.ok /\ event.result.image.history = event.before.history
NoCapacityDiscardWitness == ~(Scenario = "capacity" /\ pc = 27 /\ writer.discarded
    /\ event.result.ok /\ event.result.image.history[2].payload = "replacement")
NoCapacityUncertainWitness == ~(Scenario = "capacity" /\ pc = 27 /\ writer.uncertain
    /\ ~writer.discarded /\ event.result.ok /\ event.result.image.history[2].payload = "pending")
NoTooLargeWitness == ~(Scenario = "capacity" /\ pc = 20 /\ writer.refused = Originals
    /\ event.result.value = "too-large")
NoDelayedAppendWitness == ~(writer.tried /\ writer.epoch = 2 /\ writer.committed = X
    /\ store[3][Stream].promised = 1 /\ event.result.ok)
NoProtocolWitness == ~(writer.epoch = 2 /\ writer.lost /\ writer.retried /\ writer.tried
    /\ wal.torn = Streams /\ writer.repaired /\ 4 \in writer.voters /\ writer.committed = XY /\ head.returned = 2)
NoNonWriterWitness == ~(head.mode = "non-writer" /\ head.returned = 2)
NoWalWitness == ~(wal.batched /\ wal.torn = Streams /\ Cardinality(wal.replies) = 2)

StaleRouteRefused ==
    (event.request.verb = "seal" /\ Live(event.before) /\
        event.request.origin # event.before.ensemble) =>
    ~event.result.ok /\ event.result.image = event.before /\ event.result.value = event.before.ensemble
OneEnsembleAuthority ==
    ~(Cardinality(OnRoute(OldEnsemble)) >= 2 /\ Cardinality(OnRoute(NewEnsemble)) >= 2)
LearnerAfterSurvivors == (pc = 26 /\ writer.repaired) => Installed = Survivors
LearnerCannotAppend == CheckRule("append") => ~event.before.learner
PublishedOnSurvivors == pc \in 20..25 => PreparedCount >= 2
ReplacementDurability ==
    writer.acknowledged > 0 =>
    Cardinality(Copies(SubSeq(writer.committed,1,writer.acknowledged))) >=
      (IF pc = 13 \/ pc \in 20..35 THEN 2 ELSE 1)
ReplacementCommittedPrefix == \A k \in writer.live :
    Prefix(Cut(store[k][Stream]),writer.committed)
ReplacementFencesOldAppends == pc = 16 => ~CheckRule("append")
ReplacementReadExact == CheckRule("read") =>
    LET page == event.result.value IN
      page.records = SubSeq(writer.committed,1,page.head)
NoSplitInstallWitness ==
    ~(pc = 24 /\ Cardinality(Installed) = 1 /\ writer.tried /\ writer.zombie /\
        Cardinality(OnRoute(OldEnsemble)) < 2 /\ Cardinality(OnRoute(NewEnsemble)) < 2)
NoReplacementRecoveryWitness ==
    ~(pc = 26 /\ writer.repaired /\ writer.tried /\ writer.zombie /\
        Cardinality(OnRoute(NewEnsemble)) = 3 /\ Cardinality(Copies(X)) = 3)
NoSecondLossWitness == ~(pc = 36 /\ writer.repaired /\ Cardinality(Copies(X)) = 2)
NoNewEnsembleWriteWitness ==
    ~(pc = 35 /\ writer.acknowledged = 2 /\ writer.tried /\ writer.zombie /\
        CheckRule("read") /\ event.result.value.head = 2)

\* Endgame invariants.
NoFork == \A a, b \in EEpochs : Prefix(Chosen(a),Chosen(b)) \/ Prefix(Chosen(b),Chosen(a))
\* What a verifier checks of a certified head (section 4.6 step 4), plus its root.
StatementOK(s,c) ==
    /\ s.link <= ChainTail(c)
    /\ s.digest = LinkDigest(c,s.link)
    /\ s.size <= ETail(c)
    /\ s.recs = SubSeq(RecsOf(c),1,s.size)
    /\ LinkAt(c,s.link) <= s.size
    /\ s.link < ChainTail(c) => s.size <= LinkAt(c,s.link+1)
HeadsConsistent == \A s \in signed : StatementOK(s,Committed)
SurvivorCertifiedCommitted == \A k \in EKeepers : StatementOK(ks[k].cert,Committed)
NoCommittedFenced == \A e \in EEpochs : \A i \in 1..ChosenLen(e) : Chosen(e)[i] \notin fenced
Holds(k,c,i) == Len(ks[k].log) >= i /\ ks[k].log[i] = c[i]
TwoCopiesAfterChange ==
    LET c == Committed IN
    \A j \in 1..Len(c) : IsReconf(c[j]) =>
        \A i \in 1..(j-1) : Cardinality({k \in Members(c[j].ens) : Holds(k,c,i)}) >= 2
\* Full history before effect (section 5.3): when Reconfigure enters the
\* writer's log, the joiner holds every entry before it, as its admission says.
JoinerHoldsHistory ==
    \A j \in 1..Len(ps[1].issued) : IsReconf(ps[1].issued[j]) => Len(votes[Spare][1]) >= j-1
NoReconfigureWitness == ~\E j, i \in 1..Len(Committed) :
    j < i /\ IsReconf(Committed[j]) /\ IsRec(Committed[i])
NoAdoptionWitness == ~\E i \in 1..ChosenLen(2) :
    IsLink(Chosen(2)[i]) /\ Chosen(2)[i].lk = "seal" /\ Chosen(2)[i].ens = Joined
NoPiggybackWitness == ~(ks[Spare].cert.link >= 1 /\ ks[Spare].cert.size >= 1)
NoFencedWitness == fenced = {}

\* ---------------------------------------------------------------------------
\* Unified kernel scenarios. KernelSpec is independent of the legacy Spec.
\* A keeper's cut indexes entries; its floor indexes records. Logs contain
\* ghost payloads to compare histories, while leaves and bodies describe what
\* the durable image can actually serve. Each successful Accept is durable.
\* ---------------------------------------------------------------------------
\* Reuse the endgame state variable so the legacy Spec needs no changes.
kernel == ks

KThree == <<1,2,3>>
KFive == <<1,2,3,4,5>>
KGen == IF Scenario = "five-keeper-2-2-1" THEN KFive ELSE KThree
KIds == 1..(Len(KGen) + IF Len(KGen) = 5 THEN 1 ELSE 2)
KFirst == <<1,2,4>>
KLast == <<1,5,4>>
KReturn == KThree
KQuorum(S,ens) == 2 * Cardinality(S \cap Members(ens)) > Len(ens)
Maximum(S) == CHOOSE m \in S : \A i \in S : i <= m
Min(a,b) == IF a <= b THEN a ELSE b

KBallot(e,id,p,t) == [epoch |-> e, identity |-> id, proposal |-> p, tenure |-> t]
KNone == KBallot(0,"","", "")
KW1 == KBallot(1,"writer","one","Writer")
KW2 == KBallot(2,"writer","two","Writer")
KW3 == KBallot(3,"writer","three","Writer")
KC2 == KBallot(2,"repair","two","Custody")
KC3 == KBallot(3,"repair","three","Custody")
KW4 == KBallot(4,"writer","four","Writer")
KOtherProposal == [KW2 EXCEPT !.proposal = "restart"]
KOtherTenure == [KW2 EXCEPT !.tenure = "Custody"]
KOtherIdentity == [KW2 EXCEPT !.identity = "other"]

KEntry(kind,e,proposal,tenure,value,ens) ==
    [kind |-> kind, epoch |-> e, proposal |-> proposal, tenure |-> tenure,
     value |-> value, ensemble |-> ens]
KSeal(b) == KEntry("seal",b.epoch,b.proposal,b.tenure,0,<<>>)
KRecord(value) == KEntry("record",0,"","",value,<<>>)
KMove(ens) == KEntry("move",0,"","",0,ens)
KEnd(size) == KEntry("end",0,"","",size,<<>>)
KPrefix(h,i) == SubSeq(h,1,i)
KRecords(h) == SelectSeq(h,LAMBDA x : x.kind = "record")
KHead(h) == Len(KRecords(h))
KEnded(h) == \E i \in 1..Len(h) : h[i].kind = "end"
KLastIndex(h,kind) == Maximum({0} \cup {i \in 1..Len(h) : h[i].kind = kind})
KGov(h) == LET i == KLastIndex(h,"move")
           IN IF i = 0 THEN KGen ELSE h[i].ensemble
KEpoch(h) == LET i == KLastIndex(h,"seal") IN IF i = 0 THEN 0 ELSE h[i].epoch

KZone(k) ==
    IF Len(KGen) = 3 THEN
        CASE k = 1 -> "a" [] k \in {2,5} -> "b" [] OTHER -> "c"
    ELSE
        CASE k \in {1,2} -> "a" [] k \in {3,4,6} -> "b" [] OTHER -> "c"
KZones == {"a","b","c"}
KInZone(ens,z) == {k \in Members(ens) : KZone(k) = z}
KDomains(ens) == \A z \in KZones : 2 * Cardinality(KInZone(ens,z)) < Len(ens)
KValid(h,i) ==
    LET x == h[i] p == KPrefix(h,i-1) e == KGov(p)
    IN CASE x.kind = "seal" -> x.epoch > KEpoch(p)
         [] x.kind = "record" -> ~KEnded(p) \/ Fault = "record-after-end"
         [] x.kind = "end" ->
              /\ ~KEnded(p) \/ Fault = "second-end"
              /\ x.value = KHead(p) \/ Fault = "end-ignores-size"
         [] x.kind = "move" ->
              /\ Len(x.ensemble) = Len(e)
              /\ Cardinality(Members(x.ensemble)) = Len(e)
              /\ Cardinality({j \in 1..Len(e) : e[j] # x.ensemble[j]}) = 1
              /\ KDomains(x.ensemble) \/ Fault = "domain-blind"

KOld == <<KSeal(KW1),KRecord(1)>>
KMovedOnce == Append(KOld,KMove(KFirst))
KMovedTwice == Append(KMovedOnce,KMove(KLast))
KCurrent == Append(KMovedTwice,KRecord(2))
KTerminal == Append(KOld,KEnd(KHead(KOld)))
KLeafSet(h,from,through) ==
    {<<i,KRecords(h)[i].value>> : i \in from..Min(KHead(h),through)}
KLeaves(h) == KLeafSet(h,1,KHead(h))
KImage(life,key,b,h,cut) ==
    [life |-> life, key |-> key, promised |-> b, synced |-> b, log |-> h, cut |-> cut,
     floor |-> 1, leaves |-> KLeaves(h), bodies |-> KLeaves(h), idle |-> 0]
KEmpty(life,key) == KImage(life,key,KNone,<<>>,0)
KLive(h,cut) == KImage("Live",1,KW1,h,cut)
KCut(p) == KPrefix(p.log,p.cut)
KQuiet == 2
KGuardNone == [kind |-> "None", ms |-> 0]
KGuardQuiet(ms) == [kind |-> "Quiet", ms |-> ms]
KRole(b) == IF b.tenure = "Writer" THEN "writer" ELSE "repairer"
KAuthorized(b,identity,role) == b.identity = identity /\ KRole(b) = role
KFenceAllows(p,b) == p.promised.epoch < b.epoch \/ p.promised = b
KGuardAllows(p,b,guard) ==
    \/ p.promised = KNone
    \/ p.promised = b /\
          (Fault # "guarded-retry-waits" \/ b.tenure # "Writer" \/ guard.kind = "None")
    \/ IF b.tenure = "Custody"
       THEN p.idle >= KQuiet \/ Fault = "no-quiet-guard"
       ELSE \/ guard.kind = "None"
            \/ p.idle >= IF Fault = "writer-raises-guard" THEN Max(KQuiet,guard.ms) ELSE guard.ms
            \/ Fault = "writer-ignores-guard"
            \/ Fault = "writer-clips-guard" /\ p.idle >= KQuiet
KPReply(p,b,identity,role,guard) ==
    CASE p.life # "Live" ->
            IF Fault = "departed-promises" /\ p.life \in {"Departed","Gone"}
            THEN "Promised" ELSE p.life
      [] ~KAuthorized(b,identity,role) -> "Unauthorized"
      [] ~(KFenceAllows(p,b) \/
           (Fault = "promise-ignores-proposal" /\ [b EXCEPT !.proposal = p.promised.proposal] = p.promised) \/
           (Fault = "promise-ignores-tenure" /\ [b EXCEPT !.tenure = p.promised.tenure] = p.promised) \/
           (Fault = "promise-ignores-identity" /\ [b EXCEPT !.identity = p.promised.identity] = p.promised)) -> "Fenced"
      [] ~KGuardAllows(p,b,guard) -> IF b.tenure = "Custody" THEN "Active" ELSE "Busy"
      [] OTHER -> "Promised"
KPromise(p,b,identity,role,guard) ==
    IF KPReply(p,b,identity,role,guard) # "Promised" THEN p
    \* Incorrectly granting an empty promise also installs an empty voting lane.
    ELSE IF p.life # "Live" THEN [KEmpty("Live",p.key) EXCEPT !.promised = b]
    ELSE [p EXCEPT !.promised = b, !.idle = 0]
KPromiseFor(p,b) == KPromise(p,b,b.identity,KRole(b),KGuardNone)
KPReplyFor(p,b) == KPReply(p,b,b.identity,KRole(b),KGuardNone)

KJoinReply(k,p,create) ==
    CASE p.life = "Gone" -> "Gone"
      [] p.life = "Departed" -> IF KEnded(KCut(p)) THEN "Ended" ELSE "Departed"
      [] p.life = "Live" -> IF create /\ KEnded(KCut(p)) THEN "Ended" ELSE "Joined"
      [] create /\ (k \notin Members(KGen) \/ p.key # 1) /\ Fault # "create-ignores-key" -> "NotMember"
      [] OTHER -> "Joined"
KJoin(k,p,create) ==
    IF p.life = "Absent" /\ KJoinReply(k,p,create) = "Joined"
    THEN KEmpty("Live",p.key) ELSE p

KDiscard(p,k,b) ==
    IF p.life = "Live" /\ KFenceAllows(p,b) /\
       k \notin Members(KGov(IF Fault = "discard-by-cut" THEN KCut(p) ELSE p.log))
    THEN [p EXCEPT !.life = "Departed", !.promised = b]
    ELSE p

KTrim(p,b,through) ==
    IF p.life = "Live" /\ p.promised = b /\ p.synced = b /\
       b.tenure = "Writer" /\ through <= KHead(KCut(p))
    THEN LET f == Max(p.floor,through+1)
         IN [p EXCEPT !.floor = f, !.bodies = @ \cap KLeafSet(p.log,f,KHead(p.log))]
    ELSE p

KAccepts(p,b,identity,role,h) ==
    /\ p.life = "Live"
    /\ KAuthorized(b,identity,role) \/ (Fault = "accept-ignores-transport" /\ KRole(b) = role)
    /\ p.promised = b \/ (Fault = "accept-epoch-identity-only" /\
                          p.promised.epoch = b.epoch /\ p.promised.identity = b.identity)
    /\ Prefix(IF p.synced = b THEN p.log ELSE KCut(p),h)
    /\ \A i \in 1..Len(h) : KValid(h,i)
    /\ b.tenure = "Custody" =>
          \E i \in 1..Len(h) :
              /\ h[i] = KSeal(b)
              /\ \A j \in (i+1)..Len(h) : h[j].kind = "move" \/ Fault = "custody-appends"
KInstall(p,b,h,cut,floor,material) ==
    LET f == Max(p.floor,floor)
    IN [p EXCEPT !.synced = b, !.log = h, !.cut = Max(p.cut,Min(cut,Len(h))),
                 !.floor = f, !.leaves = KLeaves(h) \cap material,
                 !.bodies = KLeafSet(h,f,KHead(h)) \cap material, !.idle = 0]
KComplete(p) ==
    /\ KLeafSet(p.log,1,p.floor-1) \subseteq p.leaves
    /\ KLeafSet(p.log,p.floor,KHead(p.log)) \subseteq p.bodies
KAccept(p,b,h,cut,floor,material) ==
    IF KAccepts(p,b,b.identity,KRole(b),h)
    THEN KInstall(p,b,h,cut,floor,material) ELSE p
KAcked(p,h) == p.life = "Live" /\ p.log = h /\
                 (KComplete(p) \/ Fault = "early-admission")

KEntryVotes(h,i,S) ==
    /\ KQuorum(S,KGov(KPrefix(h,i-1)))
    /\ h[i].kind = "move" => KQuorum(S,h[i].ensemble)
KCommitted(w,h) == \E c \in w.committed : Prefix(h,c)
\* The immutable chosen-prefix set stands for prior durable votes. A new
\* entry requires votes in this batch even when its prefix was already chosen.
KBatch(w,b,h,targets,cut,floor) ==
    LET accepted == {k \in targets : KAccepts(w.nodes[k],b,b.identity,KRole(b),h)}
        nodes == [k \in KIds |-> IF k \in accepted
                    THEN KInstall(w.nodes[k],b,h,cut,floor,KLeaves(h)) ELSE w.nodes[k]]
        chosen == {KPrefix(h,i) : i \in {j \in 1..Len(h) :
                       \A n \in 1..j : KCommitted(w,KPrefix(h,n)) \/ KEntryVotes(h,n,accepted)}}
    IN [w EXCEPT !.nodes = nodes, !.committed = @ \cup chosen]
KPublish(w,b,h,targets,floor) ==
    IF KCommitted(w,h) THEN KBatch(w,b,h,targets,Len(h),floor) ELSE w
KPublished(w,h,targets) ==
    KQuorum({k \in targets : KCut(w.nodes[k]) = h},KGov(h))

KState(nodes,committed,route) ==
    [nodes |-> nodes, committed |-> committed, route |-> route, pc |-> 0,
     known |-> KOld, seen |-> {}, promises |-> {}, issued |-> <<>>, result |-> <<>>,
     located |-> FALSE, reply |-> "", promise |-> KNone, verified |-> FALSE,
     before |-> KEmpty("Absent",1), after |-> KEmpty("Absent",1)]
KStart(h) ==
    KState([k \in KIds |-> IF k \in Members(KGen) THEN KLive(h,Len(h))
                           ELSE KEmpty("Absent",1)], {h}, "")
KGo(w,nextPc) == ks' = [w EXCEPT !.pc = nextPc]

\* Reachable post-move snapshots. The bridge has accepted links but might
\* not have received their publication cut. The final quorum accepted the
\* last record; only the reader scenario needs a published acknowledgement.
KRecoveryStart(route) ==
    LET published == Scenario = "stale-reader-after-move" \/ route = "locate"
        retired == route = "locate"
    IN [KState([k \in KIds |->
          CASE k = 1 -> KLive(KMovedTwice,IF retired THEN Len(KMovedTwice) ELSE Len(KOld))
            [] k = 2 -> IF retired THEN [KLive(KMovedTwice,Len(KMovedTwice)) EXCEPT !.life = "Departed"]
                        ELSE KLive(KMovedOnce,Len(KOld))
            [] k = 3 -> IF ~retired THEN KLive(KOld,Len(KOld))
                        ELSE IF Scenario = "departed-promises" THEN KEmpty("Gone",1)
                        ELSE [KLive(KMovedOnce,Len(KMovedOnce)) EXCEPT !.life = "Departed"]
            [] OTHER -> KLive(IF Scenario = "stale-reader-after-move" /\ k = 4
                               THEN Append(KCurrent,KRecord(3)) ELSE KCurrent,
                              IF published THEN Len(KCurrent) ELSE Len(KMovedTwice))],
        {KCurrent},route) EXCEPT !.known = IF route \in {"locate","expand"} THEN <<>> ELSE @]

KernelInit ==
    CASE Scenario = "stale-proposer" -> \E route \in {"locate","expand"} : ks = KRecoveryStart(route)
      [] Scenario = "departed-promises" -> ks = KRecoveryStart("locate")
      [] Scenario = "stale-reader-after-move" ->
           \E mode \in {"Acknowledged","Linearizable"} : ks = KRecoveryStart(mode)
      [] Scenario = "stale-discard" ->
           ks = KState([k \in KIds |-> IF k = 5 THEN KEmpty("Absent",1)
                     ELSE KLive(Append(KMovedOnce,KMove(KReturn)),Len(KMovedOnce))],
                     {KMovedOnce,Append(KMovedOnce,KMove(KReturn))},"")
      [] Scenario = "guarded-seal" ->
           \E mode \in {"shorter","longer"} : ks = [KStart(KOld) EXCEPT !.route = mode]
      [] OTHER -> ks = KStart(KOld)

KNamed(w,reports) ==
    {KGov(w.known)} \cup
    UNION {{h[i].ensemble : i \in {j \in (Len(w.known)+1)..Len(h) : h[j].kind = "move"}} :
           h \in {w.nodes[k].log : k \in reports}}
KTargets(w,reports) ==
    IF KQuorum(reports,KGov(w.known)) THEN UNION {Members(e) : e \in KNamed(w,reports)}
    ELSE Members(KGov(w.known))
KMajorities(w,reports) == \A e \in KNamed(w,reports) : KQuorum(reports,e)
KRankLE(a,b) ==
    a.synced.epoch < b.synced.epoch \/
    (a.synced.epoch = b.synced.epoch /\ Len(a.log) <= Len(b.log))

KCollectSeal ==
    /\ kernel.pc \in {0,1}
    /\ kernel.pc = 1 => Fault = "seal-skips-named"
    /\ \E k \in KTargets(kernel,kernel.promises) \ kernel.seen :
          LET p == kernel.nodes[k] q == KPromiseFor(p,KW2)
          IN ks' = [kernel EXCEPT !.seen = @ \cup {k}, !.nodes[k] = q,
               !.promises = IF KPReplyFor(p,KW2) = "Promised"
                            THEN @ \cup {k} ELSE @]
KLocateSeal ==
    /\ kernel.pc = 0 /\ ~kernel.located
    /\ KQuorum({k \in kernel.seen : kernel.nodes[k].life \in {"Departed","Gone"}},KGov(kernel.known))
    /\ \E k \in kernel.seen :
          LET p == kernel.nodes[k] h == KCut(p)
          IN /\ p.life = "Departed" /\ Len(h) > Len(kernel.known)
             /\ \E c \in kernel.committed : Prefix(h,c)
             /\ ks' = [kernel EXCEPT !.known = h, !.located = TRUE, !.seen = {}, !.promises = {}]
KElectSeal ==
    /\ kernel.pc = 0
    /\ IF Fault = "seal-skips-named" THEN KQuorum(kernel.promises,KGov(kernel.known))
       ELSE KMajorities(kernel,kernel.promises)
    /\ \E k \in kernel.promises :
          LET p == kernel.nodes[k]
          IN /\ \A j \in kernel.promises : KRankLE(kernel.nodes[j],p)
             /\ KGo([kernel EXCEPT !.issued = Append(p.log,KSeal(KW2))],1)
KFinishSeal ==
    /\ kernel.pc = 1
    /\ LET h == kernel.issued
           w == KBatch(kernel,KW2,h,kernel.promises,Len(kernel.known),1)
           pub == KPublish(w,KW2,h,kernel.promises,1)
       IN /\ h \in w.committed
          /\ KPublished(pub,h,kernel.promises)
          /\ KGo([pub EXCEPT !.result = h],2)
KRecoveryNext == KCollectSeal \/ KLocateSeal \/ KElectSeal \/ KFinishSeal

\* Observe obtains links even from beyond each local publication cut. The
\* returned view only uses published cuts. A separate proof round obtains a
\* quorum for that cut with durable leaves, after the writer has gone away.
KObserveNext ==
    \/ /\ kernel.pc = 0
       /\ \E k \in KTargets(kernel,kernel.seen) \ kernel.seen :
             /\ kernel.nodes[k].life = "Live"
             /\ ks' = [kernel EXCEPT !.seen = @ \cup {k}]
    \/ /\ kernel.pc = 0
       /\ IF Fault = "reader-skips-named" THEN KQuorum(kernel.seen,KGov(kernel.known))
          ELSE KMajorities(kernel,kernel.seen)
       /\ LET View(k) == IF Fault = "read-accepted-tail" THEN kernel.nodes[k].log ELSE KCut(kernel.nodes[k])
          IN \E k \in kernel.seen :
                /\ \A j \in kernel.seen : Len(View(j)) <= Len(View(k))
                /\ KGo([kernel EXCEPT !.result = View(k)],1)
    \/ /\ kernel.pc = 1
       /\ LET h == kernel.result
              shares == {k \in KIds : kernel.nodes[k].life = "Live" /\ KCut(kernel.nodes[k]) = h /\
                          KLeaves(h) \subseteq kernel.nodes[k].leaves}
          IN /\ KQuorum(shares,KGov(h))
             /\ KGo([kernel EXCEPT !.verified = TRUE],2)

KDiscardNext ==
    /\ kernel.pc = 0
    /\ LET before == kernel.nodes[3]
           after == KDiscard(before,3,KW1)
           removed == KDiscard(kernel.nodes[4],4,KW1)
       IN KGo([kernel EXCEPT !.before = before, !.after = after,
                    !.nodes[3] = after, !.nodes[4] = removed],1)

\* These bounded programs batch independent Accept deliveries to the listed
\* targets. The quorum check still charges each entry to its old and, for
\* a move, incoming ensemble. No batch can publish its own unchosen entry.
KLateAppendAt == KHead(KTerminal) + 2
KAppendRefusals(h,at) ==
    (IF KEnded(h) /\ at > KHead(h) THEN {"Ended"} ELSE {}) \cup
    (IF at > KHead(h)+1 THEN {"Conflict"} ELSE {})
KEndNext ==
    CASE kernel.pc = 0 ->
        \E size \in {KHead(KOld),KHead(KOld)+1} :
            LET h == Append(KOld,KEnd(size))
                targets == Members(KGen)
                w == KBatch(kernel,KW1,h,targets,Len(KOld),1)
                pub == KPublish(w,KW1,h,targets,1)
            IN KGo([pub EXCEPT !.reply = IF KPublished(pub,h,targets) THEN "Ok" ELSE "Conflict"],1)
      [] kernel.pc = 1 ->
        /\ KTerminal \in kernel.committed
        /\ KGo([kernel EXCEPT !.reply = KJoinReply(1,kernel.nodes[1],TRUE)],2)
      [] kernel.pc = 2 ->
        LET n == [k \in KIds |-> KPromiseFor([kernel.nodes[k] EXCEPT !.idle = KQuiet],KC2)]
            h == Append(KTerminal,KSeal(KC2))
            targets == Members(KGen)
            w == KBatch([kernel EXCEPT !.nodes = n],KC2,h,targets,Len(KTerminal),1)
            pub == KPublish(w,KC2,h,targets,1)
        IN /\ KPublished(pub,h,targets)
           /\ KGo(pub,3)
      [] kernel.pc = 3 ->
        LET h == Append(KTerminal,KSeal(KC2))
            p == KJoin(4,kernel.nodes[4],FALSE)
            q == KAccept(KPromiseFor(p,KC2),KC2,h,Len(h),1,KLeaves(h))
        IN /\ h \in kernel.committed /\ KAcked(q,h)
           /\ KGo([kernel EXCEPT !.nodes[4] = q],4)
      [] kernel.pc = 4 ->
        LET base == Append(KTerminal,KSeal(KC2))
        IN KGo(KBatch(kernel,KC2,Append(base,KMove(KFirst)),{1,2,4},Len(base),1),5)
      [] kernel.pc = 5 ->
        LET moved == Append(Append(KTerminal,KSeal(KC2)),KMove(KFirst))
            n == [k \in KIds |-> KPromiseFor(kernel.nodes[k],KW3)]
            h == Append(moved,KSeal(KW3))
            targets == {1,2,4}
            w == KBatch([kernel EXCEPT !.nodes = n],KW3,h,targets,Len(moved),1)
            pub == KPublish(w,KW3,h,targets,1)
        IN /\ moved \in kernel.committed
           /\ KPublished(pub,h,targets)
           /\ KGo([pub EXCEPT !.issued = h, !.result = h],6)
      [] kernel.pc = 6 ->
        /\ kernel.issued \in kernel.committed
        /\ \E x \in {KRecord(2),KEnd(KHead(KTerminal))} :
              KGo(KBatch(kernel,KW3,Append(kernel.issued,x),{1,2,4},Len(kernel.issued),1),7)
      [] kernel.pc = 7 ->
        KGo([kernel EXCEPT !.nodes[1] = KTrim(@,KW3,KHead(KTerminal))],8)
      [] kernel.pc = 8 ->
        \E refusal \in KAppendRefusals(kernel.issued,KLateAppendAt) \cup
                      (IF Fault = "end-spurious-refusal" THEN {"Full"} ELSE {}) :
            KGo([kernel EXCEPT !.reply = refusal],9)
      [] OTHER -> FALSE

KAnyMove(ens) ==
    IF Len(ens) = 5 THEN {<<6,2,3,4,5>>,<<1,2,6,4,5>>} ELSE {KFirst}
KLosses(ens) ==
    {KInZone(ens,z) : z \in KZones} \cup
    {S \in SUBSET Members(ens) : 2 * Cardinality(S) < Len(ens)}
KZoneNext ==
    CASE kernel.pc = 0 ->
        LET k == 6 p == KPromiseFor(KJoin(k,kernel.nodes[k],FALSE),KW1)
        IN KGo([kernel EXCEPT !.nodes[k] = KAccept(p,KW1,KOld,Len(KOld),1,KLeaves(KOld))],1)
      [] kernel.pc = 1 ->
        /\ KAcked(kernel.nodes[6],KOld)
        /\ \E ens \in KAnyMove(KGen) :
              LET h == Append(KOld,KMove(ens))
              IN KGo(KBatch([kernel EXCEPT !.issued = h],KW1,h,KIds,Len(KOld),1),2)
      [] kernel.pc = 2 ->
        /\ kernel.issued \in kernel.committed
        /\ \E lost \in KLosses(KGov(kernel.issued)) :
              LET nodes == [k \in KIds |-> IF k \in lost THEN KEmpty("Gone",kernel.nodes[k].key)
                                           ELSE kernel.nodes[k]]
                  h == Append(kernel.issued,KRecord(2))
              IN KGo(KBatch([kernel EXCEPT !.nodes = nodes, !.result = h],KW1,h,
                              KIds \ lost,Len(kernel.issued),1),3)
      [] OTHER -> FALSE

KLeafNext ==
    CASE kernel.pc = 0 ->
        KGo([kernel EXCEPT !.nodes[1] = KTrim(@,KW1,1),
                            !.nodes[2] = KTrim(@,KW1,1)],1)
      [] kernel.pc = 1 ->
        KGo([kernel EXCEPT !.nodes[4] = KPromiseFor(KJoin(4,@,FALSE),KW1)],2)
      [] kernel.pc = 2 ->
        LET source == kernel.nodes[1]
        IN \E material \in {source.leaves, {}} :
               LET learner == KAccept(kernel.nodes[4],KW1,KOld,Len(KOld),source.floor,material)
               IN KGo([kernel EXCEPT !.nodes[4] = learner,
                       !.reply = IF KAcked(learner,KOld) THEN "Accepted" ELSE "Unavailable"],3)
      [] kernel.pc = 3 ->
        /\ kernel.reply = "Accepted"
        /\ LET h == Append(KOld,KMove(KFirst))
                  targets == {1,2,4}
           IN KGo(KBatch([kernel EXCEPT !.issued = h],KW1,h,targets,Len(KOld),2),4)
      [] OTHER -> FALSE

KBallotNext ==
    CASE kernel.pc = 0 ->
        LET n == [kernel.nodes EXCEPT ![1] = KPromiseFor(@,KW2),
                                      ![2] = KPromiseFor([@ EXCEPT !.idle = KQuiet],KC3),
                                      ![3] = KPromiseFor(@,KW4)]
        IN KGo([kernel EXCEPT !.nodes = n],1)
      [] kernel.pc = 1 ->
        \E b \in {KOtherProposal,KOtherTenure,KOtherIdentity} :
           LET p == [kernel.nodes[1] EXCEPT !.idle = KQuiet] q == KPromiseFor(p,b)
           IN KGo([kernel EXCEPT !.nodes[1] = q, !.before = p, !.after = q,
                    !.reply = KPReplyFor(p,b)],2)
      [] kernel.pc = 2 ->
        \E b \in {KW2,KOtherProposal,KOtherTenure} :
           LET identity == IF b = KW2 THEN "other" ELSE b.identity
               p == kernel.nodes[1] h == Append(KOld,KSeal(b))
           IN KGo([kernel EXCEPT !.reply =
                   IF KAccepts(p,b,identity,KRole(b),h) THEN "Accepted" ELSE "Refused"],3)
      [] kernel.pc = 3 ->
        LET p == kernel.nodes[1] q == kernel.nodes[2]
        IN /\ KQuorum({1,2},KGen)
           /\ KPReplyFor(p,KW1) = "Fenced"
           /\ KPReplyFor(q,KW1) = "Fenced"
           /\ KGo([kernel EXCEPT !.promise = IF Fault = "fence-echoes-request" THEN KW1
                         ELSE IF p.promised.epoch > q.promised.epoch THEN p.promised ELSE q.promised],4)
      [] kernel.pc = 4 ->
        LET p == [kernel.nodes[1] EXCEPT !.idle = KQuiet-1] q == KPromiseFor(p,KC3)
        IN KGo([kernel EXCEPT !.before = p, !.after = q, !.nodes[1] = q,
                  !.reply = KPReplyFor(p,KC3)],5)
      [] kernel.pc = 5 ->
        LET p == [kernel.nodes[1] EXCEPT !.idle = KQuiet] q == KPromiseFor(p,KC3)
        IN KGo([kernel EXCEPT !.nodes[1] = q],6)
      [] kernel.pc = 6 ->
        LET p == kernel.nodes[1] learner == KJoin(4,kernel.nodes[4],FALSE)
        IN /\ KPReplyFor(p,KC3) = "Promised"
           /\ KPReplyFor(learner,KC3) = "Promised"
           /\ KGo([kernel EXCEPT !.nodes[4] = KPromiseFor(learner,KC3)],7)
      [] kernel.pc = 7 ->
        LET h == Append(Append(KOld,KSeal(KC3)),KRecord(2))
        IN KGo([kernel EXCEPT !.reply =
                  IF KAccepts(kernel.nodes[1],KC3,KC3.identity,KRole(KC3),h)
                  THEN "Accepted" ELSE "Refused"],8)
      [] OTHER -> FALSE

\* The append quorum intersects the contender's earlier quiet round at 2.
\* The request can ask for less or more time than the custody interval.
KWriterGuard == KGuardQuiet(IF kernel.route = "shorter" THEN KQuiet-1 ELSE KQuiet+2)
KGuardedReply(p) == KPReply(p,KW2,KW2.identity,KRole(KW2),KWriterGuard)
KGuardedPromise(p) == KPromise(p,KW2,KW2.identity,KRole(KW2),KWriterGuard)
KGuardedSealNext ==
    CASE kernel.pc = 0 ->
        LET n == [k \in KIds |-> [kernel.nodes[k] EXCEPT !.idle = KWriterGuard.ms]]
        IN KGo([kernel EXCEPT !.nodes = n, !.seen = {2,3}],1)
      [] kernel.pc = 1 ->
        LET h == Append(KOld,KRecord(2))
            w == KBatch(kernel,KW1,h,{1,2},Len(KOld),1)
            pub == KPublish(w,KW1,h,{1,2},1)
        IN /\ KPublished(pub,h,{1,2})
           /\ KGo([pub EXCEPT !.result = h],2)
      [] kernel.pc = 2 ->
        LET p == [kernel.nodes[2] EXCEPT !.idle = KWriterGuard.ms-1]
            q == kernel.nodes[3]
        IN KGo([kernel EXCEPT !.nodes[2] = KGuardedPromise(p),
                   !.nodes[3] = KGuardedPromise(q), !.reply = KGuardedReply(p),
                   !.promises = {k \in kernel.seen : KGuardedReply(IF k = 2 THEN p ELSE q) = "Promised"}],3)
      [] kernel.pc = 3 ->
        LET p == [kernel.nodes[2] EXCEPT !.idle = KWriterGuard.ms]
        IN KGo([kernel EXCEPT !.nodes[2] = KGuardedPromise(p), !.reply = KGuardedReply(p),
                   !.promises = IF KGuardedReply(p) = "Promised" THEN @ \cup {2} ELSE @],4)
      [] kernel.pc = 4 ->
        /\ KQuorum(kernel.promises,KGen)
        /\ \E k \in kernel.promises :
               LET h == Append(kernel.nodes[k].log,KSeal(KW2))
                   w == KBatch(kernel,KW2,h,kernel.promises,Len(KOld),1)
                   pub == KPublish(w,KW2,h,kernel.promises,1)
               IN /\ \A j \in kernel.promises : KRankLE(kernel.nodes[j],kernel.nodes[k])
                  /\ KPublished(pub,h,kernel.promises)
                  /\ KGo([pub EXCEPT !.issued = h],5)
      [] kernel.pc = 5 ->
        LET learner == KJoin(4,kernel.nodes[4],FALSE)
        IN KGo([kernel EXCEPT !.nodes[4] = KGuardedPromise(learner),
                   !.reply = KGuardedReply(kernel.nodes[2])],6)
      [] OTHER -> FALSE

\* The first Holder can reach only keeper 3 after a higher ballot fences its
\* majority. A later seal can adopt a durable minority suffix from keeper 3.
KPending == Append(KOld,KRecord(2))
KWithholdNext ==
    CASE kernel.pc = 0 ->
        \E unanswered \in BOOLEAN :
            LET p == kernel.nodes[3]
                q == IF unanswered THEN KAccept(p,KW1,KPending,Len(KOld),1,KLeaves(KPending)) ELSE p
            IN KGo([kernel EXCEPT !.nodes[3] = q, !.seen = IF unanswered THEN {3} ELSE {}],1)
      [] kernel.pc = 1 ->
        LET n == [kernel.nodes EXCEPT ![1] = KPromiseFor(@,KW2), ![2] = KPromiseFor(@,KW2)]
            refused == {k \in {1,2} : KPReplyFor(n[k],KW1) = "Fenced"}
        IN /\ KQuorum(refused,KGen)
           /\ KGo([kernel EXCEPT !.nodes = n,
                       !.reply = IF kernel.seen = {} \/ Fault = "fence-in-flight"
                                 THEN "Fenced" ELSE "Unavailable"],2)
      [] kernel.pc = 2 ->
        LET p == kernel.nodes[3]
            q == IF kernel.reply = "Fenced" /\ Fault = "no-withhold"
                 THEN KAccept(p,KW1,KPending,Len(KOld),1,KLeaves(KPending)) ELSE p
        IN KGo([kernel EXCEPT !.nodes[3] = q],3)
      [] kernel.pc = 3 ->
        LET targets == {2,3}
            n == [kernel.nodes EXCEPT ![3] = KPromiseFor(@,KW2)]
        IN /\ \A k \in targets : n[k].promised = KW2
           /\ \E k \in targets :
                /\ \A j \in targets : KRankLE(n[j],n[k])
                /\ KGo([kernel EXCEPT !.nodes = n, !.issued = Append(n[k].log,KSeal(KW2))],4)
      [] kernel.pc = 4 ->
        LET h == kernel.issued
            targets == {2,3}
            w == KBatch(kernel,KW2,h,targets,Len(KOld),1)
            pub == KPublish(w,KW2,h,targets,1)
        IN /\ KPublished(pub,h,targets)
           /\ KGo(pub,5)
      [] OTHER -> FALSE

KWipeNext ==
    CASE kernel.pc = 0 ->
        \E lost \in {{1},{1,2}} :
           KGo([kernel EXCEPT !.seen = lost, !.nodes =
                 [k \in KIds |-> IF k \notin lost THEN kernel.nodes[k]
                  ELSE KEmpty("Absent",IF Fault = "wipe-keeps-key" THEN 1 ELSE 2)]],1)
      [] kernel.pc = 1 ->
        KGo([kernel EXCEPT !.nodes = [k \in KIds |-> IF k \in Members(KGen)
                  THEN KJoin(k,kernel.nodes[k],TRUE) ELSE kernel.nodes[k]]],2)
      [] kernel.pc = 2 ->
        \* Genesis requests address its keeper slots. Successful Create
        \* enrollment is the boundary that binds each slot to its key.
        LET fresh == {k \in kernel.seen : kernel.nodes[k].life = "Live"}
            retained == Members(KGen) \ kernel.seen
            targets == IF KQuorum(fresh,KGen) THEN fresh ELSE retained
            h == IF KQuorum(fresh,KGen) THEN <<KSeal(KW2),KRecord(2)>>
                 ELSE Append(KOld,KSeal(KW2))
            n == [k \in KIds |-> IF k \in targets THEN KPromiseFor(kernel.nodes[k],KW2) ELSE kernel.nodes[k]]
            w == KBatch([kernel EXCEPT !.nodes = n, !.result = h],KW2,h,targets,0,1)
            pub == KPublish(w,KW2,h,targets,1)
        IN KGo([pub EXCEPT !.reply = IF KPublished(pub,h,targets) THEN "Ok" ELSE "Unavailable"],3)
      [] OTHER -> FALSE

\* After GST two keepers remain responsive, and there is no competing seal.
\* The spare becomes silent during a subsequent move. Expiry aborts that
\* move, and the same holder can then append without any new promise.
KFairPromises ==
    /\ kernel.pc = 0
    /\ \E k \in {1,2} \ kernel.promises :
          KGo([kernel EXCEPT !.promises = @ \cup {k},
                              !.nodes[k] = KPromiseFor(@,KW2)],0)
KFairSeal ==
    /\ kernel.pc = 0 /\ KQuorum(kernel.promises,KGen)
    /\ LET h == Append(KOld,KSeal(KW2))
           w == KBatch(kernel,KW2,h,kernel.promises,Len(KOld),1)
           pub == KPublish(w,KW2,h,kernel.promises,1)
       IN /\ h \in w.committed
          /\ KPublished(pub,h,kernel.promises)
          /\ KGo([pub EXCEPT !.issued = h],1)
KFairMove ==
    /\ kernel.pc = 1
    /\ KGo([kernel EXCEPT !.reply = "WaitingForLearner"],2)
KFairAbort ==
    /\ kernel.pc = 2 /\ kernel.reply = "WaitingForLearner"
    /\ KGo([kernel EXCEPT !.reply = "Aborted"],3)
KFairAppend ==
    /\ kernel.pc = 3
    /\ LET h == Append(kernel.issued,KRecord(2))
       IN KGo(KBatch(kernel,KW2,h,kernel.promises,Len(kernel.issued),1),4)

KernelNext ==
    CASE Scenario \in {"stale-proposer","departed-promises"} -> KRecoveryNext
      [] Scenario = "end-then-repair" -> KEndNext
      [] Scenario = "five-keeper-2-2-1" -> KZoneNext
      [] Scenario = "ballot-promises" -> KBallotNext
      [] Scenario = "guarded-seal" -> KGuardedSealNext
      [] Scenario = "withhold-fenced" -> KWithholdNext
      [] Scenario = "leaves-below-floor" -> KLeafNext
      [] Scenario = "stale-reader-after-move" -> KObserveNext
      [] Scenario = "stale-discard" -> KDiscardNext
      [] Scenario = "wipe-then-recreate" -> KWipeNext
      [] Scenario = "weak-fairness" -> KFairPromises \/ KFairSeal \/ KFairMove \/ KFairAbort \/ KFairAppend

KernelVars == <<ks,legacy,ps,votes,signed,fenced>>
KernelSpec ==
    /\ KernelInit /\ LegacyInit /\ ps = 0 /\ votes = 0 /\ signed = {} /\ fenced = {}
    /\ [][KernelNext /\ UNCHANGED <<legacy,ps,votes,signed,fenced>>]_KernelVars
KernelFairSpec ==
    /\ KernelSpec
    /\ WF_ks(KFairPromises)
    /\ Fault # "unfair-seal" => WF_ks(KFairSeal)
    /\ WF_ks(KFairMove)
    /\ Fault # "unfair-abort" => WF_ks(KFairAbort)
    /\ WF_ks(KFairAppend)

KernelSealCompletes == <>(kernel.pc >= 1)
KernelMoveAborts == <>(kernel.pc >= 3 /\ kernel.reply = "Aborted")
KernelAppendResumes == <>(kernel.pc = 4 /\ Append(kernel.issued,KRecord(2)) \in kernel.committed)

KernelNoFork ==
    \A a,b \in kernel.committed : Prefix(a,b) \/ Prefix(b,a)
KernelKeeperCuts ==
    \A k \in KIds : KCommitted(kernel,KCut(kernel.nodes[k]))
KernelSealCovers ==
    kernel.pc = 2 => Prefix(KCurrent,kernel.result)
KernelEndIsTerminal ==
    \A h \in kernel.committed : \A i \in 1..Len(h) :
        h[i].kind = "end" =>
            /\ h[i].value = KHead(h)
            /\ \A j \in (i+1)..Len(h) : h[j].kind \in {"seal","move"}
KernelEndRefusalLegal ==
    kernel.pc = 9 => kernel.reply \in KAppendRefusals(kernel.issued,KLateAppendAt)
KernelZoneSurvives ==
    \A h \in kernel.committed :
        \A lost \in KLosses(KGov(h)) : KQuorum(Members(KGov(h)) \ lost,KGov(h))
KernelZoneCanWrite ==
    kernel.pc = 3 => kernel.result \in kernel.committed
KernelPromiseStable ==
    kernel.pc = 2 => kernel.reply = "Fenced" /\ kernel.before = kernel.after
KernelAcceptBound == kernel.pc = 3 => kernel.reply = "Refused"
KernelFenceWitnessed ==
    kernel.pc = 4 => kernel.promise = KC3 /\ kernel.promise.epoch >= KW1.epoch
KernelCustodyQuiet ==
    kernel.pc = 5 => kernel.reply = "Active" /\ kernel.before = kernel.after
KernelCustodyConfined == kernel.pc = 8 => kernel.reply = "Refused"
KernelGuardedWriterNotFenced ==
    kernel.pc = 3 =>
        /\ kernel.reply = "Busy"
        /\ kernel.nodes[2].promised = KW1
        /\ ~KQuorum(kernel.promises,KGen)
        /\ KQuorum({k \in KIds : kernel.nodes[k].promised = KW1},KGen)
KernelGuardedReady ==
    kernel.pc = 4 => kernel.reply = "Promised" /\ KQuorum(kernel.promises,KGen)
KernelGuardedSealCovers == kernel.pc >= 5 => Prefix(kernel.result,kernel.issued)
KernelGuardedRetry ==
    kernel.pc = 6 => kernel.reply = "Promised" /\ kernel.nodes[4].promised = KW2
KernelNoCommittedFenced == kernel.reply = "Fenced" => ~KCommitted(kernel,KPending)
KernelJoinerHoldsHistory ==
    (kernel.pc = 3 /\ kernel.reply = "Accepted") \/ kernel.pc = 4 =>
        /\ Prefix(KOld,kernel.nodes[4].log)
        /\ KComplete(kernel.nodes[4])
        /\ kernel.nodes[4].floor = 2
        /\ KLeafSet(KOld,1,1) \subseteq kernel.nodes[4].leaves
        /\ kernel.nodes[4].bodies \cap KLeafSet(KOld,1,1) = {}
KernelReadCommitted ==
    kernel.pc >= 1 => \E h \in kernel.committed : Prefix(kernel.result,h)
KernelReadCoversAck == kernel.pc >= 1 => KHead(kernel.result) >= KHead(KCurrent)
KernelLinearizableCut ==
    (kernel.pc >= 1 /\ kernel.route = "Linearizable") => kernel.result = KCurrent
KernelDiscardOnlyRemoved ==
    (kernel.pc = 1 /\ kernel.after.life = "Departed") =>
        3 \notin Members(KGov(kernel.before.log))
KernelWipeIsUnavailable ==
    (kernel.pc = 3 /\ Cardinality(kernel.seen) = 2) =>
        kernel.reply = "Unavailable" /\ kernel.result \notin kernel.committed

NoKernelStaleSeal ==
    ~(kernel.pc = 2 /\ kernel.located /\ Prefix(KCurrent,kernel.result))
NoKernelSealExpansion ==
    ~(kernel.pc = 2 /\ ~kernel.located /\ {4,5} \cap kernel.promises # {} /\
      Prefix(KCurrent,kernel.result))
NoKernelDepartedRefusal ==
    ~(kernel.pc = 0 /\ {2,3} \subseteq kernel.seen /\ kernel.promises = {} /\
      kernel.nodes[2].life = "Departed" /\ kernel.nodes[3].life = "Gone")
NoKernelEndRepair ==
    ~(kernel.pc = 8 /\ kernel.reply = "Ended" /\ KHead(kernel.result) = 1 /\
      KEnded(kernel.result) /\ KGov(kernel.result) = KFirst /\ kernel.nodes[1].floor = 2)
NoKernelEndConflict ==
    ~(kernel.pc = 9 /\ kernel.reply = "Conflict" /\ KEnded(kernel.issued))
NoKernelWrongEndRefused ==
    ~(kernel.pc = 1 /\ kernel.reply = "Conflict" /\
      \A h \in kernel.committed : Prefix(h,KOld))
NoKernelZoneMove ==
    ~(kernel.pc = 3 /\ kernel.result \in kernel.committed /\
      kernel.nodes[1].life = "Gone" /\ kernel.nodes[2].life = "Gone")
NoKernelFullBallot ==
    ~(kernel.pc = 8 /\ kernel.promise = KC3 /\ kernel.nodes[3].promised.epoch = KC3.epoch+1 /\
      kernel.nodes[1].promised = KC3 /\ kernel.nodes[4].promised = KC3)
KGuardedSealReturned ==
    /\ kernel.pc = 6 /\ kernel.issued = Append(kernel.result,KSeal(KW2))
    /\ KPublished(kernel,kernel.issued,kernel.promises)
    /\ kernel.reply = "Promised" /\ kernel.nodes[4].promised = KW2
NoKernelShortGuardSeal == ~(kernel.route = "shorter" /\ KGuardedSealReturned)
NoKernelLongGuardSeal == ~(kernel.route = "longer" /\ KGuardedSealReturned)
NoKernelFencedWithheld ==
    ~(kernel.pc = 5 /\ kernel.reply = "Fenced" /\ ~KCommitted(kernel,KPending))
NoKernelUncertainAdopted ==
    ~(kernel.pc = 5 /\ kernel.reply = "Unavailable" /\ KCommitted(kernel,KPending))
NoKernelLeafMove ==
    ~(kernel.pc = 4 /\ kernel.issued \in kernel.committed /\
      kernel.nodes[4].floor = 2 /\ KLeafSet(KOld,1,1) \subseteq kernel.nodes[4].leaves)
NoKernelLeafRefusal ==
    ~(kernel.pc = 3 /\ kernel.reply = "Unavailable" /\ kernel.nodes[4].leaves = {})
NoKernelVerifiedRead ==
    ~(kernel.pc = 2 /\ kernel.route = "Acknowledged" /\ kernel.verified /\ kernel.result = KCurrent)
NoKernelFreshHead ==
    ~(kernel.pc = 1 /\ kernel.route = "Linearizable" /\ kernel.result = KCurrent)
NoKernelStaleDiscard ==
    ~(kernel.pc = 1 /\ kernel.before.cut < Len(kernel.before.log) /\
      kernel.after = kernel.before /\ kernel.nodes[4].life = "Departed")
NoKernelWipeRecreate ==
    ~(kernel.pc = 3 /\ kernel.seen = {1} /\ KPublished(kernel,kernel.result,{2,3}) /\
      kernel.nodes[1].life = "Absent" /\ kernel.nodes[1].key = 2)
NoKernelFairProgress == ~(kernel.pc = 4 /\ Append(kernel.issued,KRecord(2)) \in kernel.committed)
=============================================================================
