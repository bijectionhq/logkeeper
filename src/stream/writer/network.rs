//! What a node's handle connects through: the keeper transport, the region's
//! archive bucket, and the region's journal anchors.

use std::{io, path::Path, sync::Arc};

use journal_history::attest::Anchor;

use crate::stream::{archive::ObjectStore, kwire::Transport, transport};

/// Environment variable naming a directory of region journal anchors, one
/// `Anchor::bytes()` file per journal (SSM `/logkeeper/<region>/anchors`).
pub const ANCHORS_ENV: &str = "LOGKEEPER_ANCHORS";

pub struct Network {
    /// Mutually authenticated connections with this node's certificate.
    /// Every ballot's identity is `transport.identity_id()`.
    pub transport: Arc<dyn Transport>,
    /// The region's archive bucket, read only: hints, root objects and the
    /// archive cut. Nodes never write it; keepers write the root on `Create`
    /// (IMPLEMENTATION §8.7). Without it, walks start only from the session
    /// cache and the anchors, and `Durability::Archived` appends are refused
    /// `Unavailable`.
    pub store: Option<Arc<dyn ObjectStore>>,
    /// Each journal's anchor: its own log's first segment and initial roster.
    pub anchors: Vec<Anchor>,
}

impl Network {
    /// The deployment's discovery, archive store and anchor set.
    pub async fn from_environment(identity: transport::NodeIdentity) -> io::Result<Self> {
        let discovery = transport::environment_discovery()?;
        Self::over(transport::connect(identity, discovery)).await
    }

    /// `transport` with the environment's archive store and anchors.
    pub async fn over(transport: Arc<dyn Transport>) -> io::Result<Self> {
        let store = crate::stream::archive::environment_store().await?;
        let anchors = match std::env::var_os(ANCHORS_ENV) {
            Some(directory) => read_anchors(Path::new(&directory))?,
            None => Vec::new(),
        };
        Ok(Self {
            transport,
            store,
            anchors,
        })
    }
}

fn read_anchors(directory: &Path) -> io::Result<Vec<Anchor>> {
    let mut anchors = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path)?;
        let anchor = Anchor::decode(&bytes).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("anchor {}: {error}", path.display()),
            )
        })?;
        anchors.push(anchor);
    }
    Ok(anchors)
}
