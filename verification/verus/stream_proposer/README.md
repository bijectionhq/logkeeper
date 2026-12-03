# Proposer tickets and segment observation

This area verifies the production ticket allocator, reply matcher, and Observe
predicates. Each issued ticket is fresh, and a reply goes to its matching
ticket. Either observation mode needs a segment majority. Linearizable Observe
also needs a confirming sample whose published frontier covers the pinned cut
and retained floor. Each retry spends a ticket from a finite budget.

The controls edit shipped Rust and require a Verus diagnostic at the affected
function. NB1 removes the segment majority requirement from Observe. Seal rank
and fence classification are verified in the kernel_seal and kernel_outcome
areas.
