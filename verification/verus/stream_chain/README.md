# Stream chain verification

`proof.rs` imports the shipped `src/stream/keeper/{attest,chain,plan}.rs`.
The checks cover attestation and its durable leaf prerequisite from
`verification/kernel/README.md` §B.4–B.5.

- `true_of` requires a cut at or below both coordinates of the committed view.
  The cut, stream, root and chain digest must match the keeper's local prefix.
- `canonical_link_cut` permits a link candidate only when it is newly committed
  and its record coordinate equals the link's position.
- `leaves_cover` refuses trim past the durable leaf prefix. The NV21 control
  allows a single missing leaf and fails the independent trim law.
- `may_destroy_key` requires a superseded key, no chain tail that names it, and
  complete durable certificates for the links it was required to certify.

The legacy rules below come from `verification/writer-driven-endgame.md`
§§3.1, 4.4 and 4.5.

- **Accept rule.** A link continues the chain tail with the previous digest, sits at
  the record tail and follows no `Delete` (`link_follows`); an `Append` link carries
  the promised epoch, and a `Seal` link names the promise exactly
  (`link_under_promise`).
- **Publication cut.** A publication `(head, chain_head)` holds the link at its
  chain head, and no link above the chain head lies below the head
  (`publication_cut`).
- **Sign only committed facts.** The signed size is the committed head
  (`signed_size`); a head statement needs membership in the ensemble at the chain
  head, a valid cut and the leaves through the head (`may_sign_head`); a link
  statement enters a round once the link commits and this keeper's share of it is
  missing, from a member of the ensemble before it (`may_sign_link`); the keeper
  keeps that share in its chain.
- **Admission and staleness.** A learner admits itself only with a complete ledger
  and the whole assigned tail (`may_admit`); a seal behind a committed link that
  moves the ensemble is stale (`stale`); a committed link is never replaced (`may_replace_link`).

`laws.rs` states the independent checks. Each control changes one shipped
function and its contract together. The changed function verifies, and the
matching independent law fails.

The Rust tests in `src/stream/keeper/tests/chain.rs` exercise the full rules:
link acceptance, round shares, the tombstone, join, discard, proof reads and
replay.

Run from the repository root:

```sh
python3 verification/verus/run.py --verus /Users/sachaichbiah/code/codesign-agents/tools/verus stream_chain
```
