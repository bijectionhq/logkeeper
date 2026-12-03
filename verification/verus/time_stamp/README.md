# Time stamp bounds

The harness mounts the production encoder and verifier in `history/src/stamp.rs`.
The encoded statement binds the protocol tag, challenge, keeper ID, and both
signed microsecond bounds in their canonical byte order.

The public verifier supplies the verified ensemble's attestation-key lookup and
Ed25519 check. The checked verifier calls that authentication boundary on the
canonical statement for each supplied stamp. Success preserves the exact keeper
and interval of every authenticated stamp in input order. It requires more
than `f` valid intervals from distinct keepers and distinct attestation keys.
The returned envelope is the minimum lower bound and maximum upper bound.
The controls reject loss of quorum, duplicate keepers, a narrowed interval,
and a substituted keeper in the verified members list.

The stamp handler has only a clock sample, keeper ID, challenge, and signing
capability as inputs. In Lean this operation leaves the stream map unchanged.
