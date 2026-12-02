# Keeper checkpoints

This area verifies the shipped lifecycle metadata codec, exact checkpoint frame contents, and publication transitions. `snapshot_load_identity` preserves the tag, stream, entry count, committed cut, floor, and each framed body. The bodies carry the genesis, ballots, certification, links, leaves, and record bytes. The wrong-floor mutation fails the shipped metadata encoder's contract. The keeper Rust snapshot test checks that loading the framed bytes restores the typed image.

A retire effect is available only after the index rename and directory sync. The temporary row and index files and the `open_checkpoint06` parsing and namespace operations are in the runtime. Storage preserves the completed row file, the index's published boundary, and their directory entries under the storage premise.
