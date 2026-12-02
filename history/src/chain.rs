//! Links, chains and their verification (sections 4.3, 4.5, 4.6 and 4.9).

use sha2::{Digest as _, Sha256};

use crate::{
    Anchor, Digest, Ensemble, Epoch, Genesis, GrantTransition, Identity, JournalId, KeeperId, Lsn, Member, WriterGrant, funding_identity, grant_identity,
    ProofError, Roster, StreamGenesis, StreamId,
    encoding::{Take, put_short, put_u8, put_u64, put_u128},
    genesis::{put_zone, take_zone, valid_ensemble},
    share::{Certificate, Share, Statement, TreeHead, put_shares, take_shares, verify_shares},
};

const LINK: &[u8] = b"logkeeper/link\0";
const CHECKPOINT: &[u8] = b"logkeeper/checkpoint\0";

/// A link's position in its stream's chain. The genesis is link 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LinkIndex(pub u64);

/// One step of a stream's authority. A link is an entry in the keeper log
/// but takes no LSN: `at` is the LSN of the last record before it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Link {
    pub stream: StreamId,
    pub index: LinkIndex,
    pub previous: Digest,
    pub epoch: Epoch,
    pub at: Lsn,
    pub kind: LinkKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LinkKind {
    /// A writer's tenure: binds the epoch to its identity and proposal. `at`
    /// is the adopted tail, so later records are this epoch's.
    Seal { proposal: u128, identity: Identity },
    /// Advances the physical recovery ballot while preserving the writer grant.
    Stabilize { proposal: u128, identity: Identity },
    /// Changes the logical writer grant at this exact position and chain tip.
    Grant(GrantTransition),
    /// Replaces the member in `slot` with `member`, who attests it holds the
    /// full history. A key rotation keeps the keeper and changes its key.
    Reconfigure {
        slot: u8,
        member: Member,
        admission: Share,
    },
    /// Seals a new epoch at the permanent record head and pins the retained floor.
    Close { proposal: u128, identity: Identity, floor: Lsn, destination: Option<Digest> },
    /// Terminal. `at` is the final size.
    Delete,
    /// Journal stream only: adds a keeper or rotates its keys.
    Enroll { member: Member, zone: String },
    /// Journal stream only: removes a keeper from the roster.
    Retire { keeper: KeeperId },
}

impl Link {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = LINK.to_vec();
        put_u128(&mut out, self.stream.0);
        put_u64(&mut out, self.index.0);
        out.extend_from_slice(&self.previous);
        put_u64(&mut out, self.epoch.0);
        put_u64(&mut out, self.at.0);
        match &self.kind {
            LinkKind::Seal { proposal, identity } => {
                put_u8(&mut out, 1);
                put_u128(&mut out, *proposal);
                put_short(&mut out, identity.as_str().as_bytes());
            }
            LinkKind::Stabilize { proposal, identity } => {
                put_u8(&mut out, 7);
                put_u128(&mut out, *proposal);
                put_short(&mut out, identity.as_str().as_bytes());
            }
            LinkKind::Grant(transition) => {
                put_u8(&mut out, 8);
                transition.put(&mut out);
            }
            LinkKind::Reconfigure {
                slot,
                member,
                admission,
            } => {
                put_u8(&mut out, 2);
                put_u8(&mut out, *slot);
                member.put(&mut out);
                admission.put(&mut out);
            }
            LinkKind::Close { proposal, identity, floor, destination } => {
                put_u8(&mut out, if destination.is_some() { 9 } else { 6 });
                put_u128(&mut out, *proposal);
                put_short(&mut out, identity.as_str().as_bytes());
                put_u64(&mut out, floor.0);
                if let Some(destination) = destination { out.extend_from_slice(destination); }
            }
            LinkKind::Delete => put_u8(&mut out, 3),
            LinkKind::Enroll { member, zone } => {
                put_u8(&mut out, 4);
                member.put(&mut out);
                put_zone(&mut out, zone);
            }
            LinkKind::Retire { keeper } => {
                put_u8(&mut out, 5);
                put_u128(&mut out, keeper.0);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        input.expect(LINK)?;
        let stream = StreamId(input.u128()?);
        let index = LinkIndex(input.u64()?);
        let previous = input.array()?;
        let epoch = Epoch(input.u64()?);
        let at = Lsn(input.u64()?);
        let tag = input.u8()?;
        let kind = match tag {
            1 => {
                let proposal = input.u128()?;
                let identity =
                    std::str::from_utf8(input.short()?).map_err(|_| ProofError::Encoding)?;
                LinkKind::Seal {
                    proposal,
                    identity: Identity::from(identity),
                }
            }
            2 => LinkKind::Reconfigure {
                slot: input.u8()?,
                member: Member::take(&mut input)?,
                admission: Share::take(&mut input)?,
            },
            3 => LinkKind::Delete,
            4 => LinkKind::Enroll {
                member: Member::take(&mut input)?,
                zone: take_zone(&mut input)?,
            },
            5 => LinkKind::Retire {
                keeper: KeeperId(input.u128()?),
            },
            6 | 9 => LinkKind::Close {
                proposal: input.u128()?,
                identity: Identity::from(
                    std::str::from_utf8(input.short()?).map_err(|_| ProofError::Encoding)?,
                ),
                floor: Lsn(input.u64()?),
                destination: if tag == 9 { Some(input.array()?) } else { None },
            },
            7 => LinkKind::Stabilize {
                proposal: input.u128()?,
                identity: Identity::from(std::str::from_utf8(input.short()?).map_err(|_| ProofError::Encoding)?),
            },
            8 => LinkKind::Grant(GrantTransition::take(&mut input)?),
            _ => return Err(ProofError::Encoding),
        };
        input.finish()?;
        if index.0 == 0 {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            stream,
            index,
            previous,
            epoch,
            at,
            kind,
        })
    }

