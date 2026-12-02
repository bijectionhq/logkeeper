------------------------------ MODULE Custody ------------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS Scenario, Fault, Writer
VARIABLES members, promised, idle, attempted, closed, phase, moved, records,
          links, custodySeals, earlyFence, staleCommit, writerEpoch

vars == <<members, promised, idle, attempted, closed, phase, moved, records,
          links, custodySeals, earlyFence, staleCommit, writerEpoch>>

(* 1 is lost, 2 is quarantined. They retain their slots until separately repaired. *)
Original == 1..5
Lost == {1}
Quarantined == {2}
Failed == Lost \cup Quarantined
Spares == {6, 7}
Keepers == Original \cup Spares
Repairers == 1..2
Quiet == 2
MaxLinks == 4
WriterBallot == 1
RTDBBallot == 9
Alive == Keepers \ Failed
NoSpare == Scenario = "no-spare"
Quorum(q) ==
    /\ q \subseteq members \cap Alive
    /\ Cardinality(q) = 3

AllIdle(q) == \A k \in q : idle[k] >= Quiet
NoActiveCopy == AllIdle(members \cap Alive)

Init ==
    /\ members = Original
    /\ promised = [k \in Keepers |-> IF k \in Original THEN WriterBallot ELSE 0]
    /\ idle = [k \in Keepers |-> 0]
    /\ attempted = [r \in Repairers |-> 0]
    /\ closed = [r \in Repairers |-> FALSE]
    /\ phase = 0
    /\ moved = {}
    /\ records = 0
    /\ links = 0
    /\ custodySeals = 0
    /\ earlyFence = FALSE
    /\ staleCommit = FALSE
    /\ writerEpoch = WriterBallot

Tick(k) ==
    /\ k \in members
    /\ idle[k] < Quiet
    /\ idle' = [idle EXCEPT ![k] = @ + 1]
    /\ UNCHANGED <<members, promised, attempted, closed, phase, moved, records,
                   links, custodySeals, earlyFence, staleCommit, writerEpoch>>

Restart(k) ==
    /\ k \in members
    /\ idle[k] # 0
    /\ idle' = [idle EXCEPT ![k] = 0]
    /\ UNCHANGED <<members, promised, attempted, closed, phase, moved, records,
                   links, custodySeals, earlyFence, staleCommit, writerEpoch>>

WriterStep(q, append) ==
    /\ Writer
    /\ Quorum(q)
    /\ \A k \in q : promised[k] = writerEpoch
    /\ IF append THEN records = 0 /\ records' = 1 ELSE records' = records
    /\ idle' = [k \in Keepers |-> IF k \in q THEN 0 ELSE idle[k]]
    /\ staleCommit' = (staleCommit \/ (append /\ custodySeals # 0 /\ writerEpoch = WriterBallot))
    /\ UNCHANGED <<members, promised, attempted, closed, phase, moved,
                   links, custodySeals, earlyFence, writerEpoch>>

(* Probe and promise are separate so a writer can act between them. The ballot
   sees any prior promise on the usable members, including accepted custody. *)
Probe(r) ==
    /\ phase = 0
    /\ moved # Failed
    /\ writerEpoch = WriterBallot
    /\ attempted[r] = 0
    /\ ~closed[r]
    /\ (~NoSpare \/ Fault = "seal-before-spare")
    /\ NoActiveCopy
    /\ attempted' = [attempted EXCEPT ![r] = 2 + r + 2 * Cardinality(moved)]
    /\ UNCHANGED <<members, promised, idle, closed, phase, moved, records,
                   links, custodySeals, earlyFence, staleCommit, writerEpoch>>

Grant(r, k) ==
    LET ballot == attempted[r]
    IN /\ phase = 0
       /\ ballot # 0
       /\ k \in members \cap Alive
       /\ promised[k] < ballot
       /\ (idle[k] >= Quiet \/ Fault = "no-guard")
       /\ promised' = [promised EXCEPT ![k] = ballot]
       /\ idle' = [idle EXCEPT ![k] = 0]
       /\ earlyFence' = (earlyFence \/ idle[k] < Quiet)
       /\ UNCHANGED <<members, attempted, closed, phase, moved, records,
                      links, custodySeals, staleCommit, writerEpoch>>

SealDone(r) ==
    LET ballot == attempted[r]
    IN /\ phase = 0
       /\ ballot # 0
       /\ \E q \in SUBSET Alive : Quorum(q) /\ \A k \in q : promised[k] = ballot
       /\ attempted' = [attempted EXCEPT ![r] = 0]
       /\ phase' = ballot
       /\ links' = links + 1
       /\ custodySeals' = custodySeals + 1
       /\ UNCHANGED <<members, promised, idle, closed, moved, records,
                      earlyFence, staleCommit, writerEpoch>>

