use std::collections::{BTreeMap, BTreeSet};

use crate::kernel::authority::{self, Prefix};
use crate::kernel::{Ensemble, Genesis, LinkKind, Member, Params, Zone};
use crate::{Digest, Epoch, KeeperId, LinkIndex, Lsn, Page, ProofError, StreamId};

use super::encoding::stream_id;
use super::merkle::{self, Hasher, Sha256Tree};
use super::roster::Roster;
use super::statement::share_valid;
use super::{Anchor, Certificate, Committed, Leaf, Link, RosterEntry, RosterRecord};

pub(super) mod rules;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CertifiedLink {
    pub link: Link,
    pub root: Digest,
    pub shares: Vec<crate::Share>,
}

impl CertifiedLink {
    /// The canonical cut a quorum of the outgoing ensemble attests to.
    pub fn statement(&self) -> Result<Committed, ProofError> {
        self.statement_with::<Sha256Tree>()
    }

    fn statement_with<H: Hasher>(&self) -> Result<Committed, ProofError> {
        Ok(Committed {
            stream: self.link.stream,
            size: self.link.entry.at.0,
            root: self.root,
            link: self.link.index,
            digest: H::hash(&self.link.bytes()?),
        })
    }
}

/// A consistency proof from a prefix to a certified statement.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CertifiedCut {
    pub head: Certificate,
    pub end: Lsn,
    pub root: Digest,
    pub path: Vec<Digest>,
}

