//! Logical writer authority in the same order as journal records and links.

use sha2::{Digest as _, Sha256};

use crate::{
    Digest, Epoch, Identity, Lsn, ProofError,
    encoding::{Take, put_u8, put_u64, put_u128},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WriterGrant {
    pub generation: Epoch,
    pub holder: Option<Digest>,
    pub expires: Option<i64>,
    pub release: Option<ReleasedGrant>,
    pub roster: Option<WriterRoster>,
    pub pause: Option<u128>,
    pub admission_order: u64,
}

/// The two authenticated proposers admitted to acquire a protected writer grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WriterRoster {
    actors: [Digest; 2],
    funding: Digest,
    authority: Digest,
}

impl WriterRoster {
    pub fn new(first: Digest, second: Digest, funding: Digest, authority: Digest) -> Option<Self> {
        let mut actors = [first, second];
        actors.sort_unstable();
        (actors[0] != [0; 32] && actors[0] < actors[1] && funding != [0; 32] && authority != [0; 32])
            .then_some(Self { actors, funding, authority })
    }

    pub fn contains(self, actor: Digest) -> bool {
        self.actors.contains(&actor)
    }

    pub fn funding(self) -> Digest {
        self.funding
    }

    pub fn authority(self) -> Digest {
        self.authority
    }

    fn put(self, out: &mut Vec<u8>) {
        for actor in self.actors {
            out.extend_from_slice(&actor);
        }
        out.extend_from_slice(&self.funding);
        out.extend_from_slice(&self.authority);
    }

    fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        let first = input.array()?;
        let second = input.array()?;
        let funding = input.array()?;
        let authority = input.array()?;
        Self::new(first, second, funding, authority)
            .filter(|roster| roster.actors == [first, second])
            .ok_or(ProofError::Encoding)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReleasedGrant {
    pub token: u128,
    pub recipient: Digest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GrantChange {
    Renew {
        expires: i64,
    },
    Release(ReleasedGrant),
    /// `elapsed` is a conservative lower clock bound verified by the application.
    Acquire {
        elapsed: i64,
        expires: i64,
        handoff: Option<u128>,
    },
    SetRoster(WriterRoster),
    Recommission { roster: WriterRoster, elapsed: i64 },
    Pause { order: u64 },
    Resume { order: u64, pause: u128 },
    ReplacePausedRoster { roster: WriterRoster, pause: u128, expected_order: u64, order: u64, elapsed: i64 },
}

/// The link's position and predecessor digest identify the ordered cut.
/// `floor` and `bookmark` bind the retention observed with that cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GrantTransition {
    pub operation: u128,
    pub actor: Digest,
    pub expected: Epoch,
    pub floor: Lsn,
    pub bookmark: Option<Lsn>,
    pub change: GrantChange,
}

pub fn grant_identity(identity: &Identity, proposal: u128) -> Digest {
    let mut digest = Sha256::new();
    digest.update(b"logkeeper/grant-holder\0");
    digest.update(proposal.to_be_bytes());
    digest.update(identity.as_str().as_bytes());
    digest.finalize().into()
}

pub fn funding_identity(identity: &Identity) -> Digest {
    let mut digest = Sha256::new();
    digest.update(b"logkeeper/funding-authority\0");
    digest.update(identity.as_str().as_bytes());
    digest.finalize().into()
}

impl WriterGrant {
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        put_u64(out, self.generation.0);
        put_u8(
            out,
            u8::from(self.holder.is_some())
                | (u8::from(self.expires.is_some()) << 1)
                | (u8::from(self.release.is_some()) << 2)
                | (u8::from(self.roster.is_some()) << 3)
                | (u8::from(self.pause.is_some()) << 4)
                | (u8::from(self.admission_order != 0) << 5),
        );
        if let Some(holder) = self.holder {
            out.extend_from_slice(&holder);
        }
        if let Some(expires) = self.expires {
            put_u64(out, expires as u64);
        }
        if let Some(release) = self.release {
            put_u128(out, release.token);
            out.extend_from_slice(&release.recipient);
        }
        if let Some(roster) = self.roster {
            roster.put(out);
        }
        if let Some(pause) = self.pause {
            put_u128(out, pause);
        }
        if self.admission_order != 0 {
            put_u64(out, self.admission_order);
        }
    }

