//! Keeper addresses from DNS, a static list, or the deployment environment.

use std::{collections::HashMap, io, sync::Arc};

use logkeeper_contract::{BoxFuture, KeeperId};

use crate::certificate::{invalid, parse_node};

/// The port every keeper serves the kernel wire on.
pub const KEEPER_PORT: u16 = 5448;
/// A DNS discovery domain: keeper `<uuid>` is at `<uuid>.<domain>:5448`.
pub const DISCOVERY_ENV: &str = "LOGKEEPER_DISCOVERY";
/// A static keeper list, `<uuid>@<host:port>,...`; it wins over DNS.
pub const KEEPERS_ENV: &str = "LOGKEEPER_KEEPERS";

/// Where a keeper listens. Discovery is not trusted: the answering
/// certificate must name the keeper asked for.
pub trait Discovery: Send + Sync {
    /// A `host:port` for `keeper`.
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>>;
}

/// `<uuid>.<domain>:5448`.
#[derive(Clone, Debug)]
pub struct DnsDiscovery {
    domain: String,
}

impl DnsDiscovery {
    pub fn new(domain: String) -> Self {
        Self {
            domain: domain.trim_end_matches('.').to_owned(),
        }
    }
}

impl Discovery for DnsDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let name = format!(
            "{}.{}:{KEEPER_PORT}",
            uuid::Uuid::from_u128(keeper.0),
            self.domain
        );
        Box::pin(async move { Ok(name) })
    }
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
            let id = parse_node(id).map_err(io::Error::from)?;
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

/// The deployment's discovery: `$LOGKEEPER_KEEPERS`, else
/// `$LOGKEEPER_DISCOVERY` as a DNS domain.
pub fn environment_discovery() -> io::Result<Arc<dyn Discovery>> {
    if let Ok(list) = std::env::var(KEEPERS_ENV) {
        return Ok(Arc::new(StaticDiscovery::parse(&list)?));
    }
    match std::env::var(DISCOVERY_ENV) {
        Ok(domain) if !domain.is_empty() => Ok(Arc::new(DnsDiscovery::new(domain))),
        _ => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "set LOGKEEPER_KEEPERS or LOGKEEPER_DISCOVERY",
        )),
    }
}
