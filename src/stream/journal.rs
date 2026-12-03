//! Journals: roster enrollment, a journal's bootstrap, and the operator that
//! writes roster records to a journal's own log (SPEC §4, CONTRACT §5).
//!
//! `logkeeper journal kernel init` asks the bootstrap keepers for their
//! roster entries. Each answers `Enrollment` with its newest history key, its
//! attestation key and its zone, and proves possession of the key. The anchor
//! is the journal log's first segment over those entries under a fresh
//! `JournalId`; init joins it on every member and writes the anchor. Later
//! keepers join the roster through `RosterRecord`s on the journal log.

use std::{io, time::Duration};

use journal_history::{JournalId, KeeperId, Signer};

const POSSESSION_DOMAIN: &[u8] = b"logkeeper/possession\0";

fn possession_message(keeper: KeeperId, key: &[u8; 32]) -> Vec<u8> {
    [POSSESSION_DOMAIN, &keeper.0.to_be_bytes(), key].concat()
}

/// Prove possession of this keeper's enrollment key to the journal tool.
pub fn sign_possession(keeper: KeeperId, signer: &Signer) -> [u8; 64] {
    signer.sign(&possession_message(keeper, &signer.public_key()))
}

/// Check possession against the keeper and history key named in enrollment.
pub fn verify_possession(keeper: KeeperId, key: &[u8; 32], signature: &[u8; 64]) -> bool {
    journal_history::verify_signature(key, &possession_message(keeper, key), signature)
}

/// A fresh journal identity.
pub fn new_journal_id() -> JournalId {
    loop {
        let id = uuid::Uuid::new_v4().as_u128();
        if id != 0 {
            return JournalId(id);
        }
    }
}

/// Retries `call` until it succeeds, it is refused permanently, or `until`.
async fn retry<T, F, Fut>(until: tokio::time::Instant, mut call: F) -> io::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = io::Result<T>>,
{
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
                ) =>
            {
                return Err(error);
            }
            Err(error) if tokio::time::Instant::now() >= until => return Err(error),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Bootstrap and enrollment for the authenticated kernel journal.
pub mod kernel {
    use std::{collections::BTreeSet, io, time::Duration};

    use futures::future::try_join_all;
    use journal_history::{
        JournalId, KeeperId, Signer,
        attest::{Anchor, RosterEntry},
        kernel::{Genesis, Member, Params},
    };

    use journal_contract::next::Scope;

    use crate::stream::kwire::{KReply, KRequest, Reply, Request, Transport};

    use super::{invalid, retry, sign_possession, verify_possession};

    #[cfg(feature = "stream")]
    pub use operator::{Operator, RosterOperation};

    #[cfg(feature = "stream")]
    mod operator {
        use std::{io, time::Duration};

        use bytes::Bytes;
        use journal_contract::next::{Epoch, Journal, JournalError, Mode, Reader, Tenure};
        use journal_history::{
            JournalId, KeeperId, Lsn, StreamId,
            attest::{RosterEntry, RosterRecord},
        };

        use crate::stream::writer::Keepers;

        use super::{enrolled, invalid};

        const OPERATOR_DEADLINE: Duration = Duration::from_secs(60);

        #[derive(Clone, Copy)]
        pub enum RosterOperation {
            Enroll(KeeperId),
            Rotate(KeeperId),
            Retire(KeeperId),
        }

        /// The operator writes roster records to a journal's own log through
        /// an ordinary session: claim, read the folded roster, append,
        /// release to nobody so the next writer is granted at once.
        pub struct Operator {
            keepers: Keepers,
            journal: JournalId,
        }

        impl Operator {
            pub fn new(keepers: Keepers, journal: JournalId) -> Self {
                Self { keepers, journal }
            }

            /// Checks the keeper's possession of its keys, then appends the
            /// record. Idempotent.
            pub async fn change_roster(&self, operation: RosterOperation) -> io::Result<Lsn> {
                let record = match operation {
                    RosterOperation::Enroll(keeper) | RosterOperation::Rotate(keeper) => {
                        let entry = enrolled(self.keepers.transport().as_ref(), keeper).await?;
                        match operation {
                            RosterOperation::Enroll(_) => RosterRecord::Enroll(entry),
                            _ => RosterRecord::Rotate(entry),
                        }
                    }
                    RosterOperation::Retire(keeper) => RosterRecord::Retire(keeper),
                };
                self.keepers.change_roster_of(self.journal, record).await
            }

