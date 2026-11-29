//! Timed originals as entries (`writer-driven-endgame.md`, section 6.3).
//!
//! The writer reserves the original's position under its sealed epoch, stages
//! the exact payload on the governing ensemble's first two members, checks
//! their samples against the attestation keys the stream's chain names and
//! appends `Timed { evidence, payload }` as its own entry. The proof is the
//! record's inclusion under a certified cut, which any reader verifies
//! against the anchor (D11).

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{Epoch, Genesis, JournalError, Lsn, Result, StreamId};
use journal_history::{
    Authority as ProofAuthority, Certificate, CertifiedLink, Chain, Cut, Inclusion, LinkIndex,
    StreamGenesis,
};
use tokio::time::Instant;

use super::{Io, KeeperId, Reply, Request, Stream, Writer};
use crate::stream::{
    proposer::driver::RPC_TIMEOUT,
    timed::{Entry, MAX_TIMED_PAYLOAD, TimedEvidence, TimedOrigin, TimedOriginal, TimedSample},
};

/// The route's provisioned limit for timed payloads.
pub(super) struct Authority {
    max_payload_bytes: usize,
}

/// How long a proof waits for a certified head that covers its record.
const PROOF_WAIT: Duration = RPC_TIMEOUT;

impl Writer {
    /// Enable timed originals of at most `max_payload_bytes`, a limit the
    /// route's keepers support.
    pub fn with_timed_original(mut self, max_payload_bytes: usize) -> Self {
        self.timed_authority = (max_payload_bytes > 0).then(|| {
            Arc::new(Authority {
                max_payload_bytes: max_payload_bytes.min(MAX_TIMED_PAYLOAD),
            })
        });
        self
    }

    pub fn maximum_timed_original_bytes(&self) -> Option<usize> {
        Some(self.timed_authority.as_ref()?.max_payload_bytes)
    }

    /// Append `payload` as the timed original `original` under the calling
    /// writer's sealed epoch and return its verified inclusion. A retry of an
    /// original that already committed returns its inclusion.
    pub async fn append_timed_original(
        &self,
        original: TimedOriginal,
        payload: Bytes,
    ) -> Result<Inclusion> {
        if !original.matches(&payload) {
            return Err(JournalError::Unavailable);
        }
        let max = self
            .maximum_timed_original_bytes()
            .ok_or(JournalError::Unavailable)?;
        if payload.len() > max {
            return Err(JournalError::TooLarge { max });
        }
        let stream = self.stream(original.stream).await?;
        let _mutation = stream.mutation.lock().await;
        let active = match self.active(&stream, original.epoch) {
            Ok(active) => active,
            // A replaced writer's original may have committed.
            Err(error) => return self.prove_timed_original(original).await.map_err(|_| error),
        };
        let entry = match active.timed_entry(original) {
            Some(entry) => entry,
            None => {
                let previous = Lsn(original.at.0 - 1);
                if active.head() != previous {
                    // A timed append may have finished while this request waited.
                    return self.prove_timed_original(original).await;
                }
                active.published(previous).await?;
                active.reserve_timed(original)?;
                active.retry_lanes();
                let ensemble = stream
                    .chain
                    .as_ref()
                    .ok_or(JournalError::Unavailable)?
                    .checkpoint()
                    .ensemble;
                let staging = [ensemble[0].keeper, ensemble[1].keeper];
                let sample = |keeper| stage(&self.io, keeper, original, payload.clone());
                let (first, second) = tokio::try_join!(sample(staging[0]), sample(staging[1]))?;
                let evidence = TimedEvidence {
                    origin: TimedOrigin { original, staging },
                    samples: [first, second],
                };
                if !evidence.verify(&ensemble) {
                    return Err(JournalError::Unavailable);
                }
                Entry::Timed {
                    evidence: Arc::new(evidence),
                    payload,
                }
            }
        };
        active.append(original.at, entry).await?;
        // The publication round's shares certify a head that covers it.
        active.published(original.at).await?;
        self.prove_timed_original(original).await
    }

    /// The verified inclusion of a committed timed original. Any reader can
    /// prove it, including after the writer has been replaced.
    pub async fn prove_timed_original(&self, original: TimedOriginal) -> Result<Inclusion> {
        if !original.valid() {
            return Err(JournalError::Unavailable);
        }
        let inclusion = self.timed_inclusion(original.stream, original.at).await?;
        let leaf = inclusion.leaf;
        let timed = leaf.timing.is_some_and(|timing| {
            timing.exclusive_cutoff_micros == original.exclusive_cutoff_micros
                && timing.receiver_certificate_sha256 == original.receiver_certificate_sha256
        });
        if !timed || leaf.payload_sha256 != original.payload_sha256 {
            return Err(JournalError::Unavailable);
        }
        Ok(inclusion)
    }

    /// Interim (P5 serves every proof through `History`): the record at `at`
    /// under a certified head that covers it, verified against the anchor. It
    /// waits briefly for such a head to form.
    async fn timed_inclusion(&self, id: StreamId, at: Lsn) -> Result<Inclusion> {
        let stream = self.stream(id).await?;
        let deadline = Instant::now() + PROOF_WAIT;
        loop {
            match self.try_inclusion(&stream, at).await {
                Err(JournalError::Unavailable) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => return result,
            }
        }
    }

