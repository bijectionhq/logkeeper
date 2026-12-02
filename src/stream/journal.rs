//! The journal chain's genesis and roster entries (`writer-driven-endgame.md`,
//! sections 4.1 and 12.2).
//!
//! `logkeeper journal init` asks three keepers in distinct zones for
//! their roster entries. Each answers `Enrollment` with its newest history
//! key, its attestation key and its zone, and signs its admission over that
//! member. The anchor is the journal genesis those three entries form under a
//! fresh `JournalId`; init creates the journal stream on them and writes the
//! anchor. Later keepers join the roster with `journal enroll`.

use std::{collections::BTreeSet, io, time::Duration};

use journal_history::{
    Anchor, Enrolled, JournalChain, JournalId, Member, Roster, Signer, Statement, sign_round,
};

use super::wire::{KeeperId, Refusal, Reply, Request, Transport};
use super::{repair, transport, writer::Writer};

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

/// What a keeper signs to show that it holds the history key of the member
/// it enrolls: its admission before the journal's first link.
pub fn admission(member: Member) -> Statement {
    Statement::Admission {
        previous: [0; 32],
        member,
    }
}

/// A keeper's answer to `Enrollment`: `signer` is its newest history key.
pub fn enrollment(
    keeper: KeeperId,
    signer: &Signer,
    attestation: Option<[u8; 32]>,
    zone: &str,
) -> io::Result<Reply> {
    if zone.is_empty() || zone.len() > u8::MAX as usize {
        return Err(invalid("a keeper zone has 1 to 255 bytes"));
    }
    let member = Member {
        keeper,
        key: signer.public_key(),
        attestation,
    };
    let admission = sign_round(signer, keeper, &[admission(member)]).remove(0);
    Ok(Reply::Enrollment {
        enrolled: Enrolled {
            member,
            zone: zone.to_owned(),
        },
        admission,
    })
}

/// The roster entry `keeper` serves, once its admission verifies under the
/// key it names.
pub async fn enrolled(transport: &dyn Transport, keeper: KeeperId) -> io::Result<Enrolled> {
    match transport.call(keeper, Request::Enrollment).await {
        Ok(Reply::Enrollment {
            enrolled,
            admission: share,
        }) => {
            let member = enrolled.member;
            if member.keeper != keeper
                || share.keeper != keeper
                || share.verify(&admission(member), &member.key).is_err()
            {
                return Err(invalid("a keeper's enrollment does not verify"));
            }
            Ok(enrolled)
        }
        Ok(Reply::Refused(refusal)) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("keeper refused its enrollment: {refusal:?}"),
        )),
        Ok(reply) => Err(invalid(&format!("unexpected enrollment reply {reply:?}"))),
        Err(error) => Err(io::Error::other(format!("{error:?}"))),
    }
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

/// Builds the journal `journal` from three keepers in distinct zones: their roster
/// entries form the anchor, and the journal stream is created on all three.
/// Retries each keeper until `deadline` passes, so keepers may still be
/// starting.
pub async fn init(
    transport: &dyn Transport,
    keepers: [KeeperId; 3],
    journal: JournalId,
    deadline: Duration,
) -> io::Result<Anchor> {
    let until = tokio::time::Instant::now() + deadline;
    let mut members = Vec::with_capacity(3);
    for keeper in keepers {
        members.push(retry(until, || enrolled(transport, keeper)).await?);
    }
    let members: [Enrolled; 3] = members.try_into().expect("three members");
    if members
        .iter()
        .map(|e| &e.zone)
        .collect::<BTreeSet<_>>()
        .len()
        != 3
    {
        return Err(invalid("journal init requires three distinct keeper zones"));
    }
    let anchor = Anchor::new(journal, members)
        .map_err(|error| invalid(&format!("the keepers form no anchor: {error}")))?;
    for keeper in keepers {
        retry(until, || create(transport, keeper, &anchor)).await?;
    }
    Ok(anchor)
}