    pub fn digest(&self) -> Digest {
        Sha256::digest(self.bytes()).into()
    }

    /// The statement its certificate signs.
    pub fn commit(&self) -> Statement {
        Statement::Link(self.digest())
    }
}

/// A link with the shares that certify its commit: two members of the
/// ensemble before it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CertifiedLink {
    pub link: Link,
    pub shares: Vec<Share>,
}

impl CertifiedLink {
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        crate::encoding::put_long(out, &self.link.bytes());
        put_shares(out, &self.shares);
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            link: Link::decode(input.long()?)?,
            shares: take_shares(input)?,
        })
    }

    pub fn certificate(&self) -> Certificate {
        Certificate {
            statement: self.link.commit(),
            shares: self.shares.clone(),
        }
    }
}

/// A verifier's state after one link of one stream. A consumer that wants a
/// portable mid-chain start pins its digest in one of its own records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Checkpoint {
    pub journal: JournalId,
    pub stream: StreamId,
    pub index: LinkIndex,
    pub digest: Digest,
    pub ensemble: Ensemble,
    /// Logical epoch recorded in public leaves.
    pub epoch: Epoch,
    /// Physical ballot. Legacy chains use the same number as `epoch`.
    pub ballot: Epoch,
    pub grant: Option<WriterGrant>,
    legacy_holder: Option<Digest>,
    coordinator: Option<Digest>,
    coordinator_authority: Option<Digest>,
    pub at: Lsn,
    pub deleted: bool,
    pub closed_floor: Option<Lsn>,
    pub close_destination: Option<Digest>,
}

impl Checkpoint {
    pub fn digest(&self) -> Digest {
        let mut out = CHECKPOINT.to_vec();
        put_u128(&mut out, self.journal.0);
        put_u128(&mut out, self.stream.0);
        put_u64(&mut out, self.index.0);
        out.extend_from_slice(&self.digest);
        for member in &self.ensemble {
            member.put(&mut out);
        }
        put_u64(&mut out, self.epoch.0);
        put_u64(&mut out, self.at.0);
        put_u8(&mut out, u8::from(self.deleted) | (u8::from(self.closed_floor.is_some()) << 1)
            | (u8::from(self.close_destination.is_some()) << 2));
        if let Some(floor) = self.closed_floor {
            put_u64(&mut out, floor.0);
        }
        if let Some(destination) = self.close_destination { out.extend_from_slice(&destination); }
        if let Some(grant) = self.grant {
            out.extend_from_slice(b"logkeeper/managed-grant\0");
            put_u64(&mut out, self.ballot.0);
            grant.put(&mut out);
            if let Some(coordinator) = self.coordinator { out.extend_from_slice(&coordinator); }
            if grant.roster.is_some() && let Some(authority) = self.coordinator_authority {
                out.extend_from_slice(&authority);
            }
        }
        Sha256::digest(out).into()
    }
}

/// A verified chain: the state after every link from its first held one.
/// Build it with [`Authority::verify`](crate::Authority::verify) or resume it
/// from a [`Checkpoint`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    states: Vec<Checkpoint>,
}

impl Chain {
    /// The chain of a stream whose genesis has already been checked.
    pub fn new(
        journal: JournalId,
        stream: StreamId,
        genesis: &Genesis,
        ensemble: Ensemble,
    ) -> Self {
        Self::resume(Checkpoint {
            journal,
            stream,
            index: LinkIndex(0),
            digest: genesis_digest(genesis),
            ensemble,
            epoch: Epoch(0),
            ballot: Epoch(0),
            grant: None,
            legacy_holder: None,
            coordinator: None,
            coordinator_authority: None,
            at: Lsn(0),
            deleted: false,
            closed_floor: None,
            close_destination: None,
        })
    }

