//! Explicit keeper addresses.

use std::{collections::HashMap, io};

use logkeeper_contract::{BoxFuture, KeeperId};

use crate::certificate::{invalid, parse_node};

/// The port every keeper serves the kernel wire on.
pub const KEEPER_PORT: u16 = 5448;
/// Where a keeper listens. Discovery is not trusted: the answering
/// certificate must name the keeper asked for.
pub trait Discovery: Send + Sync {
    /// A `host:port` for `keeper`.
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>>;
}

/// A fixed keeper list, for tests and small deployments.
#[derive(Clone, Debug, Default)]
pub struct StaticDiscovery {
    keepers: HashMap<KeeperId, String>,
}

impl StaticDiscovery {
    pub fn new(keepers: impl IntoIterator<Item = (KeeperId, String)>) -> Self {
        Self {
            keepers: keepers.into_iter().collect(),
        }
    }

    /// Parse `<uuid>@<host:port>,...`.
    pub fn parse(list: &str) -> io::Result<Self> {
        let mut keepers = HashMap::new();
        for entry in list.split(',').filter(|entry| !entry.is_empty()) {
            let (id, address) = entry
                .split_once('@')
                .ok_or_else(|| invalid("keeper entries are <uuid>@<host:port>"))?;
            let id = KeeperId(parse_node(id).map_err(io::Error::from)?.0);
            if address.is_empty() || keepers.insert(id, address.to_owned()).is_some() {
                return Err(invalid("empty or duplicate keeper entry"));
            }
        }
        Ok(Self { keepers })
    }
}

impl Discovery for StaticDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let address = self.keepers.get(&keeper).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "keeper not in the static list")
        });
        Box::pin(async move { address })
    }
}