            pub async fn end(&self, size: Lsn) -> io::Result<()> {
                let log = journal_log(&self.keepers, self.journal)?;
                let (epoch, _) = match claim(&self.keepers, log).await {
                    Ok(sealed) => sealed,
                    Err(error)
                        if matches!(
                            error.get_ref().and_then(|inner| inner.downcast_ref::<JournalError>()),
                            Some(JournalError::Ended { size: current }) if *current == size
                        ) =>
                    {
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                // A journal log is never disposed: its roster outlives it.
                match self.keepers.end(log, epoch, size, false).await {
                    Ok(()) => Ok(()),
                    Err(JournalError::Ended { size: current }) if current == size => Ok(()),
                    Err(error) => {
                        let _ = Journal::release(&self.keepers, log, epoch, None).await;
                        Err(io::Error::other(error))
                    }
                }
            }
        }

        impl Keepers {
            /// Appends `record` to this handle's journal log and returns its
            /// position, or the roster's end if the roster already reflects
            /// it (idempotent `Enroll`/`Rotate`/`Retire`). The caller is the
            /// journal's pool manager or an operator in the anchor's scope.
            pub async fn change_roster(&self, record: RosterRecord) -> io::Result<Lsn> {
                self.change_roster_of(self.journal(), record).await
            }

            /// [`Keepers::change_roster`] on `journal`'s log.
            pub async fn change_roster_of(
                &self,
                journal: JournalId,
                record: RosterRecord,
            ) -> io::Result<Lsn> {
                let log = journal_log(self, journal)?;
                let (epoch, head) = claim(self, log).await?;
                let result = async {
                    let roster = self
                        .journal_roster(journal, true)
                        .await
                        .map_err(io::Error::other)?;
                    if roster.at != head {
                        return Err(io::Error::other(JournalError::Unavailable));
                    }
                    let unchanged = match &record {
                        RosterRecord::Enroll(entry) | RosterRecord::Rotate(entry) => roster
                            .entries
                            .iter()
                            .any(|current: &RosterEntry| current == entry),
                        RosterRecord::Retire(keeper) => roster.get(*keeper).is_none(),
                        // A snapshot that restates the roster in force adds
                        // nothing; one that differs is never appended here.
                        RosterRecord::Snapshot(entries) => {
                            let mut current = roster.entries.clone();
                            current.sort_by_key(|entry| entry.member.keeper);
                            if current != *entries {
                                return Err(invalid("a roster snapshot must restate the roster"));
                            }
                            false
                        }
                    };
                    if unchanged {
                        return Ok(head);
                    }
                    let at = Lsn(head
                        .0
                        .checked_add(1)
                        .ok_or_else(|| invalid("journal roster is full"))?);
                    let bytes = Bytes::from(record.bytes().map_err(io::Error::other)?);
                    self.append(log, epoch, at, vec![crate::stream::Body::plain(bytes)])
                        .await
                        .map_err(io::Error::other)
                }
                .await;
                let _ = Journal::release(self, log, epoch, None).await;
                result
            }
        }

        fn journal_log(keepers: &Keepers, journal: JournalId) -> io::Result<StreamId> {
            keepers
                .journal_log(journal)
                .ok_or_else(|| invalid("no anchor for this journal"))
        }

        /// Claim the journal log at an epoch above every claim seen. A claim
        /// refused `Active` (an unreleased holder within `q_W`) is retried
        /// after the quiet it names.
        async fn claim(keepers: &Keepers, log: StreamId) -> io::Result<(Epoch, Lsn)> {
            let view = keepers
                .head(log, Mode::Acknowledged)
                .await
                .map_err(io::Error::other)?;
            let mut last = view.epoch.unwrap_or(Epoch(0));
            tokio::time::timeout(OPERATOR_DEADLINE, async {
                loop {
                    let epoch = Epoch(
                        last.0
                            .checked_add(1)
                            .ok_or_else(|| invalid("journal epoch is exhausted"))?,
                    );
                    let ballot = keepers.ballot(epoch, Tenure::Writer);
                    match keepers.chain_claim(log, ballot).await {
                        Ok(sealed) => return Ok((epoch, sealed.head)),
                        Err(JournalError::Fenced { current, .. }) => last = current.max(epoch),
                        Err(JournalError::Active { quiet_ms }) => {
                            tokio::time::sleep(Duration::from_millis(quiet_ms)).await;
                        }
                        Err(error) => return Err(io::Error::other(error)),
                    }
                }
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "journal claim timed out"))?
        }
    }