    /// Resumes verification after a checkpoint the verifier trusts.
    pub fn resume(checkpoint: Checkpoint) -> Self {
        Self {
            states: vec![checkpoint],
        }
    }

    /// The state after the last verified link.
    pub fn checkpoint(&self) -> Checkpoint {
        *self.states.last().expect("a chain holds its start")
    }

    pub fn stream(&self) -> StreamId {
        self.checkpoint().stream
    }

    /// The state after link `index`, if this chain holds it.
    pub fn at(&self, index: LinkIndex) -> Option<&Checkpoint> {
        let first = self.states[0].index.0;
        self.states
            .get(usize::try_from(index.0.checked_sub(first)?).ok()?)
    }

    /// Verifies and appends the next link of an ordinary stream.
    pub fn extend(&mut self, link: &CertifiedLink) -> Result<(), ProofError> {
        self.extend_with(link, None)
    }

    fn extend_with(
        &mut self,
        certified: &CertifiedLink,
        roster: Option<&mut Roster>,
    ) -> Result<(), ProofError> {
        let state = self.checkpoint();
        let link = &certified.link;
        if state.deleted
            || link.stream != state.stream
            || link.index.0 != state.index.0 + 1
            || link.previous != state.digest
            || link.at < state.at
            || (state.closed_floor.is_some() && link.at != state.at)
        {
            return Err(ProofError::Link);
        }
        let digest = link.digest();
        verify_shares(&Statement::Link(digest), &certified.shares, &state.ensemble)?;
        let mut next = Checkpoint {
            index: link.index,
            digest,
            at: link.at,
            ..state
        };
        let same_epoch = link.epoch == state.ballot;
        match (&link.kind, roster) {
            (LinkKind::Close { floor, destination, identity, .. }, None)
                if state.closed_floor.is_none()
                    && link.epoch > state.ballot
                    && floor.0 != 0
                    && floor.0 - 1 <= link.at.0
                    && state.grant.and_then(|grant| grant.roster).is_none_or(|roster| {
                        roster.authority() == funding_identity(identity)
                    }) =>
            {
                if state.grant.is_none() {
                    next.epoch = link.epoch;
                }
                next.ballot = link.epoch;
                next.closed_floor = Some(*floor);
                next.close_destination = *destination;
                next.grant = state.grant.map(WriterGrant::close);
                next.coordinator = None;
                next.coordinator_authority = None;
            }
            (LinkKind::Close { .. }, _) => return Err(ProofError::Link),
            (LinkKind::Seal { identity, proposal }, _) => {
                if state.grant.is_some() || link.epoch <= state.ballot {
                    return Err(ProofError::Link);
                }
                next.epoch = link.epoch;
                next.ballot = link.epoch;
                next.legacy_holder = Some(grant_identity(identity, *proposal));
            }
            (LinkKind::Stabilize { identity, proposal }, None)
                if (state.closed_floor.is_none() || state.grant.is_some()) && link.epoch > state.ballot => {
                next.ballot = link.epoch;
                next.coordinator = Some(grant_identity(identity, *proposal));
                next.coordinator_authority = Some(funding_identity(identity));
                next.grant = Some(state.grant.unwrap_or(WriterGrant {
                    generation: state.epoch,
                    holder: state.legacy_holder,
                    expires: None,
                    release: None,
                    roster: None,
                    pause: None,
                    admission_order: 0,
                }));
            }
            (LinkKind::Grant(transition), None)
                if state.closed_floor.is_none() && same_epoch && state.coordinator == Some(transition.actor) =>
            {
                let authority = state.coordinator_authority.ok_or(ProofError::Link)?;
                let grant = state.grant.and_then(|grant| grant.apply(*transition, link.at, authority)).ok_or(ProofError::Link)?;
                next.grant = Some(grant);
                next.epoch = grant.generation;
            }
            (LinkKind::Stabilize { .. } | LinkKind::Grant(_), _) => return Err(ProofError::Link),
            (
                LinkKind::Reconfigure {
                    slot,
                    member,
                    admission,
                },
                _,
            ) => {
                let slot = usize::from(*slot);
                if !same_epoch || slot >= 3 || state.ensemble[slot] == *member {
                    return Err(ProofError::Link);
                }
                next.ensemble[slot] = *member;
                if !valid_ensemble(&next.ensemble) || admission.keeper != member.keeper {
                    return Err(ProofError::Link);
                }
                let statement = Statement::Admission {
                    previous: state.digest,
                    member: *member,
                };
                admission
                    .verify(&statement, &member.key)
                    .map_err(|_| ProofError::Link)?;
            }
            (LinkKind::Delete, _) => {
                if !same_epoch {
                    return Err(ProofError::Link);
                }
                next.deleted = true;
            }
            (LinkKind::Enroll { member, zone }, Some(roster)) if same_epoch => {
                roster.enroll(*member, zone.clone())?;
            }
            (LinkKind::Retire { keeper }, Some(roster)) if same_epoch => {
                roster.retire(*keeper)?;
            }
            (LinkKind::Enroll { .. } | LinkKind::Retire { .. }, _) => {
                return Err(ProofError::Link);
            }
        }
        self.states.push(next);
        Ok(())
    }

