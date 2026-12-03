# Kernel outcome decisions

This area checks the production classification predicates in
`src/stream/proposer/outcome.rs`. The inputs summarize a set of distinct
keepers from one ensemble. An operation supplies evidence about all its
lanes when checking whether any entry might survive a refusal.

The fence hint folds the promises from those replies. The selected promise
keeps its tenure, including when a later witness has the same epoch. The
fence quorum is evaluated at the beginning of the operation's entry span.

The harness includes the shipped `KReply` and verifies that `Vote::refusal`
classifies `Busy` and `NotMember` as `Unavailable`, and `Expired` and `Gone` as
`Missing`.

The mutation controls cover NO1, NO2, NO5 and NO6. NO4 also requires the
`link_fenced_current` correspondence.
