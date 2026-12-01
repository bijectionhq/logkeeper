----------------------------- MODULE RecoveryBallot -----------------------------
EXTENDS Integers, FiniteSets

CONSTANTS Scenario, IgnoreAccepted, IgnoreCut
VARIABLES promises, votes, proposals, chosen, published, observed, now, owner, rejected

Voters == 1..3
Ballots == 1..3
Values == {"data", "renewal"}
Empty == "empty"
NoVote == [ballot |-> 0, value |-> Empty]
Renewal == [ballot |-> 1, value |-> "renewal"]
Alive == IF Scenario = "publisher_lost" THEN {2, 3} ELSE Voters
State == <<promises, votes, proposals, chosen, published, observed, now, owner, rejected>>

Init ==
    /\ promises = [v \in Voters |-> 1]
    /\ proposals = [b \in Ballots |-> IF b = 1 THEN "renewal" ELSE Empty]
    /\ votes = [v \in Voters |->
         IF Scenario = "publisher_lost" /\ v \in {1, 2} THEN Renewal ELSE NoVote]
    /\ chosen = IF Scenario = "publisher_lost" THEN {"renewal"} ELSE {}
    /\ published = IF Scenario = "publisher_lost" THEN {1} ELSE {}
    /\ observed = -1
    /\ now = 0
    /\ owner = 1
    /\ rejected = FALSE

Prepare(v, b) ==
    /\ owner = 1
    /\ v \in Alive
    /\ promises[v] < b
    /\ promises' = [promises EXCEPT ![v] = b]
    /\ UNCHANGED <<votes, proposals, chosen, published, observed, now, owner, rejected>>

Recover(b, q, fallback) ==
    LET incoming == {votes[v] : v \in q}
        highest == CHOOSE r \in incoming : \A s \in incoming : s.ballot <= r.ballot
    IN
    /\ owner = 1
    /\ b > 1
    /\ q \subseteq Alive
    /\ Cardinality(q) = 2
    /\ \A v \in q : promises[v] = b
    /\ proposals[b] = Empty
    /\ proposals' = [proposals EXCEPT ![b] =
         IF highest = NoVote \/ IgnoreAccepted THEN fallback ELSE highest.value]
    /\ UNCHANGED <<promises, votes, chosen, published, observed, now, owner, rejected>>

Accept(v, b) ==
    LET next == [votes EXCEPT ![v] = [ballot |-> b, value |-> proposals[b]]]
        holders == {i \in Voters : next[i].ballot = b}
    IN
    /\ owner = 1
    /\ v \in Alive
    /\ promises[v] = b
    /\ proposals[b] # Empty
    /\ next # votes
    /\ votes' = next
    /\ chosen' = IF Cardinality(holders) >= 2 THEN chosen \cup {proposals[b]} ELSE chosen
    /\ UNCHANGED <<promises, proposals, published, observed, now, owner, rejected>>

Publish(v) ==
    /\ v \in Alive \ published
    /\ votes[v].value \in chosen
    /\ published' = published \cup {v}
    /\ UNCHANGED <<promises, votes, proposals, chosen, observed, now, owner, rejected>>

Cut == IF chosen = {} THEN 0 ELSE 1
LeaseEnd(cut) == IF cut = 1 /\ "renewal" \in chosen THEN 3 ELSE 1

ReadCut ==
    /\ Cut = 0 \/ Cardinality(Alive \cap published) >= 2
    /\ observed # Cut
    /\ observed' = Cut
    /\ UNCHANGED <<promises, votes, proposals, chosen, published, now, owner, rejected>>

ConditionalSeal ==
    /\ owner = 1
    /\ observed >= 0
    /\ now > LeaseEnd(observed)
    /\ IF IgnoreCut \/ observed = Cut THEN
         /\ owner' = 2
         /\ UNCHANGED <<observed, rejected>>
       ELSE
         /\ owner' = owner
         /\ observed' = -1
         /\ rejected' = TRUE
    /\ UNCHANGED <<promises, votes, proposals, chosen, published, now>>

AdvanceClock ==
    /\ now < 4
    /\ now' = now + 1
    /\ UNCHANGED <<promises, votes, proposals, chosen, published, observed, owner, rejected>>

Next ==
    \/ \E v \in Voters, b \in Ballots : Prepare(v, b) \/ Accept(v, b)
    \/ \E b \in Ballots, q \in SUBSET Voters, fallback \in Values : Recover(b, q, fallback)
    \/ \E v \in Voters : Publish(v)
    \/ ReadCut \/ ConditionalSeal \/ AdvanceClock

Spec == Init /\ [][Next]_State

OneChosenValue == Cardinality(chosen) <= 1
SealRespectsCurrentLease == owner = 1 \/ now > LeaseEnd(Cut)
NoRecoveryWitness ==
    Scenario # "publisher_lost" \/ owner # 1 \/ Cardinality(Alive \cap published) < 2
NoConditionalRejectionWitness ==
    Scenario # "renewal_race" \/ ~rejected
=============================================================================
