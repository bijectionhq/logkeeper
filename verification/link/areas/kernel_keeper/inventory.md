| Rust file | Definition | Lean reference or purpose | Status |
| --- | --- | --- | --- |
| `src/stream/keeper/kernel.rs` | `absent_join_admits` | `Logkeeper.Kernel.Keeper.join` | Equivalence |
| `src/stream/keeper/kernel.rs` | `spec_promise_admits` | `Logkeeper.Kernel.Keeper.promise` | Equivalence |
| `src/stream/keeper/kernel.rs` | `accepts_span` | `Logkeeper.Kernel.Keeper.planAccept` | Equivalence |
| `src/stream/keeper/kernel.rs` | `spec_fetch_admits` | `Logkeeper.Kernel.Keeper.fetch` | Equivalence |
| `src/stream/keeper/kernel.rs` | `trim_admits` | `Logkeeper.Kernel.Keeper.trim` | Equivalence |
| `src/stream/keeper/kernel.rs` | `observe_activity` | `Logkeeper.Kernel.Keeper.confirms` | Equivalence |
| `src/stream/keeper/kernel.rs` | `discard_admits` | `Logkeeper.Kernel.Keeper.discard` | Equivalence |
| `src/stream/keeper/kernel.rs` | `spec_authorized` | `Logkeeper.Kernel.Authorized` | Equivalence |
| `src/stream/keeper/kernel.rs` | `role_allows` | `Logkeeper.Kernel.RoleAllows` | Equivalence |
| `src/stream/keeper/kernel.rs` | `spec_guard_admits` | `Logkeeper.Kernel.GuardAdmits` | Equivalence |
| `src/stream/keeper/kernel.rs` | `tenure_admits` | `Logkeeper.Kernel.Keeper.TenureAdmits` | Equivalence |
| `src/stream/keeper/kernel.rs` | `spec_same_ballot` | Used by a linked spec. | Translation support |
| `src/stream/keeper/kernel.rs` | `spec_promised_matches` | Used by a linked spec. | Translation support |
| `src/stream/keeper/kernel.rs` | `spec_role_allows` | Used by a linked spec. | Translation support |
| `src/stream/keeper/kernel.rs` | `spec_fence_admits` | Used by a linked spec. | Translation support |
| `src/stream/keeper/kernel.rs` | `spec_writer_guard` | Used by a linked spec. | Translation support |
| `src/stream/keeper/kernel.rs` | `spec_guard_duration` | Projects the shared Writer guard to its optional quiet interval. | Verus proof |
| `verification/verus/kernel_keeper/laws.rs` | `roles_open_their_own_tenure` | Checks the Writer and Custody authorization table. | Verus proof |
| `verification/verus/kernel_keeper/laws.rs` | `fresh_keepers_and_identical_retries_pass_the_guard` | Checks the guard exemptions. | Verus proof |
| `verification/verus/kernel_keeper/laws.rs` | `discard_needs_exclusion` | Checks that the governing member cannot discard. | Verus proof |
| `verification/verus/kernel_keeper/laws.rs` | `accept_preserves_the_committed_extent` | Checks the retained entry range for both accept modes. | Verus proof |
| `verification/verus/kernel_keeper/laws.rs` | `accept_never_rewinds_cut_or_floor` | Checks the installed watermarks. | Verus proof |
| `src/stream/keeper/kernel.rs` | `spec_step` | `Logkeeper.Kernel.Keeper.step` | Equivalence |
| `verification/verus/kernel_keeper/laws.rs` | `the_genesis_quiet_period_caps_every_promise_guard` | A promise guard always admits at the genesis quiet ceiling | Verus proof |
