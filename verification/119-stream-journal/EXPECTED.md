# Expected results

Lean 4.35.0 and TLC 2.19 from the pinned 1.7.4 release. Counts are for
the [stated bounds](README.md#tlc-model-and-bounds). Witness and control
lengths count transitions after the initial state.

## Lean

The Lake package builds with no `sorry`. These reports contain only standard
axioms:
- 21 stream-journal reports;
- 24 I/O automaton reports;
- 15 replacement reports;
- 23 reconfiguration reports;
- 20 WAL reports;
- 11 writer reports;
- four head reports;
- one Study 117 bridge report.

The reports include the two-keeper commit, capacity discard, split install and
background checkpoint witnesses.

| Control | Failing check |
| --- | --- |
| Append without complete Sync | `append_requires_sync` |
| Two identities at the same promised epoch | `seal_tie_has_same_identity` |
| Rank by the last record's epoch | `recovery_rank_is_synced_then_tail` |
| Trim beyond the local head | `trim_below_head` |
| Read through the accepted tail | `read_returns_exact_committed_records` |
| Reuse a round from before invocation | `confirmed_round_is_fresh` |
| Rank by the tail alone (reconfiguration) | `rank_is_prefix_order` |
| Accept a cut that covers an uncommitted link (reconfiguration) | `cut_bounds_later_links` |
| Commit `Reconfigure` on the outgoing majority alone (reconfiguration) | `committed_entries_agree_across_reconfiguration` |
| Drop the joiner's admission (reconfiguration) | `two_copies_after_change` |

## Passing TLC baselines

On the M4 with one TLC worker, `reconfigure` takes 71 s and `takeover` takes
13 min 39 s. The endgame cases therefore get a one-hour timeout instead of the
default 60 s.

| Scenario | Distinct states |
| --- | ---: |
| rules | 26 |
| rank | 18 |
| protocol | 27,083 |
| wal | 544 |
| handoff | 17 |
| retention | 23 |
| replacement | 86 |
| capacity | 43 |
| reconfigure | 59,756 |
| takeover | 2,116,120 |

## Reachable TLC executions

The invariant names deny a desired state. The reported violation proves
that state is reachable with the baseline guards.

| Witness | Observation | Transitions |
| --- | --- | ---: |
| `NoProtocolWitness` | The first reply is lost, a shared tail tears, a retry succeeds, an AZ is lost, a zombie request is attempted, a learner is repaired, and head returns 2. | 33 |
| `NoNonWriterWitness` | A non-writer returns 2 with fresh Check and commit coverage. | 31 |
| `NoWalWitness` | One barrier covers both streams, both reply and a later tail from both streams tears. | 8 |
| `NoDelayedAppendWitness` | The original writer's delayed second accept succeeds at the unfenced third keeper after the new seal publishes the same record. | 16 |
| `NoTrimReadWitness` | One keeper returns the committed record below the completed trim's floor and hides its accepted tail. | 19 |
| `NoSplitInstallWitness` | One survivor installs, the old route is refused, and the retry on the installed route succeeds. Neither route has a quorum. | 25 |
| `NoReplacementRecoveryWitness` | The sweep resumes from a split and promotes the learner with the acknowledged prefix on all three keepers. | 27 |
| `NoSecondLossWitness` | A second loss after promotion leaves two copies of the transferred record. | 26 |
| `NoNewEnsembleWriteWitness` | After a split and recovery, a later epoch publishes a new record and a read returns both records. | 36 |
| `NoReconfigureWitness` | The spare joins, `Reconfigure` commits on both ensembles, and a later record commits under the new ensemble. | 6 |
| `NoPiggybackWitness` | The joiner stores a certified head under the `Reconfigure` link. | 9 |
| `NoAdoptionWitness` | The epoch-2 seal adopts the `Reconfigure` link and commits its own `Seal` link under the new ensemble. | 10 |
| `NoFencedWitness` | The epoch-1 writer reports `Fenced` after a majority refuses and no lane may hold the entry. | 9 |

## TLC controls

| Fault | Violated invariant | Transitions |
| --- | --- | ---: |
| recreate | `CreateGuard` | 24 |
| seal-lower | `SealOrder` | 17 |
| seal-tie | `SealHolder` | 4 |
| sync-promise | `SyncPromise` | 5 |
| sync-truncate | `SyncRetainsCommit` | 18 |
| sync-incomplete | `SyncComplete` | 6 |
| append-promise | `AppendPromise` | 16 |
| append-unsynced | `AppendSynced` | 3 |
| append-gap | `AppendCondition` | 8 |
| append-conflict | `AppendCondition` | 13 |
| append-retry | `AppendRetry` | 14 |
| trim-epoch | `TrimEpoch` | 20 |
| trim-above | `TrimCommit` | 12 |
| trim-above | `KeeperBounds` | 12 |
| check-mutates | `CheckPure` | 11 |
| read-below | `ReadFloor` | 22 |
| read-uncommitted | `ReadExact` | 10 |
| delete-forgets | `DeleteTerminal` | 23 |
| last-entry | `WinnerRank` | 17 |
| single-accept | `QuorumCommit` | 10 |
| uncommitted-watermark | `CommittedPrefix` | 10 |
| empty-rejoin | `RecoverableAfterLoss` | 13 |
| skip-repair | `BothSurvivorsAfterRepair` | 19 |
| seal-short | `ServedSeal` | 19 |
| stale-head | `HeadLinearizable` | 14 |
| learner-votes | `LearnerExcluded` | 14 |
| early-wal-reply | `ReplyDurable` | 2 |
| cross-frontier | `ReplyDurable` | 5 |
| wrong-stream | `ExactDemux` | 4 |
| read-uncommitted (retention) | `RetentionReadCommitted` | 19 |
| stale-route (replacement) | `StaleRouteRefused` | 24 |
| count-wrong-route (replacement) | `OneEnsembleAuthority` | 3 |
| early-learner-install (replacement) | `LearnerAfterSurvivors` | 23 |
| learner-append (replacement) | `LearnerCannotAppend` | 23 |
| skip-repair (replacement) | `PublishedOnSurvivors` | 19 |
| append-promise (replacement) | `ReplacementFencesOldAppends` | 16 |
| read-uncommitted (replacement) | `ReplacementReadExact` | 31 |
| no-barrier (reconfigure) | `JoinerHoldsHistory` | 3 |
| sign-tail (reconfigure) | `HeadsConsistent` | 2 |
| head-old-link (reconfigure) | `HeadsConsistent` | 7 |
| seal-ignores-chain-tail (takeover) | `NoFork` | 11 |

## TLC specification probes

| Interpretation tested | Violated invariant | Transitions |
| --- | --- | ---: |
| Immediate D03 with two acknowledgements | `BothSurvivorsAfterLoss` | 13 |
| Writer answers with its locally known cut after a lost reply | `HeadLinearizable` | 16 |
| Seal returns only the advertised commit watermark | `DelayedAppendAlreadyCommitted` | 16 |
| `Reconfigure` commits on the outgoing majority alone (`link-outgoing-only`) | `NoFork` | 12 |
| A seal is promised only by its chain-head ensemble (`seal-chain-head-only`) | `NoFork` | 14 |

## Pending capacity

The capacity program reaches 43 distinct states. It witnesses a two-position
discard and reassignment after three capacity replies, a delayed acceptance
after trim followed by an identical duplicate, and three oversized-record
refusals. The first two witnesses take 26 transitions each. The oversized
witness takes 19.

| Mutation | Failing invariant | Transitions |
| --- | --- | ---: |
| Discard after two replies | `DiscardSafe` | 19 |
| Discard with an unanswered request | `DiscardSafe` | 20 |
| Check capacity on a duplicate | `CapacityDuplicate` | 13 |

## Independent ballot and ordered grants

| Scenario | Distinct states | Witness transitions | Mutation caught |
| --- | ---: | ---: | --- |
| Sole publisher lost | 1,208 | 3 | Ignoring accepted history chooses conflicting values. |
| Renewal race | 105,274 | 6 | Ignoring the exact cut grants ownership over a still-live renewal. |
| Incumbent continues in another ballot | 16,759 | 13 | Skipping the ordered cut comparison replaces a renewed incumbent. |
| Named handoff across ballots | 16,759 | 13 | Skipping the destination check lets an outsider claim. |
| Retry the same operation across ballots | 2,443 | 10 | Forgetting the ordered outcome applies the write twice. |

## Unified kernel TLC baselines

All scenarios satisfy `KernelNoFork` and `KernelKeeperCuts` along with the
scenario-specific invariants in [the runner](run.py).

| Scenario | Distinct states |
| --- | ---: |
| `stale-proposer` | 89 |
| `departed-promises` | 30 |
| `end-then-repair` | 12 |
| `five-keeper-2-2-1` | 20 |
| `ballot-promises` | 9 |
| `guarded-seal` | 14 |
| `withhold-fenced` | 11 |
| `leaves-below-floor` | 6 |
| `stale-reader-after-move` | 74 |
| `stale-discard` | 2 |
| `wipe-then-recreate` | 7 |
| `weak-fairness` | 8 |

## Unified kernel witnesses

| Scenario | Witness | Observation | Transitions |
| --- | --- | --- | ---: |
| `stale-proposer` | `NoKernelStaleSeal` | The proposer locates a verified chain and its seal covers the record chosen after two moves. | 7 |
| `stale-proposer` | `NoKernelSealExpansion` | The old majority replies and the election extends to the named ensembles before adopting the final record. | 5 |
| `departed-promises` | `NoKernelDepartedRefusal` | Both retired slots refuse and the proposer has no promises. | 2 |
| `departed-promises` | `NoKernelStaleSeal` | The departed chain supports locate and the proposer seals on a live majority. | 7 |
| `end-then-repair` | `NoKernelEndRepair` | Create reports `Ended`, custody repairs the stream, and a later Writer seal returns size 1 with the terminal link before trim. | 8 |
| `end-then-repair` | `NoKernelEndConflict` | A gapped append on the ended stream can legally return `Conflict`. | 9 |
| `end-then-repair` | `NoKernelWrongEndRefused` | A wrong-size `End` is refused and preserves the chosen history. | 1 |
| `five-keeper-2-2-1` | `NoKernelZoneMove` | A five-voter move completes and the three surviving voters choose a new record after a two-keeper zone loss. | 3 |
| `ballot-promises` | `NoKernelFullBallot` | The fencing quorum reports epoch 3 in Custody tenure while a minority already holds epoch 4. A quiet custody grant, its retry, and the fresh learner's grant succeed. | 8 |
| `guarded-seal` | `NoKernelShortGuardSeal` | With a requested interval shorter than Custody's, the contender waits for that interval after the append, then seals with the new record. | 6 |
| `guarded-seal` | `NoKernelLongGuardSeal` | The same race preserves the full requested interval when it exceeds Custody's, and the identical retry and fresh learner succeed. | 6 |
| `withhold-fenced` | `NoKernelFencedWithheld` | The old holder reports `Fenced` and the next seal omits the withheld record. | 5 |
| `withhold-fenced` | `NoKernelUncertainAdopted` | A lost reply leaves a durable minority suffix that the next seal adopts after `Unavailable`. | 5 |
| `leaves-below-floor` | `NoKernelLeafMove` | The learner has floor 2 and the first record's leaf when the move commits. | 4 |
| `leaves-below-floor` | `NoKernelLeafRefusal` | The missing leaf withholds the learner's admission reply. | 3 |
| `stale-reader-after-move` | `NoKernelVerifiedRead` | A stale Acknowledged reader verifies the complete published cut after two moves. | 5 |
| `stale-reader-after-move` | `NoKernelFreshHead` | A stale Linearizable reader returns the latest published cut. | 4 |
| `stale-discard` | `NoKernelStaleDiscard` | The delay preserves the re-admitted keeper, and the keeper removed by the accepted log departs. | 1 |
| `wipe-then-recreate` | `NoKernelWipeRecreate` | Create refuses a rotated key and the original survivors publish a seal. | 3 |
| `weak-fairness` | `NoKernelFairProgress` | A seal publishes, the move aborts, and an append commits under the same ballot. | 6 |

## Unified kernel controls

| Scenario | Fault | Violated invariant | Transitions |
| --- | --- | --- | ---: |
| `stale-proposer` | `seal-skips-named` | `KernelNoFork` | 5 |
| `stale-proposer` | `departed-promises` | `KernelNoFork` | 4 |
| `departed-promises` | `departed-promises` | `KernelNoFork` | 4 |
| `end-then-repair` | `record-after-end` | `KernelEndIsTerminal` | 7 |
| `end-then-repair` | `second-end` | `KernelEndIsTerminal` | 7 |
| `end-then-repair` | `end-ignores-size` | `KernelEndIsTerminal` | 1 |
| `end-then-repair` | `end-spurious-refusal` | `KernelEndRefusalLegal` | 9 |
| `five-keeper-2-2-1` | `domain-blind` | `KernelZoneSurvives` | 2 |
| `ballot-promises` | `promise-ignores-proposal` | `KernelPromiseStable` | 2 |
| `ballot-promises` | `promise-ignores-tenure` | `KernelPromiseStable` | 2 |
| `ballot-promises` | `promise-ignores-identity` | `KernelPromiseStable` | 2 |
| `ballot-promises` | `accept-epoch-identity-only` | `KernelAcceptBound` | 3 |
| `ballot-promises` | `accept-ignores-transport` | `KernelAcceptBound` | 3 |
| `ballot-promises` | `fence-echoes-request` | `KernelFenceWitnessed` | 4 |
| `ballot-promises` | `no-quiet-guard` | `KernelCustodyQuiet` | 5 |
| `ballot-promises` | `custody-appends` | `KernelCustodyConfined` | 8 |
| `guarded-seal` | `writer-ignores-guard` | `KernelGuardedWriterNotFenced` | 3 |
| `guarded-seal` | `writer-clips-guard` | `KernelGuardedWriterNotFenced` | 3 |
| `guarded-seal` | `writer-raises-guard` | `KernelGuardedReady` | 4 |
| `guarded-seal` | `guarded-retry-waits` | `KernelGuardedRetry` | 6 |
| `withhold-fenced` | `no-withhold` | `KernelNoCommittedFenced` | 5 |
| `withhold-fenced` | `fence-in-flight` | `KernelNoCommittedFenced` | 5 |
| `leaves-below-floor` | `early-admission` | `KernelJoinerHoldsHistory` | 3 |
| `stale-reader-after-move` | `reader-skips-named` | `KernelReadCoversAck` | 3 |
| `stale-reader-after-move` | `read-accepted-tail` | `KernelReadCommitted` | 4 |
| `stale-discard` | `discard-by-cut` | `KernelDiscardOnlyRemoved` | 1 |
| `wipe-then-recreate` | `create-ignores-key` | `KernelNoFork` | 3 |
| `wipe-then-recreate` | `wipe-keeps-key` | `KernelNoFork` | 3 |

## Unified kernel temporal checks

With `WF_` enabled, TLC checks all 8 states and proves
`KernelSealCompletes`, `KernelMoveAborts`, and `KernelAppendResumes`
over this model.

| Fault | Violated property | Counterexample |
| --- | --- | --- |
| `unfair-seal` | `KernelSealCompletes` | Two promises arrive, then the behavior stutters forever. |
| `unfair-abort` | `KernelMoveAborts` | The seal publishes and the move starts, then the behavior stutters forever. |
