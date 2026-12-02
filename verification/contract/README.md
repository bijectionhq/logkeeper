# Contract history replay

The checker accepts one version 1 JSON object per line, for one stream. All
timestamps are positions on a common event timeline. Stream addresses and
opaque proposals are nonnegative JSON integers, with no floating-point
conversion. A stream address is the result of hashing its genesis at the shell.
Validate the genesis-to-address mapping when collecting the history.

Each object has:

- `version` (1), `stream` (the address), and `limits` (`max_record`,
  `max_batch_bytes`, `quota`).
- `calls`, an array in any order. Each call has `session` (`proposal`,
  `tenure` of `writer` or `custody`, `authorized`), `invocation`,
  `response`, `op`, and `result`.
- `verdict`, an optional Boolean from the producer's checker. Differential
  replay requires it. Golden verdicts come from the `good/` and `bad/`
  directories.

Operations and results are objects with a `kind` and the fields below. A
record's bytes are an array of integers from 0 to 255. An out-of-band custody
seal has `tenure: "custody"`, `authorized: true`, and result `unavailable`.

| Operation kind | Fields |
| --- | --- |
| `create` | `stream` (same address as the envelope) |
| `seal` | `epoch`, optional `guard` (see below) |
| `append` | `epoch`, `at` (one-based LSN), `records` (array of byte arrays) |
| `trim` | `epoch`, `through` |
| `end` | `epoch`, `size` |
| `head` | `mode` (`linearizable` or `acknowledged`) |
| `read` | `from`, `max` |

| Result kind | Fields |
| --- | --- |
| `unit` | |
| `stream` | `stream` |
| `position` | `lsn` |
| `view` | `head`, `floor`, `epoch`, `tenure`, `mine`, `ended`, `retained_bytes` |
| `page` | `head`, `floor`, `ended`, `records` (array of `[lsn, bytes]` pairs) |
| `fenced` | `current`, `tenure` |
| `conflict` | `head` |
| `trimmed` | `floor` |
| `too_large` | `max` |
| `ended` | `size` |
| `full`, `unauthorized`, `not_found`, `unavailable`, `corrupted` | |

The seal guard is `{"kind":"none"}` or `{"kind":"quiet","ms":N}`. An omitted
guard defaults to none. A guard-only refusal classifies as unavailable. A definite
fence still requires an eligible seal witness.

A reader may report JSON `null` for `retained_bytes`. The current holder must
report the exact retained bytes for the reported cut. A view before the first seal has JSON `null` for `epoch` and `tenure`.
The oracle emits one `{"accepted":true}` or `{"accepted":false}` object for
each input object. Malformed input produces an error object and a failing
exit status. An unlinearizable history is a valid, negative verdict.

Run `python3 verification/lean/run_contract_histories.py --golden` from the
repository root. For differential replay pass JSONL paths or set
`LOGKEEPER_CONTRACT_HISTORIES` to an exported history file.

Run `python3 verification/lean/run_contract_histories.py --controls` to replay the ten
negative controls alongside their accepted source histories. Supply `--rust-checker`
with the compiled Rust replay binary to check both implementations. Spec mutation
controls run with `python3 verification/lean/Logkeeper/Contract/run_contract_controls.py`
and check the diagnostic at each named theorem or witness.
