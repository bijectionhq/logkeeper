//! The public test harness for consumers of the writer-driven journal
//! (`writer-driven-endgame.md`, section 13). Enable the `testing` feature.
//!
//! [`Cluster::start`] runs real keepers in process on loopback TLS, with a
//! generated CA, keeper identities, history keys and named client
//! identities, and runs `journal init` for its anchor.
//! [`Cluster::in_memory`] runs the same keepers behind a socketless
//! transport. Both serve the same API: journals for named principals, fault
//! controls, timed originals, signed-history fixtures and salvage scenarios.
//!
//! | # | Requirement (RTDB `rtdb-multi-writer-driven.md` 4.14) | Here |
//! | --- | --- | --- |
//! | H1 | `Cluster::start(keepers: 3, spares: n)` on loopback TLS, generated CA and identities, principals on `writers`/`clients`, history keys, the anchor file, a named `journal_url`, `journal(identity)` | [`Cluster::start`], [`Options`], [`Cluster::url`], [`Cluster::anchor`], [`Cluster::anchor_file`], [`Cluster::credentials`], [`Cluster::journal`] |
//! | H2 | `Cluster::in_memory(..)`: the same API, socketless, seeded | [`Cluster::in_memory`], [`Options::seed`] |
//! | H3 | `stop`, `restart`, `wipe`, `partition(a, b)`, `slow`, `repair_now(lost)`, `move_stream` | [`Cluster::stop`], [`Cluster::restart`], [`Cluster::wipe`], [`Cluster::partition`], [`Cluster::heal`], [`Cluster::slow`], [`Cluster::repair_now`], [`Cluster::move_stream`] |
//! | H4 | a test clock authority, receiver certificate and attestation keys; `shift_timed_clock`, `late_sample()` | [`Options::timed`], [`Cluster::receiver_certificate_sha256`], [`Cluster::shift_timed_clock`], [`Cluster::late_sample`] |
//! | H5 | `foreign_anchor()`, `tamper(archive)`, a second independent cluster | [`Cluster::foreign_anchor`], [`tamper`], [`Options::independent`] |
//! | H6 | `FaultJournal<J>` injecting `Unavailable`, `Fenced`, `Conflict` or a regressing `head()` at chosen calls | [`FaultJournal`], [`Call`], [`Fault`] |
//! | H7 | `logkeeper dev --keepers 3 --dir DIR` | `logkeeper dev`, built on [`Cluster::start`] with [`Options::directory`] |
//! | H8 | `journal-contract` conformance against H1 and H2 | [`Cluster::conformance`], [`Options::conformance`] |
//! | H9 | `lose(keepers)`, `uncertified_tail(n)`, `forge_certified_head()` | [`Cluster::lose`], [`Cluster::uncertified_tail`], [`Cluster::forge_certified_head`] |
//!
//! Faults sit between the harness's journals and the keepers, so
//! [`Cluster::partition`], [`Cluster::slow`] and [`Cluster::uncertified_tail`]
//! affect the journals [`Cluster::journal`] returns, over TLS and in memory
//! alike. [`Cluster::stop`], [`Cluster::wipe`] and [`Cluster::lose`] act on
//! the keepers themselves.
//!
//! **Interim (P6).** Writer reconfiguration and journal enrollment land with
//! piece P6. Until then [`Cluster::repair_now`] reports
//! [`std::io::ErrorKind::Unsupported`], [`Cluster::move_stream`] fences the
//! active writer without moving the stream, and spares and rotated keys are
//! not enrolled in the roster.
//!
//! # Migration from `consensus::testing::LocalCluster`
//!
//! | Old | New |
//! | --- | --- |
//! | `start`, `start_authenticated` | [`Cluster::start`] |
//! | `start_spared`, `start_timed`, `start_parking` | [`Options::spares`], [`Options::timed`], [`Options::limits`] |
//! | `journal_config`, `placement_config`, `journal` | [`Cluster::url`], [`Cluster::anchor`], [`Cluster::journal`] |
//! | `rotate_authentication_key` | [`Cluster::rotate_key`] |
//! | `stop`, `restart`, `directory`, `shift_timed_clock`, `spares`, `keepers` | the same names |
//! | `recover_stream` | [`Cluster::lose`] plus the consumer's salvage; there is no minority recovery |
//!
//! No replacement: `start_replicated_catalog`, `start_independent_catalog`,
//! `start_five_voters`, `catalog`, `catalog_voters`, `voters`, `admin`,
//! `enable_offload`, `finalize_version`, `timed_verifier` and
//! `timed_verification_keys`.

mod clock;
mod cluster;
mod fault_journal;
mod faults;
mod pki;

pub use cluster::{Cluster, HARNESS_PRINCIPAL, Options, TIMED_PAYLOAD_BYTES, Tamper, tamper};
pub use fault_journal::{Call, Fault, FaultJournal};
