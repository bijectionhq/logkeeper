use std::time::Duration;

use bytes::Bytes;
use journal_contract::Genesis;
use journal_contract::{Epoch, Journal, JournalError, Lsn, Result, StreamId, StreamKey};
use journal_history::{
    History, OpeningLookup, OpeningOwner, OpeningRecord, OpeningSplit, OpeningWitness,
    child_namespace_genesis, keyed_genesis,
};

use super::{Stream, Writer};

const ATTEMPTS: usize = 16;

enum Opening {
    Selected(OpeningRecord),
    Frozen(Lsn, OpeningSplit),
}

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

        let mut namespace = key.namespace();
        let mut witnesses = Vec::new();
        loop {
            let owner = self.opening_owner(namespace).await?;
            if !owner.owns(key) || owner.frozen.len() != witnesses.len() {
                return Err(JournalError::Corrupted);
            }
            let opening = match self.commit_opening(namespace, key, &witnesses).await {
                Err(JournalError::Full { .. }) => {
                    let (at, split) = self.freeze_opening_namespace(namespace, owner).await?;
                    Opening::Frozen(at, split)
                }
                result => result?,
            };
            let record = match opening {
                Opening::Selected(record) => record,
                Opening::Frozen(at, split) => {
                    let head = split.root.map_or(Lsn(0), |(head, _)| head);
                    let (lookup, witness) = self
                        .lookup_opening(namespace, key, head, None, true)
                        .await?;
                    if let Some(record) = lookup.existing().map_err(corrupted)? {
                        record.clone()
                    } else {
                        OpeningLookup::verify_absence(key, split.root, &witness)
                            .map_err(corrupted)?;
                        let side = usize::from(
                            split.range.children().map_err(corrupted)?[1].contains(key),
                        );
                        namespace = self
                            .adopt_opening_child(namespace, at, &split, side)
                            .await?;
                        witnesses.push(witness);
                        continue;
                    }
                }
            };
            let at = record.position();
            let receipt = self.inclusion(namespace, at, at).await?;
            let genesis = keyed_genesis(self.anchor(), &record, &receipt).map_err(corrupted)?;
            return self.create(genesis).await;
        }
    }

    /// Freeze first opens on this namespace. Each certified child takes one
    /// half of the keys and can be created again using the same decision.
    pub async fn split_opening_namespace(&self, namespace: StreamId) -> Result<[StreamId; 2]> {
        let owner = self.opening_owner(namespace).await?;
        owner.range.children().map_err(corrupted)?;
        let (at, split) = self.freeze_opening_namespace(namespace, owner).await?;
        let (left, right) = tokio::join!(
            self.adopt_opening_child(namespace, at, &split, 0),
            self.adopt_opening_child(namespace, at, &split, 1),
        );
        Ok([left?, right?])
    }

    async fn opening_owner(&self, namespace: StreamId) -> Result<OpeningOwner> {
        let chain = self.chain_of(namespace).await?;
        if chain.deleted {
            return Err(JournalError::Corrupted);
        }
        OpeningOwner::from_genesis(&chain.genesis).map_err(corrupted)
    }

    async fn adopt_opening_child(
        &self,
        namespace: StreamId,
        at: Lsn,
        split: &OpeningSplit,
        side: usize,
    ) -> Result<StreamId> {
        let receipt = self.inclusion(namespace, at, at).await?;
        let genesis =
            child_namespace_genesis(self.anchor(), split, &receipt, side).map_err(corrupted)?;
        let address = genesis.stream_id();
        match self.head(address).await {
            Ok(_) => Ok(address),
            Err(error @ (JournalError::Deleted | JournalError::Corrupted)) => Err(error),
            Err(_) => self.create(genesis).await,
        }
    }

    async fn freeze_opening_namespace(
        &self,
        namespace: StreamId,
        owner: OpeningOwner,
    ) -> Result<(Lsn, OpeningSplit)> {
        let stream = self.stream(namespace).await?;
        let _opening = stream.opening.get_or_init(Default::default).lock().await;
        let mut placements: Option<[Genesis; 2]> = None;
        let mut rejected = None;
        for attempt in 0..ATTEMPTS {
            opening_retry(attempt).await;
            let (head, record) = self.opening_head(namespace).await?;
            let root = match record {
                Some(bytes) => {
                    if let Some(split) = OpeningSplit::decode(&bytes).map_err(corrupted)? {
                        return Ok((head, split));
                    }
                    Some((
                        head,
                        OpeningRecord::decode(head, &bytes)
                            .map_err(corrupted)?
                            .digest(),
                    ))
                }
                None => None,
            };
            let placements = match &placements {
                Some(placements) => placements.clone(),
                None => placements
                    .insert([
                        self.namespace_genesis().await?,
                        self.namespace_genesis().await?,
                    ])
                    .clone(),
            };
            let split = OpeningSplit {
                source: namespace,
                namespace: owner.namespace,
                range: owner.range,
                journal: owner.journal,
                root,
                placements,
            };
            let at = Lsn(head.0.checked_add(1).ok_or(JournalError::Corrupted)?);
            if self
                .append_opening(&stream, head, at, split.bytes(), &mut rejected)
                .await?
            {
                return Ok((at, split));
            }
        }
        Err(JournalError::Unavailable)
    }

    async fn commit_opening(
        &self,
        namespace: StreamId,
        key: StreamKey,
        witnesses: &[OpeningWitness],
    ) -> Result<Opening> {
        let stream = self.stream(namespace).await?;
        let _opening = stream.opening.get_or_init(Default::default).lock().await;
        let mut placement: Option<Genesis> = None;
        let mut rejected = None;
        for attempt in 0..ATTEMPTS {
            opening_retry(attempt).await;
            let (head, last) = self.opening_head(namespace).await?;
            if let Some(bytes) = &last
                && let Some(split) = OpeningSplit::decode(bytes).map_err(corrupted)?
            {
                return Ok(Opening::Frozen(head, split));
            }

            let (lookup, _) = self
                .lookup_opening(namespace, key, head, last, false)
                .await?;
            if let Some(record) = lookup.existing().map_err(corrupted)? {
                return Ok(Opening::Selected(record.clone()));
            }
            let placement = match &placement {
                Some(genesis) => genesis.clone(),
                None => placement.insert(self.genesis().await?).clone(),
            };
            let record = lookup
                .insert_with_witnesses(placement, witnesses.to_vec())
                .map_err(corrupted)?;
            if self
                .append_opening(
                    &stream,
                    head,
                    record.position(),
                    record.bytes(),
                    &mut rejected,
                )
                .await?
            {
                return Ok(Opening::Selected(record));
            }
        }
        Err(JournalError::Unavailable)
    }

    async fn append_opening(
        &self,
        stream: &std::sync::Arc<Stream>,
        head: Lsn,
        at: Lsn,
        bytes: Vec<u8>,
        rejected: &mut Option<Epoch>,
    ) -> Result<bool> {
        let active = stream
            .active
            .lock()
            .as_ref()
            .filter(|active| !active.closed() && Some(active.epoch) != *rejected)
            .map(|active| active.epoch);
        let epoch = if let Some(epoch) = active {
            epoch
        } else {
            let Epoch(current) = self.promised(stream).await?;
            let epoch = Epoch(current.checked_add(1).ok_or(JournalError::Unavailable)?);
            match self.seal(stream.id, epoch).await {
                Ok(sealed) if sealed == head => (),
                Ok(_) | Err(JournalError::Fenced { .. } | JournalError::Unavailable) => {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            }
            epoch
        };
        match self.append(stream.id, epoch, at, vec![bytes.into()]).await {
            Ok(committed) if committed == at => Ok(true),
            Ok(_) => Err(JournalError::Corrupted),
            Err(JournalError::Conflict { .. }) => Ok(false),
            Err(JournalError::Fenced { .. } | JournalError::Unavailable) => {
                *rejected = Some(epoch);
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    async fn opening_head(&self, namespace: StreamId) -> Result<(Lsn, Option<Bytes>)> {
        let head = self.head(namespace).await?;
        let record = if head.0 == 0 {
            None
        } else {
            Some(self.read_opening(namespace, head, head).await?)
        };
        Ok((head, record))
    }

    async fn lookup_opening(
        &self,
        namespace: StreamId,
        key: StreamKey,
        head: Lsn,
        mut first: Option<Bytes>,
        prove: bool,
    ) -> Result<(OpeningLookup, OpeningWitness)> {
        let mut lookup = OpeningLookup::new(key, head);
        let mut witness = Vec::new();
        while let Some(at) = lookup.next_position() {
            let bytes = match first.take() {
                Some(bytes) => bytes,
                None => self.read_opening(namespace, at, head).await?,
            };
            if prove {
                let record = OpeningRecord::decode(at, &bytes).map_err(corrupted)?;
                witness.push((at, record.commitment_bytes()));
            }
            lookup.read(&bytes).map_err(corrupted)?;
        }
        Ok((lookup, witness))
    }

    async fn read_opening(&self, namespace: StreamId, at: Lsn, head: Lsn) -> Result<Bytes> {
        let page = self.read(namespace, at, 1, Duration::ZERO).await?;
        let [(position, bytes)] = page.records.as_slice() else {
            return Err(JournalError::Unavailable);
        };
        if page.floor != Lsn(1) || *position != at {
            return Err(JournalError::Corrupted);
        }
        if page.head < head {
            return Err(JournalError::Unavailable);
        }
        Ok(bytes.clone())
    }
}

async fn opening_retry(attempt: usize) {
    if attempt != 0 {
        tokio::time::sleep(Duration::from_millis((attempt as u64) * 2)).await;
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
    async fn opening_range_split_reserves_space_and_onboards_after_the_claim_budget_fills() {
        const CLIENT: &str = "urn:logkeeper:client:opener";
        let mut options = Options::new([CLIENT]);
        options.limits.stream_quota_bytes = 4_096;
        let cluster = Cluster::in_memory(options).await.unwrap();
        let writer = cluster.journal(CLIENT).unwrap();
        let namespace = writer.create(writer.namespace_genesis().await.unwrap()).await.unwrap();
        let mut keys = Vec::new();
        for number in 1..=32 {
            let key = StreamKey::new(writer.anchor().journal().0, namespace, [number; 32]).unwrap();
            assert_eq!(writer.open_keyed(key).await.unwrap(), key.stream_id());
            keys.push(key);
            let (_, last) = writer.opening_head(namespace).await.unwrap();
            if OpeningSplit::is_record(&last.unwrap()) {
                break;
            }
        }
        assert!(keys.len() < 32);
        let reopened = cluster.journal(CLIENT).unwrap();
        for key in keys {
            assert_eq!(reopened.open_keyed(key).await.unwrap(), key.stream_id());
        }
    }

    #[tokio::test]
    async fn opening_range_split_preserves_selection_across_keeper_replacement() {
        const FIRST: &str = "urn:logkeeper:client:first";
        const SECOND: &str = "urn:logkeeper:client:second";
        let mut cluster = Cluster::in_memory(Options::new([FIRST, SECOND]).spares(3))
            .await
            .unwrap();
        let first = cluster.journal(FIRST).unwrap();
        let second = cluster.journal(SECOND).unwrap();
        let namespace = first
            .create(first.namespace_genesis().await.unwrap())
            .await
            .unwrap();
        let owner = first.opening_owner(namespace).await.unwrap();
        let low = owner.range.children().unwrap()[0];
        let key = |number: u8| {
            StreamKey::new(first.anchor().journal().0, namespace, [number; 32]).unwrap()
        };
        let mut keys = (0..=u8::MAX).map(key).filter(|key| low.contains(*key));
        let existing = keys.next().unwrap();
        let vacant = keys.next().unwrap();
        let next = keys.next().unwrap();

        let Opening::Selected(selected) = first
            .commit_opening(namespace, existing, &[])
            .await
            .unwrap()
        else {
            panic!("expected an opening decision");
        };
        let (at, split) = first
            .freeze_opening_namespace(namespace, owner)
            .await
            .unwrap();
        assert_eq!(at, Lsn(2));
        let source_epoch = cluster.move_stream(namespace).await.unwrap();
        let member = cluster
            .journal(SECOND)
            .unwrap()
            .ensemble(namespace)
            .await
            .unwrap()[0];
        cluster.stop(member).await.unwrap();
        cluster.restart(member).await.unwrap();

        let (left, right) = tokio::join!(second.open_keyed(vacant), first.open_keyed(vacant));
        assert_eq!(left.unwrap(), vacant.stream_id());
        assert_eq!(right.unwrap(), vacant.stream_id());
        let children = second.split_opening_namespace(namespace).await.unwrap();
        let child_epoch = cluster.move_stream(children[0]).await.unwrap();
        let restarted = cluster.journal(SECOND).unwrap();
        assert_eq!(
            restarted.open_keyed(existing).await.unwrap(),
            existing.stream_id()
        );
        let existing_proof = restarted
            .verified_authority(existing.stream_id())
            .await
            .unwrap()
            .0;
        assert_eq!(
            existing_proof.genesis.keyed().unwrap().placement,
            selected.placement().as_bytes()
        );
        existing_proof
            .verify(restarted.anchor(), existing.stream_id())
            .unwrap();

        let (frozen, witness) = restarted
            .lookup_opening(namespace, vacant, Lsn(1), None, true)
            .await
            .unwrap();
        OpeningLookup::verify_absence(vacant, split.root, &witness).unwrap();
        let proposed = frozen.insert(restarted.genesis().await.unwrap()).unwrap();
        let epoch = Epoch(source_epoch.0 + 1);
        assert_eq!(restarted.seal(namespace, epoch).await.unwrap(), at);
        let mut before_freeze = OpeningLookup::new(next, Lsn(2));
        before_freeze.read(&proposed.bytes()).unwrap();
        while let Some(at) = before_freeze.next_position() {
            before_freeze
                .read(&restarted.read_opening(namespace, at, Lsn(1)).await.unwrap())
                .unwrap();
        }
        let late = before_freeze
            .insert(restarted.genesis().await.unwrap())
            .unwrap();
        assert!(
            restarted
                .append(namespace, epoch, late.position(), vec![late.bytes().into()])
                .await
                .is_err()
        );
        assert_eq!(restarted.head(namespace).await.unwrap(), at);

        let (child, _) = restarted
            .lookup_opening(children[0], existing, Lsn(1), None, false)
            .await
            .unwrap();
        let duplicate = child
            .insert_with_witnesses(restarted.genesis().await.unwrap(), vec![witness])
            .unwrap();
        let epoch = Epoch(child_epoch.0 + 1);
        restarted.seal(children[0], epoch).await.unwrap();
        assert!(
            restarted
                .append(
                    children[0],
                    epoch,
                    duplicate.position(),
                    vec![duplicate.bytes().into()]
                )
                .await
                .is_err()
        );
        assert_eq!(restarted.head(children[0]).await.unwrap(), Lsn(1));
        assert_eq!(restarted.head(children[1]).await.unwrap(), Lsn(0));
    }

    #[tokio::test]
    async fn keyed_opener_reuses_its_seal_until_another_writer_takes_over() {
        const FIRST: &str = "urn:logkeeper:client:first";
        const SECOND: &str = "urn:logkeeper:client:second";
        let cluster = Cluster::in_memory(Options::new([FIRST, SECOND]))
            .await
            .unwrap();
        let first = cluster.journal(FIRST).unwrap();
        let second = cluster.journal(SECOND).unwrap();
        let namespace = first
            .create(first.namespace_genesis().await.unwrap())
            .await
            .unwrap();
        let key = |number: u8| {
            StreamKey::new(first.anchor().journal().0, namespace, [number; 32]).unwrap()
        };
        let seals = |authority: &journal_history::Authority| {
            authority
                .links
                .iter()
                .filter(|link| matches!(link.link.kind, journal_history::LinkKind::Seal { .. }))
                .count()
        };

        for number in 1..=3 {
            let key = key(number);
            assert_eq!(first.open_keyed(key).await.unwrap(), key.stream_id());
        }
        assert_eq!(first.head(namespace).await.unwrap(), Lsn(3));
        assert_eq!(
            seals(&first.verified_authority(namespace).await.unwrap().0),
            1
        );

        second.open_keyed(key(4)).await.unwrap();
        first.open_keyed(key(5)).await.unwrap();
        assert_eq!(first.head(namespace).await.unwrap(), Lsn(5));
        assert_eq!(
            seals(&first.verified_authority(namespace).await.unwrap().0),
            3
        );
        for number in 1..=5 {
            assert_eq!(
                second.open_keyed(key(number)).await.unwrap(),
                key(number).stream_id()
            );
        }
        assert_eq!(second.head(namespace).await.unwrap(), Lsn(5));
    }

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
