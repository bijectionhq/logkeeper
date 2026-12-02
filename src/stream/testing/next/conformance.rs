use std::{io, sync::Arc};

use journal_contract::conformance::next::{self, Clients};
use journal_contract::next::{Journal, JournalError};

use super::{Cluster, Options};

pub(super) const WRITERS: [&str; 3] = [
    "urn:logkeeper:client:conformance-1",
    "urn:logkeeper:client:conformance-2",
    "urn:logkeeper:client:conformance-3",
];
pub(super) const READER: &str = "urn:logkeeper:client:conformance-reader";

impl Options {
    /// Settings for the C1–C7 and history conformance fixtures.
    pub fn conformance() -> Self {
        Self::new(WRITERS)
            .clients([READER])
            .spares(1)
            .limits(next::LIMITS)
    }
}

impl Cluster {
    pub async fn conformance(&self) -> io::Result<()> {
        let [first, second, third] = WRITERS;
        let active = self.journal(first)?;
        let clients = Clients {
            writers: [
                Arc::new(active.clone()),
                Arc::new(self.journal(second)?),
                Arc::new(self.journal(third)?),
            ],
            restart: Arc::new(self.journal(first)?),
            unauthorized: Arc::new(self.journal(READER)?) as Arc<dyn Journal>,
        };
        let active = &active;
        next::run_with_clock(
            clients,
            |nonce| self.genesis(nonce),
            tokio::time::sleep,
            |stream| async move {
                self.move_active(active, stream)
                    .await
                    .map_err(|_| JournalError::Unavailable)
            },
        )
        .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn socketless_kernel_cluster() {
        let mut cluster = Cluster::in_memory(Options::conformance().seed(86))
            .await
            .unwrap();
        cluster.conformance().await.unwrap();
        cluster.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn loopback_kernel_cluster() {
        let mut cluster = Cluster::start(Options::conformance().seed(87))
            .await
            .unwrap();
        cluster.conformance().await.unwrap();
        cluster.shutdown().await.unwrap();
    }
}