    /// The authority after the last link in a keeper or writer's held history.
    pub fn from_links<'a>(links: impl IntoIterator<Item = &'a crate::Link>) -> Option<Self> {
        let mut grant = None;
        let mut legacy = None;
        let mut authority = None;
        for link in links {
            match &link.kind {
                crate::LinkKind::Seal { identity, proposal } => {
                    legacy = Some((link.epoch, grant_identity(identity, *proposal)))
                }
                crate::LinkKind::Stabilize { identity, .. } => {
                    authority = Some(funding_identity(identity));
                    grant = Some(grant.unwrap_or(Self {
                        generation: legacy.map_or(Epoch(0), |(epoch, _)| epoch),
                        holder: legacy.map(|(_, holder)| holder),
                        expires: None,
                        release: None,
                        roster: None,
                        pause: None,
                        admission_order: 0,
                    }));
                }
                crate::LinkKind::Grant(transition) => {
                    grant = Some(grant?.apply(*transition, link.at, authority?)?)
                }
                crate::LinkKind::Close { .. } => grant = grant.map(Self::close),
                _ => {}
            }
        }
        grant
    }

    pub fn close(self) -> Self {
        Self { holder: None, expires: None, release: None, pause: None, ..self }
    }

    pub fn holds(self, actor: Digest) -> bool {
        self.pause.is_none() && self.release.is_none() && self.holder == Some(actor)
    }

    pub fn apply(self, transition: GrantTransition, through: Lsn, authority: Digest) -> Option<Self> {
        if transition.operation == 0
            || transition.expected != self.generation
            || transition.floor.0.checked_sub(1)? > through.0
            || transition
                .bookmark
                .is_some_and(|at| at < transition.floor || at > through)
        {
            return None;
        }
        let incumbent = self.holds(transition.actor);
        let is_funding_authority = self.roster.is_some_and(|roster| roster.authority == authority);
        Some(match transition.change {
            GrantChange::Renew { expires }
                if incumbent && self.expires.is_none_or(|old| expires > old) =>
            {
                Self {
                    expires: Some(expires),
                    ..self
                }
            }
            GrantChange::Release(release) if incumbent && release.token != 0
                && (release.recipient == [0; 32] || self.roster.is_none_or(|roster| roster.contains(release.recipient))) => Self {
                release: Some(release),
                ..self
            },
            GrantChange::SetRoster(roster) if incumbent && self.expires.is_some() && roster.contains(transition.actor)
                && roster.authority != authority
                && self.roster.is_none_or(|previous| previous == roster) => {
                Self { roster: Some(roster), ..self }
            }
            GrantChange::Recommission { roster, elapsed }
                if is_funding_authority && self.pause.is_none() && roster.authority == authority
                    && self.expires.is_none_or(|expiry| elapsed > expiry) =>
            {
                Self { roster: Some(roster), ..self.close() }
            }
            GrantChange::ReplacePausedRoster { roster, pause, expected_order, order, elapsed }
                if is_funding_authority && self.pause == Some(pause) && self.admission_order == expected_order && order > expected_order
                    && roster.authority == authority && self.expires.is_none_or(|expiry| elapsed > expiry) =>
            {
                Self { roster: Some(roster), pause: Some(pause), admission_order: order, ..self.close() }
            }
            GrantChange::Pause { order }
                if is_funding_authority && self.admission_order < order && self.pause.is_none() =>
            {
                Self { pause: Some(transition.operation), admission_order: order, ..self }
            }
            GrantChange::Resume { order, pause }
                if is_funding_authority && self.admission_order < order && pause != 0
                    && self.pause.is_none_or(|current| current == pause) =>
            {
                Self { pause: None, admission_order: order, ..self }
            }
            GrantChange::Acquire {
                elapsed,
                expires,
                handoff,
            } if self.holder != Some(transition.actor)
                && self.pause.is_none()
                && self.roster.is_none_or(|roster| roster.authority != authority && roster.contains(transition.actor))
                && expires > elapsed
                && match self.release {
                    Some(release) if release.recipient != [0; 32] => {
                        handoff == Some(release.token) && release.recipient == transition.actor
                    }
                    _ => handoff.is_none() && self.expires.is_none_or(|expiry| elapsed > expiry),
                } =>
            {
                Self {
                    generation: Epoch(self.generation.0.checked_add(1)?),
                    holder: Some(transition.actor),
                    expires: Some(expires),
                    release: None,
                    roster: self.roster,
                    pause: None,
                    admission_order: self.admission_order,
                }
            }
            _ => return None,
        })
    }
}