    async fn try_inclusion(&self, stream: &Stream, at: Lsn) -> Result<Inclusion> {
        let (authority, chain) = self.proof_authority(stream).await?;
        let mut heads: Vec<Certificate> = self.io.transport.head(stream.id).into_iter().collect();
        heads.extend(self.stored_heads(stream).await);
        let (certificate, head) = heads
            .into_iter()
            .filter_map(|certificate| {
                let head = chain.verify_head(&certificate).ok()?;
                (head.size >= at.0).then_some((certificate, head))
            })
            .min_by_key(|(_, head)| head.size)
            .ok_or(JournalError::Unavailable)?;
        let size = Lsn(head.size);
        let cut = Cut {
            head: certificate,
            end: size,
            root: head.root,
            path: Vec::new(),
            authority,
        };
        let mut paths = FuturesUnordered::from_iter(stream.ensemble.map(|keeper| {
            self.io.call(
                keeper,
                Request::Path {
                    stream: stream.id,
                    at,
                    size,
                },
            )
        }));
        while let Some(reply) = paths.next().await {
            if let Ok(Reply::Path { leaf, path }) = reply {
                let inclusion = Inclusion {
                    leaf,
                    path,
                    cut: cut.clone(),
                };
                if inclusion.verify(&self.anchor).is_ok() {
                    return Ok(inclusion);
                }
            }
        }
        Err(JournalError::Unavailable)
    }

    /// The certified heads the stream's members store.
    async fn stored_heads(&self, stream: &Stream) -> Vec<Certificate> {
        let checks = FuturesUnordered::from_iter(stream.ensemble.map(|keeper| {
            self.io.call(
                keeper,
                Request::Check {
                    stream: stream.id,
                    epoch: Epoch(0),
                },
            )
        }));
        checks
            .filter_map(|reply| async move {
                match reply {
                    Ok(Reply::Checked(view)) => view.certified,
                    _ => None,
                }
            })
            .collect()
            .await
    }

    /// The chain a proof rests on, verified against the anchor: the journal
    /// links through the genesis's roster link, the genesis, and the longest
    /// run of certified stream links a member serves.
    async fn proof_authority(&self, stream: &Stream) -> Result<(ProofAuthority, Chain)> {
        let mut served = chains(&self.io, stream.ensemble, stream.id, LinkIndex(0)).await;
        served.sort_by_key(|(_, links)| std::cmp::Reverse(links.len()));
        let mut journals: Option<Vec<Vec<CertifiedLink>>> = None;
        for (genesis, links) in served {
            let Ok(fields) = StreamGenesis::parse(&genesis) else {
                continue;
            };
            let roster_link = fields.roster_link;
            if journals.is_none() {
                journals = Some(if roster_link == LinkIndex(0) {
                    vec![Vec::new()]
                } else {
                    let keepers = self.journal_keepers();
                    chains(&self.io, keepers, self.anchor.stream(), LinkIndex(1))
                        .await
                        .into_iter()
                        .map(|(_, links)| links)
                        .collect()
                });
            }
            for journal in journals.iter().flatten() {
                let authority = ProofAuthority {
                    journal: journal
                        .iter()
                        .filter(|link| link.link.index <= roster_link)
                        .cloned()
                        .collect(),
                    genesis: genesis.clone(),
                    links: links.clone(),
                };
                if let Ok(chain) = authority.verify(&self.anchor, stream.id) {
                    return Ok((authority, chain));
                }
            }
        }
        Err(JournalError::Unavailable)
    }

    /// Keepers that may hold the journal chain: the anchor's ensemble and
    /// the keepers named in the journal URL.
    fn journal_keepers(&self) -> Vec<KeeperId> {
        let mut keepers: Vec<KeeperId> = self
            .anchor
            .ensemble()
            .iter()
            .map(|member| member.keeper)
            .collect();
        for keeper in self.keepers.iter() {
            if !keepers.contains(keeper) {
                keepers.push(*keeper);
            }
        }
        keepers
    }
}

/// The genesis and certified links each of `keepers` serves for `stream`
/// from `from`, unverified.
async fn chains(
    io: &Io,
    keepers: impl IntoIterator<Item = KeeperId>,
    stream: StreamId,
    from: LinkIndex,
) -> Vec<(Genesis, Vec<CertifiedLink>)> {
    FuturesUnordered::from_iter(
        keepers
            .into_iter()
            .map(|keeper| io.call(keeper, Request::Chain { stream, from })),
    )
    .filter_map(|reply| async move {
        match reply {
            Ok(Reply::Chain { genesis, links }) => Some((genesis, links)),
            _ => None,
        }
    })
    .collect()
    .await
}

async fn stage(
    io: &Io,
    keeper: KeeperId,
    original: TimedOriginal,
    payload: Bytes,
) -> Result<TimedSample> {
    match io
        .call(
            keeper,
            Request::StageOriginal {
                stream: original.stream,
                original,
                payload,
            },
        )
        .await?
    {
        Reply::OriginalSample(sample) => Ok(sample),
        _ => Err(JournalError::Unavailable),
    }
}
