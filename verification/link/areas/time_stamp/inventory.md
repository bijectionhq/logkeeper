| Rust file | Definition | Lean reference or purpose | Status |
| --- | --- | --- | --- |
| `verification/verus/time_stamp/laws.rs` | `spec_accept_bound` | `Logkeeper.Time.acceptBound` | Equivalence |
| `verification/verus/time_stamp/laws.rs` | `spec_admitted` | Checks the quorum, distinct keepers, and interval validity in the projected input. | Translated helper |
| `verification/verus/time_stamp/laws.rs` | `project_member` | Projects one nonnegative signed interval to natural numbers. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `project_members` | Projects the sequence of member intervals. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `project_bound` | Projects the executable result. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `valid_intervals` | States positivity and ordering for signed inputs. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `distinct_keepers` | States uniqueness for signed input rows. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `projection_preserves_admission` | Checks that the projection preserves admission for nonnegative intervals. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `an_executable_result_matches_the_link_relation` | Transfers the executable postconditions to the linked relation. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `a_majority_of_distinct_members_is_required` | Rejects an incomplete quorum and repeated signers. | Verus proof |
| `verification/verus/time_stamp/laws.rs` | `the_interval_includes_each_verified_members_bound` | Checks that the returned interval covers every verified member. | Verus proof |