    /// Enrollment is authenticated by the node transport and binds the history
    /// key named in the response to a proof of possession in its own domain.
    pub fn enrollment(
        keeper: KeeperId,
        signer: &Signer,
        attestation: Option<[u8; 32]>,
        zone: &str,
    ) -> io::Result<Reply> {
        let key = signer.public_key();
        if keeper.0 == 0 || !valid_zone(zone) || attestation == Some(key) {
            return Err(invalid("invalid kernel keeper enrollment"));
        }
        Ok(Reply::Enrollment {
            entry: RosterEntry {
                member: Member { keeper, key },
                zone: zone.to_owned(),
                attestation,
            },
            possession: sign_possession(keeper, signer),
        })
    }

    pub async fn enrolled(transport: &dyn Transport, keeper: KeeperId) -> io::Result<RosterEntry> {
        let reply = transport
            .call(keeper, Request::Enrollment)
            .await
            .map_err(transport_error)?;
        match reply {
            Reply::Enrollment { entry, possession }
                if entry.member.keeper == keeper
                    && keeper.0 != 0
                    && valid_zone(&entry.zone)
                    && entry.attestation != Some(entry.member.key)
                    && verify_possession(keeper, &entry.member.key, &possession) =>
            {
                Ok(entry)
            }
            Reply::Refused(crate::stream::kwire::Refusal::Unauthorized) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "keeper refused enrollment",
            )),
            Reply::Refused(crate::stream::kwire::Refusal::Busy) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "keeper enrollment is busy",
            )),
            _ => Err(invalid("keeper enrollment does not verify")),
        }
    }

    /// Verify every bootstrap keeper before asking any of them to create the
    /// journal. The same genesis is sent to every member.
    pub async fn init(
        transport: &dyn Transport,
        keepers: &[KeeperId],
        journal: JournalId,
        params: Params,
        scope: Scope,
        deadline: Duration,
    ) -> io::Result<Anchor> {
        if keepers.len() != usize::from(params.n)
            || keepers.contains(&KeeperId(0))
            || keepers.iter().collect::<BTreeSet<_>>().len() != keepers.len()
        {
            return Err(invalid(
                "bootstrap routes must name each keeper exactly once",
            ));
        }
        let until = tokio::time::Instant::now() + deadline;
        tokio::time::timeout_at(until, async {
            let entries = try_join_all(
                keepers
                    .iter()
                    .map(|&keeper| retry(until, move || enrolled(transport, keeper))),
            )
            .await?;
            let anchor = Anchor::new(journal, params, scope.clone(), entries).map_err(io::Error::other)?;
            let genesis = anchor.genesis();
            try_join_all(
                keepers
                    .iter()
                    .map(|&keeper| retry(until, move || join(transport, keeper, genesis))),
            )
            .await?;
            Ok(anchor)
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "journal init timed out"))?
    }

    async fn join(
        transport: &dyn Transport,
        keeper: KeeperId,
        genesis: &Genesis,
    ) -> io::Result<()> {
        let stream = genesis.stream_id().map_err(io::Error::other)?;
        let request = Request::kernel(
            stream,
            KRequest::Join {
                genesis: genesis.clone(),
            },
        );
        match transport
            .call(keeper, request)
            .await
            .map_err(transport_error)?
        {
            Reply::Kernel {
                kernel: KReply::Joined | KReply::Promised { .. },
                ..
            } => Ok(()),
            Reply::Kernel {
                kernel: KReply::Unauthorized,
                ..
            } => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "keeper refused journal creation",
            )),
            Reply::Kernel {
                kernel: KReply::Busy,
                ..
            } => Err(io::Error::new(io::ErrorKind::WouldBlock, "keeper is busy")),
            reply => Err(invalid(&format!(
                "unexpected kernel journal Join reply {reply:?}"
            ))),
        }
    }

    fn valid_zone(zone: &str) -> bool {
        !zone.is_empty() && zone.len() <= usize::from(u8::MAX)
    }

    fn transport_error(error: crate::stream::kwire::TransportError) -> io::Error {
        io::Error::other(format!("kernel keeper delivery failed: {error:?}"))
    }
}
