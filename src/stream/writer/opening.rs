use std::time::Duration;

use journal_contract::{Epoch, Journal, JournalError, Lsn, Result, StreamId, StreamKey};
use journal_history::{History, OpeningLookup, OpeningRecord, StreamGenesis, keyed_genesis};

use super::Writer;

const ATTEMPTS: usize = 16;

impl Writer {
    /// Open the exact key, creating its selected stream if an earlier opener
    /// stopped after the opening decision committed.
    pub async fn open_keyed(&self, key: StreamKey) -> Result<StreamId> {
        if key.journal() != self.anchor().journal().0 {
            return Err(JournalError::Corrupted);
        }
        let address = key.stream_id();
        match self.head(address).await {
            Ok(_) => return Ok(address),
            Err(error @ (JournalError::Deleted | JournalError::Corrupted)) => return Err(error),
            Err(_) => (),
        }

        let namespace = self.chain_of(key.namespace()).await?;
        if !StreamGenesis::is_namespace(&namespace.genesis) || namespace.deleted {
            return Err(JournalError::Corrupted);
        }
        let mut placement: Option<journal_contract::Genesis> = None;
        for attempt in 0..ATTEMPTS {
            if attempt != 0 {
                tokio::time::sleep(Duration::from_millis((attempt as u64) * 2)).await;
            }
            let head = self.head(key.namespace()).await?;
            let lookup = self.lookup_opening(key, head).await?;
            let record = if let Some(record) = lookup.existing().map_err(corrupted)? {
                record.clone()
            } else {
                let genesis = match &placement {
                    Some(genesis) => genesis.clone(),
                    None => placement.insert(self.genesis().await?).clone(),
                };
                let record = lookup.insert(genesis).map_err(corrupted)?;
                let stream = self.stream(key.namespace()).await?;
                let Epoch(current) = self.promised(&stream).await?;
                let epoch = Epoch(current.checked_add(1).ok_or(JournalError::Unavailable)?);
                match self.seal(key.namespace(), epoch).await {
                    Ok(sealed) if sealed == head => (),
                    Ok(_) | Err(JournalError::Fenced { .. } | JournalError::Unavailable) => {
                        continue;
                    }
                    Err(error) => return Err(error),
                }
                match self
                    .append(
                        key.namespace(),
                        epoch,
                        record.position(),
                        vec![record.bytes().into()],
                    )
                    .await
                {
                    Ok(committed) if committed == record.position() => record,
                    Ok(_) => return Err(JournalError::Corrupted),
                    Err(
                        JournalError::Fenced { .. }
                        | JournalError::Conflict { .. }
                        | JournalError::Unavailable,
                    ) => continue,
                    Err(error) => return Err(error),
                }
            };
            let at = record.position();
            let receipt = self.inclusion(key.namespace(), at, at).await?;
            let genesis = keyed_genesis(self.anchor(), &record, &receipt).map_err(corrupted)?;
            return self.create(genesis).await;
        }
        Err(JournalError::Unavailable)
    }

    async fn lookup_opening(&self, key: StreamKey, head: Lsn) -> Result<OpeningLookup> {
        let mut lookup = OpeningLookup::new(key, head);
        while let Some(at) = lookup.next_position() {
            let page = self.read(key.namespace(), at, 1, Duration::ZERO).await?;
            let [(position, bytes)] = page.records.as_slice() else {
                return Err(JournalError::Unavailable);
            };
            if page.floor != Lsn(1) || *position != at {
                return Err(JournalError::Corrupted);
            }
            if page.head < head {
                return Err(JournalError::Unavailable);
            }
            lookup.read(bytes).map_err(corrupted)?;
        }
        Ok(lookup)
    }
}

fn corrupted(_: journal_history::ProofError) -> JournalError {
    JournalError::Corrupted
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use crate::stream::testing::{Cluster, Options};

    #[tokio::test]
    async fn keyed_open_preserves_one_history_across_openers_and_owner_moves() {
        const FIRST: &str = "urn:logkeeper:client:first";
        const SECOND: &str = "urn:logkeeper:client:second";
        let cluster = Cluster::in_memory(Options::new([FIRST, SECOND]).spares(3))
            .await
            .unwrap();
        let first = cluster.journal(FIRST).unwrap();
        let second = cluster.journal(SECOND).unwrap();
        let namespace = first
            .create(first.namespace_genesis().await.unwrap())
            .await
            .unwrap();
        let key = StreamKey::new(first.anchor().journal().0, namespace, [1; 32]).unwrap();
        let stream = key.stream_id();
        let (left, right) = tokio::join!(first.open_keyed(key), second.open_keyed(key));
        assert_eq!((left.unwrap(), right.unwrap()), (stream, stream));
        assert_eq!(first.head(namespace).await.unwrap(), Lsn(1));

        first.seal(stream, Epoch(1)).await.unwrap();
        first
            .append(stream, Epoch(1), Lsn(1), vec!["before handoff".into()])
            .await
            .unwrap();
        let before = first.inclusion(stream, Lsn(1), Lsn(1)).await.unwrap();
        cluster.move_stream(namespace).await.unwrap();
        let moved = cluster.move_stream(stream).await.unwrap();

        let restarted = cluster.journal(SECOND).unwrap();
        assert_eq!(restarted.open_keyed(key).await.unwrap(), stream);
        let other = StreamKey::new(first.anchor().journal().0, namespace, [2; 32]).unwrap();
        assert_eq!(
            restarted.open_keyed(other).await.unwrap(),
            other.stream_id()
        );
        assert_eq!(restarted.head(namespace).await.unwrap(), Lsn(2));
        let epoch = Epoch(moved.0 + 1);
        restarted.seal(stream, epoch).await.unwrap();
        restarted
            .append(stream, epoch, Lsn(2), vec!["after handoff".into()])
            .await
            .unwrap();
        let after = restarted.inclusion(stream, Lsn(1), Lsn(2)).await.unwrap();
        let consistent = restarted
            .consistency(before.cut.clone(), after.cut.clone())
            .await
            .unwrap();
        consistent.verify(restarted.anchor()).unwrap();
        assert_eq!(
            before.verify(restarted.anchor()).unwrap(),
            after.verify(restarted.anchor()).unwrap()
        );

        restarted.delete(stream).await.unwrap();
        assert_eq!(
            cluster.journal(FIRST).unwrap().open_keyed(key).await,
            Err(JournalError::Deleted)
        );
    }
}
