# Keeper durability

The harness verifies the shipped by-value `Gate::advance` against `advance_spec`, including the next phase and cover, stop or storage effect, and ordered release batch. The Lean link represents physical covers as a single ordered coordinate. Its live relation recovers the written, synced, and pending frontiers from the phase, while its halted relation preserves the published cover and held queue. A mutation that emits another stop after halt fails the production postcondition.

The runtime encloses one logical round in one or more physical WAL groups. Only its final group holds delivery tokens. Each group writes and synchronizes its segment and replaces and synchronizes the durable-end marker before publishing its cover. Storage effects carry positions. A release effect owns the checked queue and exposes its tokens in order. `WalIo::execute` owns the file handles and consumes those tokens to send replies or run a read plan. The file, rename, and directory operations remain the storage premise.

`positions_monotone` proves that every gate transition preserves the order of the four physical frontiers and cannot move any of them backward. The recovered state establishes the invariant. The failure transition freezes the physical positions in the proof history. The backward-target control removes the planning check from both the runtime and its model and fails the law.

`plan_applies_decoded_log_entry` proves the shipped WAL envelope returns the same context and request bytes. The live planner checks that the decoded typed request, shell attachment, and sampled context equal the original before stepping. Replay calls the same decoder and step adapter. The mutation that drops a request byte fails the envelope encoder's contract.
