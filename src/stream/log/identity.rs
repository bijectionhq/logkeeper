//! A keeper's CA-bound identity as a signer (SPEC r4 §2.9): the contract's
//! [`journal_contract::next::log::identity`], re-exported. `transport`'s
//! `NodeIdentity` signs with it and `CaIdentityVerifier` checks it.

pub use journal_contract::next::log::identity::*;