/// The journal authority and authenticated roster prefix. Position zero is
/// supplied by the locally configured anchor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct JournalProof {
    pub links: Vec<CertifiedLink>,
    pub cut: Option<CertifiedCut>,
    pub roster_records: Vec<RosterRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Authority {
    pub journal: JournalProof,
    pub genesis: Genesis,
    pub links: Vec<CertifiedLink>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cut {
    pub authority: Authority,
    pub proof: CertifiedCut,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Inclusion {
    pub cut: Cut,
    pub at: Lsn,
    pub leaf: Leaf,
    pub path: Vec<Digest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Archive {
    pub cut: Cut,
    pub leaves: Vec<Leaf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    digest: Digest,
    ensemble: usize,
    end: Option<Lsn>,
    canonical: Option<Committed>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Chain {
    stream: StreamId,
    params: Params,
    // These vectors have one entry per link. States also contains genesis.
    ats: Vec<Lsn>,
    epochs: Vec<u64>,
    states: Vec<State>,
    ensembles: Vec<Ensemble>,
}

impl Chain {
    fn tip(&self) -> &State {
        self.states.last().expect("verified chain has its genesis")
    }

    fn verify_head<H: Hasher>(&self, cert: &Certificate) -> Result<(), ProofError> {
        let stmt = cert.statement;
        let index = usize::try_from(stmt.link.0).map_err(|_| ProofError::Head)?;
        let state = self.states.get(index).ok_or(ProofError::Head)?;
        let end = state.end.unwrap_or(Lsn(0));
        if stmt.stream != self.stream
            || stmt.digest != state.digest
            || !rules::head_fits(
                authority::cut_ok(&self.ats, Lsn(stmt.size), stmt.link),
                stmt.size,
                stmt.root == H::empty(),
                state.end.is_some(),
                end.0,
            )
        {
            return Err(ProofError::Head);
        }

        if certificate_valid::<H>(&self.ensembles[state.ensemble], &stmt, &cert.shares)
            || (state.canonical == Some(stmt)
                && certificate_valid::<H>(
                    &self.ensembles[self.states[index - 1].ensemble],
                    &stmt,
                    &cert.shares,
                ))
        {
            Ok(())
        } else {
            Err(ProofError::Certificate)
        }
    }

    fn record_epoch(&self, at: Lsn) -> Option<Epoch> {
        authority::epoch_at(&self.ats, &self.epochs, at).map(Epoch)
    }
}

/// A verified authority at its supplied link tip.
///
/// ```compile_fail,E0451
/// use journal_history::attest::VerifiedChain;
///
/// fn replace_trust_base(chain: VerifiedChain) -> VerifiedChain {
///     VerifiedChain { trust_base: Default::default(), ..chain }
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedChain {
    chain: Chain,
    roster: Roster,
    trust_base: BTreeSet<Digest>,
}

impl VerifiedChain {
    pub fn stream(&self) -> StreamId {
        self.chain.stream
    }

    pub fn link(&self) -> LinkIndex {
        LinkIndex(self.chain.ats.len() as u64)
    }

    pub fn digest(&self) -> Digest {
        self.chain.tip().digest
    }

    pub fn ensemble(&self) -> &Ensemble {
        &self.chain.ensembles[self.chain.tip().ensemble]
    }

    pub fn zones(&self) -> impl ExactSizeIterator<Item = &Zone> {
        self.ensemble().iter().map(|(_, zone)| zone)
    }

    pub fn params(&self) -> Params {
        self.chain.params
    }

    /// The newest seal in this proof is a lower bound on the current epoch.
    pub fn epoch_lower_bound(&self) -> Epoch {
        Epoch(self.chain.epochs.last().copied().unwrap_or(0))
    }

    pub fn end(&self) -> Option<Lsn> {
        self.chain.tip().end
    }

    pub fn roster_end(&self) -> Lsn {
        self.roster.end()
    }

    pub fn roster_at(&self, at: Lsn) -> Option<impl Iterator<Item = &RosterEntry>> {
        self.roster.at(at)
    }

    /// Every history key in every ensemble used by the authority proof.
    pub fn trust_base(&self) -> &BTreeSet<Digest> {
        &self.trust_base
    }

    pub(crate) fn attestation_key(&self, keeper: KeeperId) -> Option<Digest> {
        let entry = self.roster.get(self.roster.end(), keeper)?;
        self.ensemble()
            .iter()
            .any(|(member, _)| *member == entry.member)
            .then_some(entry.attestation)
            .flatten()
    }
}

fn certificate_valid<H: Hasher>(
    ensemble: &Ensemble,
    statement: &Committed,
    shares: &[crate::Share],
) -> bool {
    let f = ensemble.len() / 2;
    if shares.len() > ensemble.len() {
        return false;
    }
    let mut signers = BTreeSet::new();
    let mut all_members = true;
    let mut distinct = true;
    let mut signatures_ok = true;
    for share in shares {
        distinct &= signers.insert(share.keeper);
        let member = ensemble
            .iter()
            .find(|(member, _)| member.keeper == share.keeper);
        all_members &= member.is_some();
        if let Some((member, _)) = member {
            signatures_ok &= share_valid::<H>(share, statement, &member.key);
        }
    }
    rules::quorum(shares.len(), f, all_members, distinct, signatures_ok)
}

fn certificate_ensemble_valid(ensemble: &Ensemble) -> bool {
    if ensemble.len() < 3 || ensemble.len() % 2 == 0 {
        return false;
    }
    let mut ids = BTreeSet::new();
    let mut keys = BTreeSet::new();
    ensemble.iter().all(|(member, _)| {
        member.keeper.0 != 0 && ids.insert(member.keeper) && keys.insert(member.key)
    })
}

/// Checks a complete certificate under the supplied governing ensemble.
pub fn verify_certificate(
    ensemble: &Ensemble,
    statement: &Committed,
    shares: &[crate::Share],
) -> Result<(), ProofError> {
    (certificate_ensemble_valid(ensemble)
        && certificate_valid::<Sha256Tree>(ensemble, statement, shares))
    .then_some(())
    .ok_or(ProofError::Certificate)
}

/// Collects one valid share per keeper under the supplied governing ensemble.
/// A bad first candidate does not displace a later valid share from that keeper.
pub fn collect_certificate(
    statement: Committed,
    ensemble: &Ensemble,
    candidates: impl IntoIterator<Item = crate::Share>,
) -> Option<Certificate> {
    if !certificate_ensemble_valid(ensemble) {
        return None;
    }
    let mut shares = BTreeMap::new();
    for share in candidates {
        if let std::collections::btree_map::Entry::Vacant(slot) = shares.entry(share.keeper)
            && let Some((member, _)) = ensemble
                .iter()
                .find(|(member, _)| member.keeper == share.keeper)
            && share_valid::<Sha256Tree>(&share, &statement, &member.key)
        {
            slot.insert(share);
        }
    }
    rules::quorum(shares.len(), ensemble.len() / 2, true, true, true).then(|| Certificate {
        statement,
        shares: shares.into_values().collect(),
    })
}

/// Checks a prospective roster record at the next position of the verified journal prefix.
pub fn validate_roster_extension(
    chain: &VerifiedChain,
    record: &RosterRecord,
) -> Result<(), ProofError> {
    chain.roster.validate_extension(record)
}

/// Authenticates a canonical link cut using an outgoing ensemble established
/// by the supplied verified chain. A known link must match its stored cut.
pub fn verify_link_certificate(
    chain: &VerifiedChain,
    certified: &CertifiedLink,
) -> Result<(), ProofError> {
    let stmt = certified.statement()?;
    let index = usize::try_from(stmt.link.0).map_err(|_| ProofError::Link)?;
    let prev = index.checked_sub(1).ok_or(ProofError::Link)?;
    let before = chain.chain.states.get(prev).ok_or(ProofError::Link)?;
    if stmt.stream != chain.stream()
        || certified.link.previous != before.digest
        || chain
            .chain
            .states
            .get(index)
            .is_some_and(|after| after.canonical != Some(stmt))
        || (stmt.size == 0) != (stmt.root == Sha256Tree::empty())
        || !certificate_valid::<Sha256Tree>(
            &chain.chain.ensembles[before.ensemble],
            &stmt,
            &certified.shares,
        )
    {
        return Err(ProofError::Certificate);
    }
    Ok(())
}

fn roster_matches(roster: &Roster, at: Lsn, member: &Member, zone: &str) -> bool {
    roster
        .get(at, member.keeper)
        .is_some_and(|entry| entry.member == *member && entry.zone == zone)
}

fn verify_chain<H: Hasher>(
    genesis: &Genesis,
    digest: Digest,
    links: &[CertifiedLink],
    roster: &Roster,
    journal_stream: bool,
) -> Result<Chain, ProofError> {
    let mut prefix = Prefix::from_genesis(genesis);
    let mut chain = Chain {
        stream: stream_id(digest),
        params: genesis.params,
        ats: Vec::new(),
        epochs: Vec::new(),
        states: vec![State {
            digest,
            ensemble: 0,
            end: None,
            canonical: None,
        }],
        ensembles: vec![genesis.members.clone()],
    };

    for certified in links {
        let link = &certified.link;
        let previous = chain.tip();
        let statement = certified.statement_with::<H>()?;
        // The link's signed cut supplies the intervening record count.
        let at_ok =
            link.entry.at >= prefix.head && prefix.ended.is_none_or(|end| link.entry.at == end);
        let roster_ok = match &link.entry.kind {
            LinkKind::Reconfigure {
                member,
                zone,
                roster_at,
                ..
            } => {
                (!journal_stream || *roster_at <= link.entry.at)
                    && roster_matches(roster, *roster_at, member, zone)
            }
            _ => true,
        };
        let signed = (statement.size == 0) == (statement.root == H::empty())
            && certificate_valid::<H>(&prefix.ensemble, &statement, &certified.shares);
        prefix.head = link.entry.at;
        if !rules::step_rule(
            link.stream == chain.stream,
            link.index.0 == chain.states.len() as u64,
            link.previous == previous.digest,
            at_ok && prefix.push_link(&link.entry),
            signed,
            roster_ok,
        ) {
            return Err(ProofError::Link);
        }
        let mut ensemble = previous.ensemble;
        if matches!(link.entry.kind, LinkKind::Reconfigure { .. }) {
            ensemble = chain.ensembles.len();
            chain.ensembles.push(prefix.ensemble.clone());
        }
        chain.ats.push(link.entry.at);
        chain.epochs.push(link.entry.epoch);
        chain.states.push(State {
            digest: statement.digest,
            ensemble,
            end: prefix.ended,
            canonical: Some(statement),
        });
    }
    Ok(chain)
}

fn check_cut<H: Hasher>(chain: &Chain, cut: &CertifiedCut) -> Result<(), ProofError> {
    chain.verify_head::<H>(&cut.head)?;
    let statement = cut.head.statement;
    merkle::verify_consistency::<H>(
        cut.end.0,
        statement.size,
        cut.root,
        statement.root,
        &cut.path,
    )
}

fn verify_journal<H: Hasher>(
    anchor: &Anchor,
    proof: &JournalProof,
) -> Result<(Chain, Roster), ProofError> {
    let roster = Roster::fold(anchor, &proof.roster_records)?;
    // The fold serves as a placement hint. Verify all links from the anchor
    // and then authenticate the bytes at every supplied roster position.
    let chain = verify_chain::<H>(
        anchor.genesis(),
        H::hash(&anchor.genesis().bytes()?),
        &proof.links,
        &roster,
        true,
    )?;
    match &proof.cut {
        Some(cut) => {
            check_cut::<H>(&chain, cut)?;
            let hashes = proof
                .roster_records
                .iter()
                .map(|record| {
                    Ok(H::leaf(
                        &Leaf {
                            payload_sha256: H::hash(&record.bytes()?),
                        }
                        .bytes(),
                    ))
                })
                .collect::<Result<Vec<_>, ProofError>>()?;
            if cut.end != roster.end() || merkle::root::<H>(&hashes) != cut.root {
                return Err(ProofError::Genesis);
            }
        }
        None if proof.roster_records.is_empty() => {}
        None => return Err(ProofError::Genesis),
    }
    Ok((chain, roster))
}

/// Checks the journal chain, roster archive and stream links against the local anchor.
pub fn verify_authority(
    anchor: &Anchor,
    stream: StreamId,
    auth: &Authority,
) -> Result<VerifiedChain, ProofError> {
    verify_authority_with::<Sha256Tree>(anchor, stream, auth)
}

fn verify_authority_with<H: Hasher>(
    anchor: &Anchor,
    stream: StreamId,
    auth: &Authority,
) -> Result<VerifiedChain, ProofError> {
    let (journal, roster) = verify_journal::<H>(anchor, &auth.journal)?;
    let genesis = &auth.genesis;
    let digest = H::hash(&genesis.bytes()?);
    let enrolled = genesis.roster_at <= roster.end()
        && genesis
            .members
            .iter()
            .all(|(member, zone)| roster_matches(&roster, genesis.roster_at, member, zone));
    if !rules::genesis_ok(
        stream_id(digest) == stream,
        genesis.journal == anchor.genesis().journal,
        enrolled,
        authority::params_ok(genesis.params),
        authority::genesis_ok(genesis),
    ) {
        return Err(ProofError::Genesis);
    }
    let chain = if stream == journal.stream {
        if genesis != anchor.genesis() || auth.links != auth.journal.links {
            return Err(ProofError::Genesis);
        }
        journal.clone()
    } else {
        verify_chain::<H>(genesis, digest, &auth.links, &roster, false)?
    };
    let trust_base = journal
        .ensembles
        .iter()
        .chain(&chain.ensembles)
        .flatten()
        .map(|(member, _)| member.key)
        .collect();
    Ok(VerifiedChain {
        chain,
        roster,
        trust_base,
    })
}

/// An authenticated record prefix of a verified stream.
///
/// ```compile_fail,E0451
/// use journal_history::{Digest, Lsn, attest::{VerifiedChain, VerifiedCut}};
///
/// fn forge_cut(chain: VerifiedChain, end: Lsn, root: Digest) -> VerifiedCut {
///     VerifiedCut { chain, end, root }
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCut {
    chain: VerifiedChain,
    end: Lsn,
    root: Digest,
}

impl VerifiedCut {
    pub fn chain(&self) -> &VerifiedChain {
        &self.chain
    }

    pub fn end(&self) -> Lsn {
        self.end
    }

    pub fn root(&self) -> &Digest {
        &self.root
    }
}

pub fn verify_cut(anchor: &Anchor, cut: &Cut) -> Result<VerifiedCut, ProofError> {
    verify_cut_with::<Sha256Tree>(anchor, cut)
}

fn verify_cut_with<H: Hasher>(anchor: &Anchor, cut: &Cut) -> Result<VerifiedCut, ProofError> {
    let chain =
        verify_authority_with::<H>(anchor, cut.proof.head.statement.stream, &cut.authority)?;
    check_cut::<H>(&chain.chain, &cut.proof)?;
    Ok(VerifiedCut {
        chain,
        end: cut.proof.end,
        root: cut.proof.root,
    })
}

/// An authenticated leaf with its derived writer epoch.
///
/// ```compile_fail,E0451
/// use journal_history::{Digest, Epoch, Lsn, StreamId, attest::VerifiedLeaf};
///
/// fn forge_leaf(stream: StreamId, at: Lsn, writer_epoch: Epoch, payload_sha256: Digest) -> VerifiedLeaf {
///     VerifiedLeaf { stream, at, writer_epoch, payload_sha256 }
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedLeaf {
    stream: StreamId,
    at: Lsn,
    writer_epoch: Epoch,
    payload_sha256: Digest,
}

impl VerifiedLeaf {
    pub fn stream(&self) -> StreamId {
        self.stream
    }

    pub fn at(&self) -> Lsn {
        self.at
    }

    pub fn writer_epoch(&self) -> Epoch {
        self.writer_epoch
    }

    pub fn payload_sha256(&self) -> &Digest {
        &self.payload_sha256
    }
}

pub fn verify_inclusion(
    anchor: &Anchor,
    inclusion: &Inclusion,
) -> Result<VerifiedLeaf, ProofError> {
    verify_inclusion_with::<Sha256Tree>(anchor, inclusion)
}

fn verify_inclusion_with<H: Hasher>(
    anchor: &Anchor,
    inclusion: &Inclusion,
) -> Result<VerifiedLeaf, ProofError> {
    let cut = verify_cut_with::<H>(anchor, &inclusion.cut)?;
    let root = merkle::root_from_path::<H>(
        inclusion.at.0,
        H::leaf(&inclusion.leaf.bytes()),
        cut.end.0,
        &inclusion.path,
    )?;
    if root != cut.root {
        return Err(ProofError::Path);
    }
    Ok(VerifiedLeaf {
        stream: cut.chain.stream(),
        at: inclusion.at,
        writer_epoch: cut
            .chain
            .chain
            .record_epoch(inclusion.at)
            .ok_or(ProofError::Leaf)?,
        payload_sha256: inclusion.leaf.payload_sha256,
    })
}

/// An authenticated cut and all its leaves.
///
/// ```compile_fail,E0451
/// use journal_history::attest::{Leaf, VerifiedArchive, VerifiedCut};
///
/// fn forge_archive(cut: VerifiedCut, leaves: Vec<Leaf>) -> VerifiedArchive {
///     VerifiedArchive { cut, leaves }
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedArchive {
    cut: VerifiedCut,
    leaves: Vec<Leaf>,
}

impl VerifiedArchive {
    pub fn cut(&self) -> &VerifiedCut {
        &self.cut
    }

    pub fn leaves(&self) -> &[Leaf] {
        &self.leaves
    }
}

pub fn verify_archive(anchor: &Anchor, archive: &Archive) -> Result<VerifiedArchive, ProofError> {
    verify_archive_with::<Sha256Tree>(anchor, archive)
}

fn verify_archive_with<H: Hasher>(
    anchor: &Anchor,
    archive: &Archive,
) -> Result<VerifiedArchive, ProofError> {
    let cut = verify_cut_with::<H>(anchor, &archive.cut)?;
    if archive.leaves.len() as u64 != cut.end.0 {
        return Err(ProofError::Position);
    }
    let hashes: Vec<_> = archive
        .leaves
        .iter()
        .map(|leaf| H::leaf(&leaf.bytes()))
        .collect();
    if merkle::root::<H>(&hashes) != cut.root {
        return Err(ProofError::Path);
    }
    Ok(VerifiedArchive {
        cut,
        leaves: archive.leaves.clone(),
    })
}

/// A page whose records match an authenticated archive.
///
/// ```compile_fail,E0451
/// use journal_history::{Lsn, Page, StreamId, attest::VerifiedPage};
///
/// fn forge_page(stream: StreamId, end: Lsn, page: Page) -> VerifiedPage {
///     VerifiedPage { stream, end, page }
/// }
/// ```
#[derive(Clone, Debug)]
pub struct VerifiedPage {
    stream: StreamId,
    end: Lsn,
    page: Page,
}

impl VerifiedPage {
    pub fn stream(&self) -> StreamId {
        self.stream
    }

    pub fn end(&self) -> Lsn {
        self.end
    }

    pub fn page(&self) -> &Page {
        &self.page
    }
}

/// Checks the page's contiguous positions and payload bytes against the archive.
/// Source metadata remains advisory. `VerifiedPage::end` comes from the archive.
pub fn page_matches(archive: &VerifiedArchive, page: &Page) -> Result<VerifiedPage, ProofError> {
    let end = archive.cut.end;
    if let Some(&(from, _)) = page.records.first() {
        if !rules::page_positions_ok(from.0, page.records.len() as u64, page.floor.0, end.0) {
            return Err(ProofError::Position);
        }
        for (offset, (position, bytes)) in page.records.iter().enumerate() {
            if position.0 != from.0 + offset as u64 {
                return Err(ProofError::Position);
            }
            let expected = archive.leaves[(position.0 - 1) as usize];
            if !rules::page_digest_ok(Leaf::new(bytes) == expected) {
                return Err(ProofError::Leaf);
            }
        }
    }
    Ok(VerifiedPage {
        stream: archive.cut.chain.stream(),
        end,
        page: page.clone(),
    })
}

/// A cut at the greatest verified end. Ties keep the first candidate.
pub fn pick_survivor(cuts: &[VerifiedCut]) -> Option<&VerifiedCut> {
    cuts.iter().reduce(|best, cut| {
        if rules::pick_survivor(best.end.0, cut.end.0) {
            cut
        } else {
            best
        }
    })
}

/// Verdicts used by the executable-model differential harness. Custom
/// hashers only produce verdicts and cannot mint a verified history value.
#[doc(hidden)]
pub enum DifferentialProof<'a> {
    Cut(&'a Cut),
    Inclusion(&'a Inclusion),
    Archive(&'a Archive),
}

#[doc(hidden)]
pub fn differential_verdict<H: Hasher>(anchor: &Anchor, proof: DifferentialProof<'_>) -> bool {
    match proof {
        DifferentialProof::Cut(cut) => verify_cut_with::<H>(anchor, cut).is_ok(),
        DifferentialProof::Inclusion(inclusion) => {
            verify_inclusion_with::<H>(anchor, inclusion).is_ok()
        }
        DifferentialProof::Archive(archive) => verify_archive_with::<H>(anchor, archive).is_ok(),
    }
}