/// Certify one capacity addition against the pinned journal. The staged URL
/// must cover the current roster plus exactly this keeper. An exact retry of a
/// committed enrollment succeeds without writing a second link.
pub async fn enroll_capacity(
    config: &repair::Config,
    keeper: KeeperId,
    expected_zone: &str,
) -> io::Result<()> {
    let entries = transport::journal_url_entries(&config.journal_url)?;
    let ids: BTreeSet<_> = entries.iter().map(|(id, _)| *id).collect();
    let addresses: BTreeSet<_> = entries.iter().map(|(_, address)| address).collect();
    if entries.len() > 9 || addresses.len() != entries.len() || !ids.contains(&keeper) {
        return Err(invalid(
            "capacity enrollment requires a unique staged route per keeper, including the candidate (at most nine)",
        ));
    }
    let (routes, writer, _) = config.open()?;
    transport::discover(&config.journal_url, &config.tls, Duration::from_secs(5)).await?;
    let candidate = enrolled(&*routes, keeper).await?;
    if candidate.zone != expected_zone {
        return Err(invalid(&format!(
            "candidate reported zone {:?}, expected {expected_zone:?}",
            candidate.zone
        )));
    }

    let roster = certified_roster(&writer).await?;
    let mut expected_ids: BTreeSet<_> = roster.iter().map(|entry| entry.member.keeper).collect();
    expected_ids.insert(keeper);
    if ids != expected_ids {
        return Err(invalid(
            "staged routes must name the full certified roster plus the candidate",
        ));
    }
    if let Some(current) = roster.get(keeper) {
        return if current == &candidate {
            Ok(())
        } else {
            Err(invalid(
                "capacity enrollment cannot change an existing keeper's keys or zone",
            ))
        };
    }

    let bootstrap = writer.anchor().roster();
    if !bootstrap.iter().any(|entry| entry.zone == candidate.zone)
        || roster
            .iter()
            .filter(|entry| entry.zone == candidate.zone)
            .count()
            >= 3
    {
        return Err(invalid(
            "capacity enrollment requires a bootstrap zone with fewer than three enrolled keepers",
        ));
    }
    writer
        .enroll(candidate.member, candidate.zone.clone())
        .await
        .map_err(io::Error::other)?;
    let committed = certified_roster(&writer).await?;
    if committed.get(keeper) != Some(&candidate)
        || !roster
            .iter()
            .all(|entry| committed.get(entry.member.keeper) == Some(entry))
        || committed.len() != ids.len()
    {
        return Err(invalid(
            "the certified roster differs from the staged enrollment",
        ));
    }
    Ok(())
}

async fn certified_roster(writer: &Writer) -> io::Result<Roster> {
    let anchor = writer.anchor();
    let (authority, _) = writer
        .verified_authority(anchor.stream())
        .await
        .map_err(io::Error::other)?;
    let mut journal = JournalChain::new(anchor);
    for link in &authority.journal {
        journal.extend(link).map_err(io::Error::other)?;
    }
    Ok(journal.roster_tip().clone())
}

async fn create(transport: &dyn Transport, keeper: KeeperId, anchor: &Anchor) -> io::Result<()> {
    let request = Request::Create {
        genesis: anchor.genesis().clone(),
        roster: Vec::new(),
    };
    match transport.call(keeper, request).await {
        Ok(Reply::Created) => Ok(()),
        Ok(Reply::Refused(Refusal::Unauthorized)) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a keeper refused the journal genesis: is the caller a writer, and does the keeper hold the key its enrollment named?",
        )),
        Ok(reply) => Err(invalid(&format!("unexpected create reply {reply:?}"))),
        Err(error) => Err(io::Error::other(format!("{error:?}"))),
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

    use crate::stream::kwire::{JoinRole, KReply, KRequest, Reply, Request, Transport};

    use super::{invalid, retry, sign_possession, verify_possession};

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
            let anchor = Anchor::new(journal, params, entries).map_err(io::Error::other)?;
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
                role: JoinRole::Create,
            },
        );
        match transport
            .call(keeper, request)
            .await
            .map_err(transport_error)?
        {
            Reply::Kernel {
                kernel: KReply::Joined,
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