Replace(ballot) ==
    /\ ~NoSpare
    /\ \E removed \in Failed \ moved, spare \in Spares \ members :
         LET next == (members \ {removed}) \cup {spare}
         IN /\ members' = next
            /\ promised' = [promised EXCEPT ![spare] = ballot]
            /\ idle' = [idle EXCEPT ![spare] = 0]
            /\ moved' = moved \cup {removed}
    /\ links' = links + 1
    /\ phase' = 0
    /\ attempted' = [r \in Repairers |-> 0]
    /\ closed' = [r \in Repairers |-> FALSE]
    /\ UNCHANGED <<records, custodySeals, earlyFence, staleCommit, writerEpoch>>

FinishMove ==
    /\ phase # 0
    /\ Replace(phase)

WriterMove(q) ==
    /\ Writer
    /\ phase = 0
    /\ Quorum(q)
    /\ \A k \in q : promised[k] = writerEpoch
    /\ Replace(writerEpoch)

(* A competing consumer opens a higher Writer ballot once the seal is visible.
   A repairer seeing that fence closes its attempt without a higher retry. *)
Retake(q) ==
    /\ Writer
    /\ phase # 0
    /\ writerEpoch = WriterBallot
    /\ Quorum(q)
    /\ promised' = [k \in Keepers |-> IF k \in q THEN RTDBBallot ELSE promised[k]]
    /\ idle' = [k \in Keepers |-> IF k \in q THEN 0 ELSE idle[k]]
    /\ writerEpoch' = RTDBBallot
    /\ phase' = 0
    /\ closed' = [r \in Repairers |-> TRUE]
    /\ UNCHANGED <<members, attempted, moved, records, links, custodySeals, earlyFence, staleCommit>>

Escalate(r, q) ==
    /\ Fault = "repair-escalates"
    /\ writerEpoch = RTDBBallot
    /\ closed[r]
    /\ Quorum(q)
    /\ AllIdle(q)
    /\ promised' = [k \in Keepers |-> IF k \in q THEN RTDBBallot + 1 ELSE promised[k]]
    /\ closed' = [closed EXCEPT ![r] = FALSE]
    /\ UNCHANGED <<members, idle, attempted, phase, moved, records, links, custodySeals,
                   earlyFence, staleCommit, writerEpoch>>

CustodyAppend ==
    /\ Fault = "custody-append"
    /\ phase # 0
    /\ records' = 2
    /\ UNCHANGED <<members, promised, idle, attempted, closed, phase, moved,
                   links, custodySeals, earlyFence, staleCommit, writerEpoch>>

RepairPass ==
    \/ \E r \in Repairers : Probe(r) \/ SealDone(r)
    \/ \E r \in Repairers, k \in Alive : Grant(r, k)

WriterAction == \E q \in SUBSET Alive : WriterStep(q, TRUE) \/ WriterStep(q, FALSE) \/ Retake(q)

Actions ==
    \/ \E k \in Alive : Tick(k)
    \/ \E k \in Alive : Writer /\ Scenario # "fair-writer" /\ Restart(k)
    \/ WriterAction
    \/ \E q \in SUBSET Alive : WriterMove(q)
    \/ RepairPass
    \/ FinishMove
    \/ \E r \in Repairers, q \in SUBSET Alive : Escalate(r, q)
    \/ CustodyAppend

(* The fair scenario stops at restoration. The safety scenarios still
   explore confirmations, retakes and restarts after the last move. *)
CanStep == Scenario # "fair-writer" \/ moved # Failed
Next == CanStep /\ Actions

Fairness ==
    /\ \A k \in Alive : WF_vars(CanStep /\ Tick(k))
    /\ WF_vars(RepairPass)
    /\ WF_vars(FinishMove)
    /\ (Scenario = "fair-writer" =>
          WF_vars(CanStep /\ WriterAction) /\ WF_vars(CanStep /\ (\E q \in SUBSET Alive : WriterMove(q))))

Spec == Init /\ [][Next]_vars /\ (IF Fault = "no-fairness" THEN TRUE ELSE Fairness)

CustodyFencesOnlyQuiet == ~earlyFence
CustodyConfined == records <= 1
NoFencedCommitted == ~staleCommit
NoRepairDuel == \A k \in Keepers : promised[k] <= RTDBBallot
ChainBound == links <= MaxLinks /\ (NoSpare => links = 0)
Restored == <>(moved = Failed)
=============================================================================
