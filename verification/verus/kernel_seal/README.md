# Kernel seal decisions

The verifier checks the shipped election gates. There must be a promise
majority of the segment’s fixed ensemble and a fetched history before installation.
The selected history has maximal rank among the completed copies. Any `Accept`
closes the election's definitive refusal path. Routing a seal for the open
ballot goes to publication, and a retired ballot cannot elect again.

When a fetched prefix admits a new seal, the link uses the record head obtained
by replaying that prefix. Appending the link preserves every adopted entry in
order. The controls change the link position, discard the adopted entries,
allow installation without a segment majority, and make the winner scan measure
increase.
