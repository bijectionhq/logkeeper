------------------------------ MODULE RangeTransfer ------------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS Keys, Range, Placements, Receivers, Voters, Empty
ASSUME /\ Range \subseteq Keys
       /\ Empty \notin Receivers \cup Placements
       /\ Cardinality(Voters) = 3

Choice == Placements \cup {Empty}

VARIABLES source, sourceHead, destination, frozen, replies,
          staged, received, installed, receiver, receipt

vars == <<source, sourceHead, destination, frozen, replies,
          staged, received, installed, receiver, receipt>>

Init ==
    /\ source = [key \in Keys |-> Empty]
    /\ sourceHead = 0
    /\ destination = Empty
    /\ frozen = [key \in Range |-> Empty]
    /\ replies = {}
    /\ staged = [node \in Receivers |-> [key \in Range |-> Empty]]
    /\ received = [node \in Receivers |-> {}]
    /\ installed = {}
    /\ receiver = [node \in Receivers |-> [key \in Range |-> Empty]]
    /\ receipt = {}

OpenSource(key, placement, expected) ==
    /\ expected = sourceHead
    /\ source[key] = Empty
    /\ key \notin Range \/ destination = Empty
    /\ source' = [source EXCEPT ![key] = placement]
    /\ sourceHead' = sourceHead + 1
    /\ UNCHANGED <<destination, frozen, replies, staged, received, installed, receiver, receipt>>

Freeze(node, expected) ==
    /\ destination = Empty
    /\ expected = sourceHead
    /\ sourceHead' = sourceHead + 1
    /\ destination' = node
    /\ frozen' = [key \in Range |-> source[key]]
    /\ UNCHANGED <<source, replies, staged, received, installed, receiver, receipt>>

ObserveFreeze(voter) ==
    /\ destination # Empty
    /\ replies' = replies \cup {voter}
    /\ UNCHANGED <<source, sourceHead, destination, frozen, staged, received, installed, receiver, receipt>>

Receive(node, key, placement) ==
    /\ node \notin installed
    /\ staged' = [staged EXCEPT ![node][key] = placement]
    /\ received' = [received EXCEPT ![node] = @ \cup {key}]
    /\ UNCHANGED <<source, sourceHead, destination, frozen, replies, installed, receiver, receipt>>

Adopt(node) ==
    /\ node = destination
    /\ node \notin installed
    /\ Cardinality(replies) >= 2
    /\ received[node] = Range
    /\ staged[node] = frozen
    /\ installed' = installed \cup {node}
    /\ receiver' = [receiver EXCEPT ![node] = staged[node]]
    /\ UNCHANGED <<source, sourceHead, destination, frozen, replies, staged, received, receipt>>

OpenReceiver(node, key, placement) ==
    /\ node \in installed
    /\ receiver[node][key] = Empty
    /\ receiver' = [receiver EXCEPT ![node][key] = placement]
    /\ UNCHANGED <<source, sourceHead, destination, frozen, replies, staged, received, installed, receipt>>

ObserveAdoption(node) ==
    /\ node \in installed
    /\ receipt' = receipt \cup {node}
    /\ UNCHANGED <<source, sourceHead, destination, frozen, replies, staged, received, installed, receiver>>

Restart ==
    /\ replies' = {}
    /\ receipt' = {}
    /\ received' = [node \in Receivers |-> {}]
    /\ staged' = [node \in Receivers |-> [key \in Range |-> Empty]]
    /\ UNCHANGED <<source, sourceHead, destination, frozen, installed, receiver>>

Next ==
    \/ \E key \in Keys, placement \in Placements, expected \in 0..sourceHead :
           OpenSource(key, placement, expected)
    \/ \E node \in Receivers, expected \in 0..sourceHead : Freeze(node, expected)
    \/ \E voter \in Voters : ObserveFreeze(voter)
    \/ \E node \in Receivers, key \in Range, placement \in Choice : Receive(node, key, placement)
    \/ \E node \in Receivers : Adopt(node) \/ ObserveAdoption(node)
    \/ \E node \in Receivers, key \in Range, placement \in Placements : OpenReceiver(node, key, placement)
    \/ Restart

Spec == Init /\ [][Next]_vars

FreezeIsTerminal == destination # Empty => [key \in Range |-> source[key]] = frozen

OnlyDesignatedReceiver == \A node \in installed : node = destination

OriginalPlacementSurvives ==
    \A node \in installed, key \in Range :
        frozen[key] # Empty => receiver[node][key] = frozen[key]

OnePlacementPerKey ==
    \A key \in Range :
        Cardinality(({source[key]} \cup {receiver[node][key] : node \in installed}) \ {Empty}) <= 1

================================================================================
