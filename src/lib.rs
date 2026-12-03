//! The logkeeper: virtual logs over chains of keeper segments.
//!
//! A log is a chain of segments, each a small Paxos-replicated kernel on a
//! fixed ensemble of keepers placed from a journal's roster. A writer seals a
//! Writer tenure across the chain (a chain seal) and appends at virtual
//! positions; the session extends the log onto a new segment by itself when a
//! keeper is lost or retiring, so no ensemble is ever reconfigured in place.
//! A keeper accepts an append only from the tenure it promised, so a deposed
//! writer cannot commit; readers see committed entries only.

pub mod stream;
