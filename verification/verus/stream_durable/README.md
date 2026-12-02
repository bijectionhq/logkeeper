# Keeper durability

The harness imports the production gate, planning, activity, and replay decision functions. The casts at the edge of the gate use the same sequence and byte position as the WAL marker. Mutations change the shipped source and must fail its stated postcondition.

The runtime encloses one logical round in one or more physical WAL groups. Only its final group holds delivery tokens. Each group writes and synchronizes its segment and replaces and synchronizes the durable-end marker before publishing its cover. An effect carries only a position; `WalIo::execute` owns the file handles and sends only a token granted by `Gate`. The read plan runner receives its sender from that release path. The file, rename and directory operations remain the storage premise.
