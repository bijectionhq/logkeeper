# Keeper checkpoints

This area verifies the shipped lifecycle metadata codec, exact checkpoint frame contents, and publication transitions. `snapshot_load_identity` preserves the tag, stream, entry count, committed cut, floor, and each framed body. The proof serializes the header and body, decodes those bytes, and returns the decoded body. The bodies carry the genesis, ballots, certification, links, leaves, and record bytes. The wrong-floor and flipped-checksum mutations fail the respective encoder contracts. The keeper Rust tests exercise the typed image round trip and reject a frame with a damaged checksum.

A retire effect is available only after the index rename and directory sync. The temporary row and index files and the `open_checkpoint06` parsing and namespace operations are in the runtime. Storage preserves the completed row file, the index's published boundary, and their directory entries under the storage premise.
