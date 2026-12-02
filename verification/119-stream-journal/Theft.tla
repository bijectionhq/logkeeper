------------------------------ MODULE Theft ------------------------------
EXTENDS Naturals, FiniteSets, Sequences

\* Two consecutive ensembles with f = 1. The move is certified by the old
\* ensemble. Bad historical heads can be presented with the authority ending
\* before the move, so a verifier cannot use retirement as revocation.
CONSTANT Fault
Old == {0, 1, 2}
New == {1, 2, 3}
Keepers == Old \cup New
Wipe == 1
Incoming == 3
Ensemble(link) == IF link = 0 THEN Old ELSE New

Empty == <<>>
Initial == <<"a">>
AcceptedTail == <<"a", "b">>
Continuation == <<"a", "c">>
LostPrefix == <<"b">>
Heads == {Initial, AcceptedTail, Continuation, LostPrefix}
Prefix(a, b) == Len(a) <= Len(b) /\ a = SubSeq(b, 1, Len(a))

VARIABLES phase, accepted, published, committed, stolen, lateTheft, shares, certified
vars == <<phase, accepted, published, committed, stolen, lateTheft, shares, certified>>

Statement(link, head) == [link |-> link, head |-> head]
Share(k, stmt) == [keeper |-> k, statement |-> stmt]
Statements == {Statement(link, head) : link \in 0..1, head \in Heads}

Init ==
    /\ phase = 0
    /\ accepted = [k \in Keepers |-> Empty]
    /\ published = accepted
    /\ committed = Empty
    /\ stolen = {}
    /\ lateTheft = FALSE
    /\ shares = {}
    /\ certified = {}

CommitOld ==
    /\ phase = 0
    /\ phase' = 1
    /\ accepted' = [k \in Keepers |-> IF k \in Old \ {2} THEN Initial ELSE Empty]
    /\ published' = accepted'
    /\ committed' = Initial
    /\ UNCHANGED <<stolen, lateTheft, shares, certified>>

AcceptTail ==
    /\ phase = 1
    /\ phase' = 2
    /\ accepted' = [k \in Keepers |-> IF k \in Old \ {2} THEN AcceptedTail ELSE accepted[k]]
    /\ UNCHANGED <<published, committed, stolen, lateTheft, shares, certified>>

Move ==
    /\ phase \in {1, 2}
    /\ phase' = 3
    /\ Cardinality({k \in Old : published[k] = Initial}) >= 2
    /\ LET copy == IF Fault = "link-outgoing-only" THEN Empty ELSE Initial IN
       /\ accepted' = [accepted EXCEPT ![Incoming] = copy]
       /\ published' = [published EXCEPT ![Incoming] = copy]
    /\ UNCHANGED <<committed, stolen, lateTheft, shares, certified>>

Recover ==
    /\ phase = 3
    /\ phase' = 4
    \* Lose one overlapping keeper before hearing the two surviving voters.
    \* A barrier transfers the old prefix to the incoming member in time.
    /\ LET survivors == New \ {Wipe}
           recovered == IF \E k \in survivors : Prefix(Initial, published[k])
                        THEN Continuation ELSE LostPrefix
       IN /\ accepted' = [k \in Keepers |-> IF k \in survivors THEN recovered ELSE accepted[k]]
          /\ published' = [k \in Keepers |-> IF k \in survivors THEN recovered ELSE published[k]]
    /\ committed' = Continuation
    /\ UNCHANGED <<stolen, lateTheft, shares, certified>>

Sign(k) ==
    /\ phase >= 1
    /\ LET link == IF phase < 4 THEN 0 ELSE 1
           head == IF Fault = "sign-accepted-tail" THEN accepted[k] ELSE published[k]
           share == Share(k, Statement(link, head))
       IN /\ k \in Ensemble(link)
          /\ phase = 4 => k # Wipe
          /\ head \in Heads
          /\ share \notin shares
          /\ shares' = shares \cup {share}
    /\ UNCHANGED <<phase, accepted, published, committed, stolen, lateTheft, certified>>

Steal(k) ==
    /\ k \notin stolen
    /\ LET ever == stolen \cup {k}
           bound == IF Fault = "steal-majority" THEN 2 ELSE 1
       IN /\ Cardinality(ever \cap Old) <= bound
          /\ Cardinality(ever \cap New) <= bound
          /\ stolen' = ever
    /\ lateTheft' = (lateTheft \/ (k = 0 /\ phase >= 3))
    /\ UNCHANGED <<phase, accepted, published, committed, shares, certified>>

Certify(stmt) ==
    /\ stmt \notin certified
    /\ IF stmt.link = 0 THEN phase >= 1 ELSE phase = 4
    /\ LET eligible == IF Fault = "roster-signers" THEN Keepers ELSE Ensemble(stmt.link)
           usable == {k \in eligible : k \in stolen \/ Share(k, stmt) \in shares}
           majority == IF Fault = "one-signer" THEN 1 ELSE 2
       IN Cardinality(usable) >= majority
    /\ certified' = certified \cup {stmt}
    /\ UNCHANGED <<phase, accepted, published, committed, stolen, lateTheft, shares>>

Next ==
    \/ CommitOld
    \/ AcceptTail
    \/ Move
    \/ Recover
    \/ \E k \in Keepers : Sign(k) \/ Steal(k)
    \/ \E stmt \in Statements : Certify(stmt)

Spec == Init /\ [][Next]_vars

CertifiedCommitted == \A stmt \in certified : Prefix(stmt.head, committed)
NoFork == \A s, t \in certified : Prefix(s.head, t.head) \/ Prefix(t.head, s.head)
NoRotationWitness ==
    ~(phase = 4 /\ lateTheft /\ Statement(0, Initial) \in certified
      /\ Statement(1, Continuation) \in certified)

NoRetiredForgery ==
    ~(phase = 4 /\ lateTheft /\
      \E stmt \in certified :
        stmt.link = 0 /\ Len(stmt.head) > Len(Initial) /\ ~Prefix(stmt.head, committed))

=============================================================================
