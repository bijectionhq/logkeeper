# Contract spec links

| Source | Definition | Reference | Status |
| --- | --- | --- | --- |
| `contract/src/spec.rs` | `holds` | `Logkeeper.Contract.Spec.Scalar.holds` | Equivalence |
| `contract/src/spec.rs` | `decide_seal` | `Logkeeper.Contract.Spec.Scalar.decideSeal` | Equivalence |
| `contract/src/spec.rs` | `arg_ok` | `Logkeeper.Contract.Spec.Scalar.argOk` | Equivalence |
| `contract/src/spec.rs` | `decide_put` | `Logkeeper.Contract.Spec.Scalar.decidePut` | Equivalence |
| `contract/src/spec.rs` | `decide_trim` | `Logkeeper.Contract.Spec.Scalar.decideTrim` | Equivalence |
| `contract/src/spec.rs` | `decide_end` | `Logkeeper.Contract.Spec.Scalar.decideEnd` | Equivalence |
| `contract/src/spec.rs` | `decide_create` | `Logkeeper.Contract.Spec.Scalar.decideCreate` | Equivalence |
| `contract/src/spec.rs` | `matches_page` | — | Verus law |
| `contract/src/spec.rs` | `witnessed_seal` | — | Verus law |
| `contract/src/spec.rs` | `install_seal` | — | Verus law |
| `contract/src/spec/decision.rs` | `spec_decide` | — | Verus specification |
| `contract/src/spec/decision.rs` | `decide` | — | Verus law |
| `contract/src/spec/delta.rs` | `spec_apply` | — | Verus specification |
| `contract/src/spec/delta.rs` | `apply` | — | Verus law |
| `contract/src/spec/effects.rs` | `spec_effects` | — | Verus specification |
| `contract/src/spec/effects.rs` | `append` | — | Verus law |
| `contract/src/spec/effects.rs` | `single` | — | Verus law |
| `contract/src/spec/observation.rs` | `spec_view` | — | Verus specification |
| `contract/src/spec/observation.rs` | `spec_permits` | — | Verus specification |
| `contract/src/spec/observation.rs` | `view` | — | Verus law |
| `contract/src/spec/observation.rs` | `permits` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `seal_does_not_transfer_an_epoch` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `reseal_retains_the_ballot` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `retry_requires_original_epoch` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `lone_record_ignores_batch_limit` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `extending_an_ended_stream_is_refused` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `trimmed_prefix_cannot_be_restored` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `end_requires_the_exact_cut` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `terminal_genesis_cannot_be_reopened` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `refused_has_no_success` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `end_view_is_at_the_final_size` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `append_records_preserves_the_complete_prefix` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `put_all` | — | Verus specification |
| `verification/verus/contract_spec/laws.rs` | `append_is_fold_of_put` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `sum_sizes` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `quota_steps` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `append_quota_folds_over_each_record` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `seals_ordered` | — | Verus specification |
| `verification/verus/contract_spec/laws.rs` | `installing_a_seal_preserves_epoch_order` | — | Verus law |
| `verification/verus/contract_spec/laws.rs` | `acknowledged_epoch_does_not_exceed_the_latest_seal` | — | Verus law |