    /// Verifies a certified tree head of this stream and returns it.
    pub fn verify_head(&self, certificate: &Certificate) -> Result<TreeHead, ProofError> {
        let head = *certificate.statement.head().ok_or(ProofError::Head)?;
        let state = self.at(head.link).ok_or(ProofError::Head)?;
        if head.stream != state.stream
            || head.digest != state.digest
            || Lsn(head.size) < state.at
            || (head.size == 0) != (head.root == crate::merkle::empty_root())
            || ((state.deleted || state.closed_floor.is_some()) && Lsn(head.size) != state.at)
        {
            return Err(ProofError::Head);
        }
        // A head signed under an ensemble ends where the next link begins.
        if let Some(next) = self.at(LinkIndex(head.link.0 + 1))
            && Lsn(head.size) > next.at
        {
            return Err(ProofError::Head);
        }
        certificate.verify(&state.ensemble)?;
        Ok(head)
    }

    /// The application grant governing record `at`, before any links at that position.
    pub fn grant_before(&self, at: Lsn) -> Option<WriterGrant> {
        let count = self.states.partition_point(|state| state.at < at);
        self.states.get(count.checked_sub(1)?).and_then(|state| state.grant)
    }

    /// The writer epoch of the record at `at`: the epoch of the last link
    /// before it. `None` when this chain starts too late to know.
    pub fn epoch_of(&self, at: Lsn) -> Option<Epoch> {
        self.states
            .iter()
            .rev()
            .find(|state| state.at < at)
            .map(|state| state.epoch)
    }
}

/// The digest of link 0.
pub(crate) fn genesis_digest(genesis: &Genesis) -> Digest {
    Sha256::digest(genesis.binding_bytes()).into()
}

/// The verified journal chain: the journal stream's chain plus the roster at
/// every link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalChain {
    anchor: Anchor,
    chain: Chain,
    rosters: Vec<Roster>,
}

impl JournalChain {
    pub fn new(anchor: &Anchor) -> Self {
        Self {
            chain: Chain::new(
                anchor.journal(),
                anchor.stream(),
                anchor.genesis(),
                anchor.ensemble(),
            ),
            rosters: vec![anchor.roster()],
            anchor: anchor.clone(),
        }
    }

    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    /// Verifies and appends the next journal link.
    pub fn extend(&mut self, link: &CertifiedLink) -> Result<(), ProofError> {
        let mut roster = self.roster_tip().clone();
        self.chain.extend_with(link, Some(&mut roster))?;
        self.rosters.push(roster);
        Ok(())
    }

    /// The roster at journal link `index`.
    pub fn roster(&self, index: LinkIndex) -> Option<&Roster> {
        self.rosters.get(usize::try_from(index.0).ok()?)
    }

    pub fn roster_tip(&self) -> &Roster {
        self.rosters
            .last()
            .expect("a journal chain holds its genesis roster")
    }

    /// The last verified enrollment of this exact member and signing key.
    pub fn member_zone(&self, member: Member) -> Option<&str> {
        self.rosters.iter().rev().find_map(|roster| {
            roster.get(member.keeper).filter(|enrolled| enrolled.member == member)
                .map(|enrolled| enrolled.zone.as_str())
        })
    }

    /// Checks a stream genesis against this journal: its ID, its journal and
    /// its keys at its roster link. Returns the stream's chain at link 0.
    pub fn genesis(&self, stream: StreamId, genesis: &Genesis) -> Result<Chain, ProofError> {
        if genesis.stream_id() != stream {
            return Err(ProofError::Genesis);
        }
        crate::verify_opening(genesis, Some(&self.anchor))?;
        let fields = StreamGenesis::parse(genesis)?;
        let roster = self.roster(fields.roster_link).ok_or(ProofError::Genesis)?;
        if fields.journal != self.anchor.journal()
            || fields.ensemble.iter().any(|member| {
                roster.get(member.keeper).map(|enrolled| enrolled.member) != Some(*member)
            })
        {
            return Err(ProofError::Genesis);
        }
        Ok(Chain::new(fields.journal, stream, genesis, fields.ensemble))
    }
}

/// Builds the next link after `state`.
pub fn next_link(state: &Checkpoint, epoch: Epoch, at: Lsn, kind: LinkKind) -> Link {
    Link {
        stream: state.stream,
        index: LinkIndex(state.index.0 + 1),
        previous: state.digest,
        epoch,
        at,
        kind,
    }
}
