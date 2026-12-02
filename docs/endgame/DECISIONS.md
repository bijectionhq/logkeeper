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

## Left to the owner

- **OD-EG8 and OD-EG8b: transferring the inactive Codex Multi lane's paths.** The paths are `server/src/multi`, `node`, `db/src/multi`, `crates/multi`, `lineage` and `settlement`. The 22 unmerged `origin/codex/multi-*` branches go with them. That work belongs to another session, so the coordinator does not take it over without the owner's word. W1-1 onward waits on this.
- **OD-EG13: relaunching lanes that report DONE under their old briefs.** The coordinator applies this lane by lane, only when an audit finds a gap.
- **Owner steps OS-1 to OS-27 (README §G).** These are infrastructure, and they are the owner's acts.

## Launch

The EG wave launches once OD-EG8 is decided and free disk allows. The existing kernel waves (Logkeeper, RTDB, Bijection) continue unchanged until their switch steps. The design's §H plan migrates them; it never contradicts them.
