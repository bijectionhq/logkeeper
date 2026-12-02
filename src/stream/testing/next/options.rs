use std::{io, path::PathBuf};

use journal_contract::next::Limits;
use journal_history::kernel::{Params, QUIET_MIN_MS};

/// Authenticated principals provisioned with the next keeper role ACL.
#[derive(Clone, Debug, Default)]
pub struct Principals {
    pub clients: Vec<String>,
    pub writers: Vec<String>,
    pub repairers: Vec<String>,
}

/// Configuration shared by loopback and socketless next clusters.
#[derive(Clone, Debug)]
pub struct Options {
    /// Number of members in the genesis ensemble, including the journal stream.
    pub keepers: usize,
    pub spares: usize,
    /// Place the members and spares in this order, cycling as needed.
    pub zones: Vec<String>,
    /// The record, batch and quota limits included in genesis.
    pub limits: Limits,
    pub principals: Principals,
    /// The keeper-enforced custody quiet period included in genesis.
    pub quiet_ms: u64,
    /// Install independent attestation keys and adjustable stamp clocks.
    pub timed: bool,
    /// Fix the fixture's identities, signing keys and ephemeral session proposals.
    pub seed: Option<u64>,
    /// Keep the cluster's media here so that it can be reopened.
    pub directory: Option<PathBuf>,
    /// Create the journal stream and enroll the spares during startup.
    pub initialize: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            keepers: 3,
            spares: 0,
            zones: ["zone-a", "zone-b", "zone-c"].map(str::to_owned).to_vec(),
            limits: Limits::default(),
            principals: Principals::default(),
            quiet_ms: QUIET_MIN_MS,
            timed: false,
            seed: None,
            directory: None,
            initialize: true,
        }
    }
}

impl Options {
    /// Set up a cluster with the named writers.
    pub fn new<S: Into<String>>(writers: impl IntoIterator<Item = S>) -> Self {
        Self {
            principals: Principals {
                writers: writers.into_iter().map(Into::into).collect(),
                ..Principals::default()
            },
            ..Self::default()
        }
    }

    pub fn clients<S: Into<String>>(mut self, clients: impl IntoIterator<Item = S>) -> Self {
        self.principals
            .clients
            .extend(clients.into_iter().map(Into::into));
        self
    }

    pub fn repairers<S: Into<String>>(mut self, repairers: impl IntoIterator<Item = S>) -> Self {
        self.principals
            .repairers
            .extend(repairers.into_iter().map(Into::into));
        self
    }

    pub fn spares(mut self, spares: usize) -> Self {
        self.spares = spares;
        self
    }

    pub fn zones<S: Into<String>>(mut self, zones: impl IntoIterator<Item = S>) -> Self {
        self.zones = zones.into_iter().map(Into::into).collect();
        self
    }

    pub fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn timed(mut self) -> Self {
        self.timed = true;
        self
    }

    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Use fresh journal and keeper identities and independent disk media.
    pub fn independent(mut self) -> Self {
        self.seed = None;
        self.directory = None;
        self
    }

    pub fn directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    pub fn uninitialized(mut self) -> Self {
        self.initialize = false;
        self
    }

    pub(super) fn params(&self) -> io::Result<Params> {
        let n = u8::try_from(self.keepers).map_err(invalid)?;
        if n < 3 || n % 2 == 0 {
            return Err(invalid(
                "a cluster needs an odd number of at least three members",
            ));
        }
        if self.zones.is_empty() || self.zones.iter().any(String::is_empty) {
            return Err(invalid("a cluster needs named zones"));
        }
        if self.quiet_ms < QUIET_MIN_MS {
            return Err(invalid(
                "the custody quiet period is below the protocol minimum",
            ));
        }
        Ok(Params {
            n,
            quiet_ms: self.quiet_ms,
            quota_bytes: self.limits.quota_bytes,
            max_record_bytes: u32::try_from(self.limits.max_record_bytes).map_err(invalid)?,
            max_batch_bytes: u32::try_from(self.limits.max_append_bytes).map_err(invalid)?,
        })
    }
}

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}
