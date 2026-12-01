------------------------------ MODULE OrderedGrants ------------------------------
EXTENDS Integers, FiniteSets, Sequences

CONSTANTS Scenario, IgnoreCut, IgnoreDestination, ForgetOutcome
VARIABLES promises, votes, proposals, chosen

Voters == 1..3
Ballots == 1..2
HistoryLimit == 3
NoProposal == "unprepared"
NoHandoff == 0
NoOutcome == "unseen"
Applied == "applied"
Refused == "refused"
Ops == CASE Scenario = "renewal" -> {"renew", "expire", "write"}
         [] Scenario = "handoff" -> {"release", "claim", "steal"}
         [] OTHER -> {"write"}

InitialGrant == [owner |-> 1, generation |-> 1, expires |-> 1, handoff |-> NoHandoff]
InitialApp == [grant |-> InitialGrant, visible |-> <<>>, outcomes |-> [op \in Ops |-> NoOutcome]]

Evaluate(app, op) ==
    LET grant == app.grant
        incumbent == grant.owner = 1 /\ grant.generation = 1 /\ grant.handoff = NoHandoff
        allowed == CASE op = "renew" -> incumbent /\ app.visible = <<>>
                     [] op = "expire" -> incumbent /\ (IgnoreCut \/ (app.visible = <<>> /\ grant.expires < 2))
                     [] op = "release" -> incumbent /\ app.visible = <<>>
                     [] op = "claim" -> grant.handoff = 2 /\ app.visible = <<"release">>
                     [] op = "steal" -> (grant.handoff = 3 \/ (IgnoreDestination /\ grant.handoff = 2))
                                        /\ app.visible = <<"release">>
                     [] OTHER -> incumbent
        elected(actor) == [owner |-> actor, generation |-> 2, expires |-> 4, handoff |-> NoHandoff]
        updated == CASE op = "renew" -> [grant EXCEPT !.expires = 3]
                     [] op = "release" -> [grant EXCEPT !.handoff = 2]
                     [] op \in {"expire", "claim"} -> elected(2)
                     [] op = "steal" -> elected(3)
                     [] OTHER -> grant
    IN IF app.outcomes[op] # NoOutcome /\ ~ForgetOutcome THEN app
       ELSE IF allowed THEN [grant |-> updated, visible |-> Append(app.visible, op),
                            outcomes |-> [app.outcomes EXCEPT ![op] = Applied]]
       ELSE [app EXCEPT !.outcomes[op] = Refused]

RECURSIVE Apply(_)
Apply(history) == IF Len(history) = 0 THEN InitialApp
    ELSE Evaluate(Apply(SubSeq(history, 1, Len(history) - 1)), history[Len(history)])

State == <<promises, votes, proposals, chosen>>
Prefix(a, b) == Len(a) <= Len(b) /\ a = SubSeq(b, 1, Len(a))
Vote(ballot, history) == [ballot |-> ballot, history |-> history]
Quorum(voters) == Cardinality(voters) >= 2

Init ==
    /\ promises = [v \in Voters |-> 1]
    /\ votes = [v \in Voters |-> Vote(1, <<>>)]
    /\ proposals = [b \in Ballots |-> IF b = 1 THEN <<>> ELSE NoProposal]
    /\ chosen = {[ballot |-> 1, history |-> <<>>]}

Prepare(v, b) ==
    /\ promises[v] < b
    /\ promises' = [promises EXCEPT ![v] = b]
    /\ UNCHANGED <<votes, proposals, chosen>>

Recover(b, members) ==
    LET incoming == {votes[v] : v \in members}
        winner == CHOOSE r \in incoming :
            \A s \in incoming : s.ballot < r.ballot \/ (s.ballot = r.ballot /\ Len(s.history) <= Len(r.history))
    IN
    /\ Quorum(members)
    /\ proposals[b] = NoProposal
    /\ \A v \in members : promises[v] = b
    /\ proposals' = [proposals EXCEPT ![b] = winner.history]
    /\ UNCHANGED <<promises, votes, chosen>>

Accept(v, b) ==
    LET proposal == Vote(b, proposals[b])
        next == [votes EXCEPT ![v] = proposal]
    IN
    /\ promises[v] = b
    /\ proposals[b] # NoProposal
    /\ next # votes
    /\ votes' = next
    /\ chosen' = IF Quorum({i \in Voters : next[i] = proposal}) THEN chosen \cup {proposal} ELSE chosen
    /\ UNCHANGED <<promises, proposals>>

Order(b, op) ==
    LET history == proposals[b] IN
    /\ history # NoProposal
    /\ Len(history) < HistoryLimit
    /\ Vote(b, history) \in chosen
    /\ (Scenario = "retry" \/ op \notin {history[i] : i \in DOMAIN history})
    /\ proposals' = [proposals EXCEPT ![b] = Append(history, op)]
    /\ UNCHANGED <<promises, votes, chosen>>

Next ==
    \/ \E v \in Voters, b \in Ballots : Prepare(v, b) \/ Accept(v, b)
    \/ \E b \in Ballots, q \in SUBSET Voters : Recover(b, q)
    \/ \E b \in Ballots, op \in Ops : Order(b, op)

Spec == Init /\ [][Next]_State

UniqueChosenHistory == \A a, b \in chosen : Prefix(a.history, b.history) \/ Prefix(b.history, a.history)

RenewalSurvives == \A cut \in chosen :
    LET app == Apply(cut.history) IN
    Scenario # "renewal" \/ app.outcomes["renew"] # Applied \/ app.grant.owner = 1

OnlyTheNamedSuccessor == \A cut \in chosen : Apply(cut.history).grant.owner # 3

IdempotentOperations == \A cut \in chosen :
    LET visible == Apply(cut.history).visible IN
    Len(visible) = Cardinality({visible[i] : i \in DOMAIN visible})

NoIncumbentContinuationWitness == \A cut \in chosen :
    Scenario # "renewal" \/ Vote(1, <<"renew">>) \notin chosen \/
        cut # Vote(2, <<"renew", "expire", "write">>) \/
        Apply(cut.history).visible # <<"renew", "write">> \/ Apply(cut.history).outcomes["expire"] # Refused

NoHandoffWitness == \A cut \in chosen :
    Scenario # "handoff" \/ Vote(1, <<"release">>) \notin chosen \/
        cut # Vote(2, <<"release", "steal", "claim">>) \/
        Apply(cut.history).visible # <<"release", "claim">> \/ Apply(cut.history).outcomes["steal"] # Refused

NoRetryWitness == \A cut \in chosen :
    Scenario # "retry" \/ Vote(1, <<"write">>) \notin chosen \/
        cut # Vote(2, <<"write", "write">>) \/ Apply(cut.history).visible # <<"write">>
====================================================================================
