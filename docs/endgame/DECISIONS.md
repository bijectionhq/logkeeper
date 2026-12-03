> **Historical record (rev 2). Superseded; see SPEC.md for the current design.**

# Endgame design: applied owner decisions

2026-12-03. The input is the owner's note `docs/design-issues-2026-12-02.md` at `3491db3b`. The owner asked for a design pass on that note. Under the standing method, the coordinator applies its recommendation on every open decision and reports it. Exceptions are listed below.

The design is `README.md`, revision 2. The five boundary files are annexes, and README §0.2 lists every annex clause it overrides.

## Applied as recommended (README §F)

- **Before Logkeeper switch S (§F.1).**
  - OD-EG1 (c): seal-and-extend replaces live reconfiguration. The landed `Reconfigure`/`StartMove` family stays live through S and R, and is deleted at W6-9, after the custodian over `StartExtend` (W6-6).
  - OD-LR4+J16 (a): `Active{quiet_ms}` and the definite `Unauthorized` classification. This is the only item forced before S.
  - OD-EG12 (b): the Rust takeover switch pins a post-S Logkeeper SHA, and the Lean pin stays after R.
  - OD-EG4+OD-SC1 (a): a per-stream writer principal, landing at W8-14.
  - OD-EG11 (b): the principal conjunct lands at W8-14, after the issuer and leaves exist.
- **Log tier (§F.5).**
  - OD-EG2 (b): five voters as 2/2/1, with `placement.rs` generalized to n.
  - OD-EG3 (c): an archive tier, with uploads by any keeper. Record trim stays Writer-only.
  - OD-EG7: adopt the backend contract (EG21) now, and build the object-storage loglet in D3's slot.
  - OD-LOG1 (per journal) and OD-LOG2 (a).
- **Storage engine (§F.3).**
  - OD-ST1 to OD-ST8: adopt.
  - OD-ST9 (b): keep S3 versioning, with noncurrent expiry.
- **Routing, failover and serving (§F.4).**
  - OD-EG5/LR2/LR3 (a): a per-region managed hint table; the JSON directory becomes development-only.
  - OD-LR1 and OD-U1 (a): a standby write leaf.
  - OD-RS1, OD-RS2 and OD-RS4 (a).
  - OD-LR6 (a): `directory/**` moves to eg-multi-route after W5-0a/W5-0b. This waits on OD-EG8.
- **Security, tenancy and cells (§F.6).**
  - OD-SC2 (amended): one issuer per cell plus one in region scope.
  - OD-SC3 through SC13, as recommended.
  - OD-U3 (a): the binder runs on a region control journal.
  - OD-EG6/U2: activation shards on the control journal.
- **Data model and wording (§F.7).**
  - OD-EG9: fix the meaning of the per-table locality key now, as an optional declared property, and use it only at D11 step 2.
  - OD-EG10/SC14: the note's wording amendments.
- **Operations (§F.8).** OD-OPS1 (b): cell creation is an owner step until W12-2.

## Owner decisions

- **OD-EG8 and OD-EG8b: approved by the owner on 2026-12-03** ("yes for rtdb multi lane"). The transfer is recorded in RTDB `verification/kernel/DECISIONS.md` and in `AGENTS-COORDINATION.md`.

- **OD-SP1 to OD-SP4: decided by the owner on 2026-12-03** ("go for it"), from the design review of that day. `SPEC.md` is adopted as the governing text, and the README and annexes become detail. `SPEC.md` §16.1 states the decisions, and §16.2 lists every README and annex clause they override.
  - **OD-SP1:** write authorization lives in the log. Node certificates name the node, cell, pool and role, never a database. The keepers record the claimer's key in the tenure. The issuer is off the request path.
  - **OD-SP2:** the standby is a warm hint with no write rights. Any node in `writer_scope` may make a guarded claim.
  - **OD-SP3:** there is no binder. A regional name registry is touched only by create, drop, fork, restore and router misses, and `End` fences old incarnations.
  - **OD-SP4:** data journals use three voters (1/1/1). The region anchor journal uses five (2/2/1). There is a per-database `ack_after_archive` option.
  - **Consequence:** README §H is re-planned (EG-W5, W7, W8, W9, W11, W12), with gates G-SP1 to G-SP4, controls NC-SP* and fault classes FC-REGISTRY and FC-ZONE+1. The binder, per-database leaves, the issuer's route view and five-voter data segments are deletion targets. A lane working from the earlier text stops that work and reports what it has landed.

- **OD-SP5 to OD-SP22: adopted on 2026-12-03.** The owner instructed implementing "the best design in the abstract" as a hard cutover. The unified design (`drafts/unified/UNIFIED.md`) became `SPEC.md` revision 3, with every section 9 recommendation and section 11 resolution applied, and defaults set for O1 to O8 (`SPEC.md` header). The headline changes:
  - **OD-SP5:** release is a keeper fact, and there is one claim kind.
  - **OD-SP6, OD-SP7:** no placer; candidates come from `rank`, and the standby is computed.
  - **OD-SP8:** one hint table.
  - **OD-SP9:** the name lifecycle is intent first.
  - **OD-SP10:** two reconcilers, one for Logkeeper and one for RTDB.
  - **OD-SP11:** a steward role.
  - **OD-SP13:** a managed private CA.
  - **OD-SP14:** pool task roles, with storage domains.
  - **OD-SP15:** the key primitive.
  - **OD-SP16:** an ingress mode.
  - **OD-SP17:** the loglet and many cells are deferred.
  - **OD-SP21:** the ledger is a register object.
  - **OD-SP22:** format floors.

## Left to the owner
- **OD-EG13: relaunching lanes that report DONE under their old briefs.** The coordinator applies this lane by lane, only when an audit finds a gap.
- **Owner steps OS-1 to OS-27 (README §G).** These are infrastructure, and they are the owner's acts.

## Launch

The EG wave launched on 2026-12-03 with the readiness lanes (EG-W1, EG-W2). Later lanes launch as their dependencies land. The existing kernel waves (Logkeeper, RTDB, Bijection) continue unchanged until their switch steps. The design's §H plan migrates them; it never contradicts them.
