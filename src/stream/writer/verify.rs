//! Fetches proof material from keepers and authenticates it against the local anchor.

use std::sync::Arc;

use journal_contract::{JournalError, Page, Result};
use journal_history::{
    KeeperId, Lsn, StreamId,
    attest::{
        self, Anchor, Archive, Authority, Certificate, CertifiedCut, Cut, Inclusion, Leaf,
        VerifiedArchive, VerifiedChain, VerifiedCut, VerifiedLeaf, VerifiedPage,
    },
};

use crate::stream::kwire::{Refusal, Reply, Request, Transport};

pub(crate) use super::authority::authenticated::Source;

const LEAF_PAGE: u32 = 1024;

pub(crate) struct Reader {
    anchor: Arc<Anchor>,
    transport: Arc<dyn Transport>,
}

/// A keeper's stored cut, tied to the bytes from which it was verified.
pub(crate) struct Survivor {
    keeper: KeeperId,
    proof: Cut,
    verified: VerifiedCut,
}

impl Survivor {
    pub(crate) fn cut(&self) -> &VerifiedCut {
        &self.verified
    }
}

impl Reader {
    pub(crate) fn new(anchor: Arc<Anchor>, transport: Arc<dyn Transport>) -> Self {
        Self { anchor, transport }
    }

    pub(crate) fn authority(&self, stream: StreamId, proof: &Authority) -> Result<VerifiedChain> {
        attest::verify_authority(&self.anchor, stream, proof).map_err(|_| JournalError::Corrupted)
    }

    pub(crate) fn cut(&self, stream: StreamId, proof: &Cut) -> Result<VerifiedCut> {
        if proof.proof.head.statement.stream != stream {
            return Err(JournalError::Corrupted);
        }
        attest::verify_cut(&self.anchor, proof).map_err(|_| JournalError::Corrupted)
    }

    pub(crate) fn survivor(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        authority: Authority,
        head: Certificate,
    ) -> Result<Survivor> {
        let proof = Cut {
            authority,
            proof: CertifiedCut {
                end: Lsn(head.statement.size),
                root: head.statement.root,
                path: Vec::new(),
                head,
            },
        };
        let verified = self.cut(stream, &proof)?;
        Ok(Survivor {
            keeper,
            proof,
            verified,
        })
    }

    pub(crate) async fn inclusion(
        &self,
        keepers: &[KeeperId],
        cut: &Cut,
        at: Lsn,
    ) -> Result<VerifiedLeaf> {
        if at.0 == 0 || at > cut.proof.end {
            return Err(JournalError::Corrupted);
        }
        let stream = cut.proof.head.statement.stream;
        first_verified(keepers, |keeper| async move {
            let reply = self
                .transport
                .call(
                    keeper,
                    Request::Path {
                        stream,
                        at,
                        size: cut.proof.end,
                    },
                )
                .await
                .map_err(|_| JournalError::Unavailable)?;
            let Reply::Path { leaf, path } = reply else {
                return Err(proof_reply_error(reply));
            };
            let inclusion = Inclusion {
                cut: cut.clone(),
                at,
                leaf,
                path,
            };
            attest::verify_inclusion(&self.anchor, &inclusion).map_err(|_| JournalError::Corrupted)
        })
        .await
    }

    pub(crate) async fn archive(&self, keepers: &[KeeperId], cut: &Cut) -> Result<VerifiedArchive> {
        self.cut(cut.proof.head.statement.stream, cut)?;
        first_verified(keepers, |keeper| async move {
            self.archive_from(keeper, cut)
                .await
                .map(|(_, verified)| verified)
        })
        .await
    }

    pub(crate) async fn archive_proof(&self, keepers: &[KeeperId], cut: &Cut) -> Result<Archive> {
        self.cut(cut.proof.head.statement.stream, cut)?;
        first_verified(keepers, |keeper| async move {
            self.archive_from(keeper, cut)
                .await
                .map(|(archive, _)| archive)
        })
        .await
    }

    pub(crate) async fn salvage_archive(&self, survivor: &Survivor) -> Result<VerifiedArchive> {
        self.archive_from(survivor.keeper, &survivor.proof)
            .await
            .map(|(_, verified)| verified)
    }

    async fn archive_from(
        &self,
        keeper: KeeperId,
        cut: &Cut,
    ) -> Result<(Archive, VerifiedArchive)> {
        let stream = cut.proof.head.statement.stream;
        let leaves = self.leaves_through(keeper, stream, cut.proof.end).await?;
        let archive = Archive {
            cut: cut.clone(),
            leaves,
        };
        let verified =
            attest::verify_archive(&self.anchor, &archive).map_err(|_| JournalError::Corrupted)?;
        Ok((archive, verified))
    }

    async fn leaves_through(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        end: Lsn,
    ) -> Result<Vec<Leaf>> {
        let mut leaves = Vec::new();
        while (leaves.len() as u64) < end.0 {
            let have = leaves.len() as u64;
            let max = (end.0 - have).min(u64::from(LEAF_PAGE)) as u32;
            let reply = self
                .transport
                .call(
                    keeper,
                    Request::Leaves {
                        stream,
                        from: Lsn(have + 1),
                        max,
                    },
                )
                .await
                .map_err(|_| JournalError::Unavailable)?;
            let Reply::Leaves { leaves: page } = reply else {
                return Err(proof_reply_error(reply));
            };
            if page.is_empty() || page.len() > max as usize {
                return Err(JournalError::Corrupted);
            }
            leaves.extend(page);
        }
        Ok(leaves)
    }

    pub(crate) async fn salvage_read(
        &self,
        survivor: &Survivor,
        archive: &VerifiedArchive,
        from: Lsn,
        max: u32,
    ) -> Result<VerifiedPage> {
        let cut = survivor.cut();
        let stream = cut.chain().stream();
        let head = cut.end();
        if archive.cut().chain().stream() != stream
            || archive.cut().end() != head
            || archive.cut().root() != cut.root()
            || from.0 == 0
        {
            return Err(JournalError::Corrupted);
        }
        // Never ask the survivor for records outside the authenticated prefix.
        let max = u64::from(max).min(head.0.saturating_sub(from.0 - 1)) as u32;
        let reply = self
            .transport
            .call(
                survivor.keeper,
                Request::Read {
                    stream,
                    from,
                    max,
                    wait_ms: 0,
                },
            )
            .await
            .map_err(|_| JournalError::Unavailable)?;
        let Reply::Records { floor, records, .. } = reply else {
            return Err(proof_reply_error(reply));
        };
        if records.len() > max as usize || records.first().is_some_and(|(first, _)| *first != from)
        {
            return Err(JournalError::Corrupted);
        }
        let page = Page {
            floor,
            records,
            head,
        };
        attest::page_matches(archive, &page).map_err(|_| JournalError::Corrupted)
    }
}

fn proof_reply_error(reply: Reply) -> JournalError {
    match reply {
        Reply::Refused(Refusal::Trimmed { floor }) => JournalError::Trimmed { floor },
        Reply::Refused(_) => JournalError::Unavailable,
        _ => JournalError::Corrupted,
    }
}

async fn first_verified<T, F>(keepers: &[KeeperId], ask: impl Fn(KeeperId) -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut error = JournalError::Unavailable;
    for &keeper in keepers {
        match ask(keeper).await {
            Ok(value) => return Ok(value),
            Err(JournalError::Corrupted) => error = JournalError::Corrupted,
            Err(_) => {}
        }
    }
    Err(error)
}