impl GrantTransition {
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        put_u128(out, self.operation);
        out.extend_from_slice(&self.actor);
        put_u64(out, self.expected.0);
        put_u64(out, self.floor.0);
        put_u64(out, self.bookmark.map_or(0, |at| at.0));
        match self.change {
            GrantChange::Renew { expires } => {
                put_u8(out, 1);
                put_u64(out, expires as u64);
            }
            GrantChange::Release(release) => {
                put_u8(out, 2);
                put_u128(out, release.token);
                out.extend_from_slice(&release.recipient);
            }
            GrantChange::Acquire {
                elapsed,
                expires,
                handoff,
            } => {
                put_u8(out, 3);
                put_u64(out, elapsed as u64);
                put_u64(out, expires as u64);
                put_u128(out, handoff.unwrap_or(0));
            }
            GrantChange::SetRoster(roster) => {
                put_u8(out, 4);
                roster.put(out);
            }
            GrantChange::Recommission { roster, elapsed } => {
                put_u8(out, 5);
                roster.put(out);
                put_u64(out, elapsed as u64);
            }
            GrantChange::Pause { order } => {
                put_u8(out, 6);
                put_u64(out, order);
            }
            GrantChange::Resume { order, pause } => {
                put_u8(out, 7);
                put_u64(out, order);
                put_u128(out, pause);
            }
            GrantChange::ReplacePausedRoster { roster, pause, expected_order, order, elapsed } => {
                put_u8(out, 8);
                roster.put(out);
                put_u128(out, pause);
                put_u64(out, expected_order);
                put_u64(out, order);
                put_u64(out, elapsed as u64);
            }
        }
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        let operation = input.u128()?;
        let actor = input.array()?;
        let expected = Epoch(input.u64()?);
        let floor = Lsn(input.u64()?);
        let bookmark = input.u64()?;
        let change = match input.u8()? {
            1 => GrantChange::Renew {
                expires: input.u64()? as i64,
            },
            2 => GrantChange::Release(ReleasedGrant {
                token: input.u128()?,
                recipient: input.array()?,
            }),
            3 => {
                let elapsed = input.u64()? as i64;
                let expires = input.u64()? as i64;
                let token = input.u128()?;
                GrantChange::Acquire {
                    elapsed,
                    expires,
                    handoff: (token != 0).then_some(token),
                }
            }
            4 => GrantChange::SetRoster(WriterRoster::take(input)?),
            5 => GrantChange::Recommission { roster: WriterRoster::take(input)?, elapsed: input.u64()? as i64 },
            6 => GrantChange::Pause { order: input.u64()? },
            7 => GrantChange::Resume { order: input.u64()?, pause: input.u128()? },
            8 => GrantChange::ReplacePausedRoster {
                roster: WriterRoster::take(input)?, pause: input.u128()?, expected_order: input.u64()?, order: input.u64()?, elapsed: input.u64()? as i64,
            },
            _ => return Err(ProofError::Encoding),
        };
        Ok(Self {
            operation,
            actor,
            expected,
            floor,
            bookmark: (bookmark != 0).then_some(Lsn(bookmark)),
            change,
        })
    }
}
