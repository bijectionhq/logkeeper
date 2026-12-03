//! A keeper's CA-bound identity as a signer (`IDEAL.md` §0.3): re-exports
//! [`logkeeper_contract::next::log::identity`]. `transport`'s `NodeIdentity`
//! (and `ReloadingIdentity`) sign with it and `CaIdentityVerifier` checks it.

pub use logkeeper_contract::next::log::identity::*;
