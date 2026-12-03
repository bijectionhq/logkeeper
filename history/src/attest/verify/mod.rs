use std::collections::{BTreeMap, BTreeSet};

use crate::kernel::authority::{self, Prefix};
use crate::kernel::{
    Ensemble, Genesis, Link as EntryLink, LinkKind, Member, NodeId, Params, StreamConfig, Tenure,
    Zone,
};
use crate::{Digest, Epoch, JournalId, KeeperId, LinkIndex, Lsn, Page, ProofError, StreamId};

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
    /// Where the terminal link (`Extend` or `End`) sits, once in the chain.
    end: Option<Lsn>,
    canonical: Option<Committed>,
}

/// One verified segment: its genesis, one ensemble for its whole life, and
/// its links over virtual positions. Its Merkle tree holds the leaves of
/// positions `base + 1 ..= size`, so a statement of virtual size `size`
/// commits to a tree of `size - base` leaves.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Chain {
    stream: StreamId,
    genesis: Genesis,
    // These vectors have one entry per link. States also contains genesis.
    ats: Vec<Lsn>,
    epochs: Vec<u64>,
    states: Vec<State>,
    terminal: Option<EntryLink>,
    /// The tenure facts after the last supplied link: tenure kind, release
    /// and addressee, config in force.
    prefix: Prefix,
}

impl Chain {
    fn tip(&self) -> &State {
        self.states.last().expect("verified chain has its genesis")
    }

    fn base(&self) -> Lsn {
        self.genesis.base
    }

    fn ensemble(&self) -> &Ensemble {
        &self.genesis.members
    }

    /// The tree size of a virtual size, if it lies in this segment.
    fn tree_size(&self, size: u64) -> Result<u64, ProofError> {
        size.checked_sub(self.base().0).ok_or(ProofError::Position)
    }

    fn verify_head<H: Hasher>(&self, cert: &Certificate) -> Result<(), ProofError> {
        let stmt = cert.statement;
        let index = usize::try_from(stmt.link.0).map_err(|_| ProofError::Head)?;
        let state = self.states.get(index).ok_or(ProofError::Head)?;
        let end = state.end.unwrap_or(Lsn(0));
        if stmt.stream != self.stream
            || stmt.digest != state.digest
            || stmt.size < self.base().0
            || !rules::head_fits(
                authority::cut_ok(&self.ats, Lsn(stmt.size), stmt.link),
                stmt.size - self.base().0,
                stmt.root == H::empty(),
                state.end.is_some(),
                end.0,
                stmt.size,
            )
        {
            return Err(ProofError::Head);
        }
        if certificate_valid::<H>(self.ensemble(), &stmt, &cert.shares) {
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
        self.chain.ensemble()
    }

    /// The segment's genesis.
    pub fn genesis(&self) -> &Genesis {
        &self.chain.genesis
    }

    /// The virtual log this segment belongs to.
    pub fn log(&self) -> StreamId {
        self.chain.genesis.log_id()
    }

    /// The journal whose roster binds this segment's members.
    pub fn journal(&self) -> JournalId {
        self.chain.genesis.journal
    }

    /// The virtual position before this segment's first record.
    pub fn base(&self) -> Lsn {
        self.chain.base()
    }

    /// The segment's certified terminal link (`Extend` or `End`), if the
    /// supplied links reach it.
    pub fn terminal(&self) -> Option<&EntryLink> {
        self.chain.terminal.as_ref()
    }

    /// The successor named by a certified `Extend`.
    pub fn successor(&self) -> Option<&Genesis> {
        match &self.chain.terminal.as_ref()?.kind {
            LinkKind::Extend { next } => Some(next),
            _ => None,
        }
    }

    pub fn zones(&self) -> impl ExactSizeIterator<Item = &Zone> {
        self.ensemble().iter().map(|(_, zone)| zone)
    }

    pub fn params(&self) -> Params {
        self.chain.genesis.params
    }

    /// The newest seal in this proof is a lower bound on the current epoch.
    pub fn epoch_lower_bound(&self) -> Epoch {
        Epoch(self.chain.epochs.last().copied().unwrap_or(0))
    }

    /// The virtual end of the segment, once its terminal link is certified.
    pub fn end(&self) -> Option<Lsn> {
        self.chain.tip().end
    }

    /// The `End` position of the log, if this segment ended it.
    pub fn ended(&self) -> Option<Lsn> {
        self.chain
            .terminal
            .as_ref()
            .filter(|link| matches!(link.kind, LinkKind::End { .. }))
            .map(|link| link.at)
    }

    /// Whether the certified `End` carries the final deletion grant
    /// (`End{dispose: true}`, SPEC 5.8). `false` while not ended.
    pub fn disposed(&self) -> bool {
        matches!(
            self.chain.terminal.as_ref().map(|link| &link.kind),
            Some(LinkKind::End { dispose: true })
        )
    }

    /// The kind of the tenure in force at the supplied link tip.
    pub fn tenure(&self) -> Option<Tenure> {
        self.chain.prefix.tenure
    }

    /// Whether the tenure in force at the supplied link tip committed a
    /// `Release`, and to whom (`head_lin`'s `released`, `released_to`).
    pub fn released(&self) -> Option<Option<NodeId>> {
        self.chain
            .prefix
            .released
            .then_some(self.chain.prefix.released_to)
    }

    /// The config in force at the supplied link tip.
    pub fn config(&self) -> &StreamConfig {
        self.chain.prefix.config()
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

    /// Whether this chain was verified under `anchor`'s journal.
    pub fn verified_against(&self, anchor: &Anchor) -> bool {
        self.journal() == anchor.journal() && self.roster.anchored(anchor)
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
    if ensemble.len() < 3 || ensemble.len().is_multiple_of(2) {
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
        || stmt.size < chain.base().0
        || (stmt.size == chain.base().0) != (stmt.root == Sha256Tree::empty())
        || !certificate_valid::<Sha256Tree>(chain.ensemble(), &stmt, &certified.shares)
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

/// Checks a segment's links over virtual positions: each link continues the
/// hash chain, satisfies the kernel's `valid_next` (so an `Extend` binds its
/// successor by `extend_ok`), and carries a certificate of the segment's one
/// ensemble over its cut.
fn verify_chain<H: Hasher>(
    genesis: &Genesis,
    digest: Digest,
    links: &[CertifiedLink],
) -> Result<Chain, ProofError> {
    let stream = stream_id(digest);
    let base = genesis.base;
    let mut prefix = Prefix::from_genesis(genesis, stream);
    let mut chain = Chain {
        stream,
        genesis: genesis.clone(),
        ats: Vec::new(),
        epochs: Vec::new(),
        states: vec![State {
            digest,
            end: None,
            canonical: None,
        }],
        terminal: None,
        prefix: prefix.clone(),
    };

    for certified in links {
        let link = &certified.link;
        let previous = chain.tip();
        let statement = certified.statement_with::<H>()?;
        // The link's signed cut supplies the intervening record count. No
        // record follows a terminal or a release, and a Custody tenure
        // appends none.
        let at_ok = link.entry.at >= prefix.head
            && (prefix.record_open() || link.entry.at == prefix.head);
        let signed = statement.size >= base.0
            && (statement.size == base.0) == (statement.root == H::empty())
            && certificate_valid::<H>(&genesis.members, &statement, &certified.shares);
        prefix.head = link.entry.at;
        if !rules::step_rule(
            link.stream == chain.stream,
            link.index.0 == chain.states.len() as u64,
            link.previous == previous.digest,
            at_ok && prefix.push_link(&link.entry),
            signed,
            true,
        ) {
            return Err(ProofError::Link);
        }
        if matches!(
            link.entry.kind,
            LinkKind::Extend { .. } | LinkKind::End { .. }
        ) {
            chain.terminal = Some(link.entry.clone());
        }
        chain.ats.push(link.entry.at);
        chain.epochs.push(link.entry.epoch);
        chain.states.push(State {
            digest: statement.digest,
            end: prefix.terminal,
            canonical: Some(statement),
        });
    }
    chain.prefix = prefix;
    Ok(chain)
}

fn check_cut<H: Hasher>(chain: &Chain, cut: &CertifiedCut) -> Result<(), ProofError> {
    chain.verify_head::<H>(&cut.head)?;
    let statement = cut.head.statement;
    merkle::verify_consistency::<H>(
        chain.tree_size(cut.end.0)?,
        chain.tree_size(statement.size)?,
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
    )?;
    match &proof.cut {
        Some(cut) => {
            check_cut::<H>(&chain, cut)?;
            let hashes = proof
                .roster_records
                .iter()
                // Roster records are plain (never masking) journal records.
                .map(|record| Ok(H::leaf(&Leaf::of::<H>(&record.bytes()?, false).bytes())))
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
        verify_chain::<H>(genesis, digest, &auth.links)?
    };
    let trust_base = journal
        .ensemble()
        .iter()
        .chain(chain.ensemble())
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

    /// The record's leaf digest ([`super::record_digest`]): it binds the
    /// bytes and the masking class, so it is not `SHA-256(bytes)`.
    pub fn record_digest(&self) -> &Digest {
        &self.payload_sha256
    }

    /// Whether the verified leaf is the record `bytes` with class `masking`
    /// (CONTRACT §5a). A record whose masking bit was flipped fails.
    pub fn commits(&self, bytes: &[u8], masking: bool) -> bool {
        Leaf {
            payload_sha256: self.payload_sha256,
        }
        .commits(bytes, masking)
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
    let base = cut.chain.base().0;
    if inclusion.at.0 <= base {
        return Err(ProofError::Position);
    }
    let root = merkle::root_from_path::<H>(
        inclusion.at.0 - base,
        H::leaf(&inclusion.leaf.bytes()),
        cut.end.0.checked_sub(base).ok_or(ProofError::Position)?,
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
    let size = cut
        .end
        .0
        .checked_sub(cut.chain.base().0)
        .ok_or(ProofError::Position)?;
    if archive.leaves.len() as u64 != size {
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

/// The right edge of a segment tree over `leaves`: the roots of its maximal
/// aligned subtrees, left to right. A keeper that forgets leaves below `c`
/// keeps `frontier(leaves[..c])` (annex 2 §2.3).
pub fn frontier(leaves: &[Leaf]) -> Vec<Digest> {
    let mut edge = crate::merkle::Frontier::default();
    for leaf in leaves {
        edge.push(leaf.hash());
    }
    edge.peaks().collect()
}

/// AR3: the root of a segment tree of `size` leaves from the frontier of its
/// first `size - leaves.len()` leaves and the remaining leaves:
/// `rootFrom (frontier (take c ls)) (drop c (take n ls)) = mth (take n ls)`.
/// A frontier that cannot be the edge of `size - leaves.len()` leaves yields
/// the all-zero digest, which no SHA-256 tree root equals in practice.
pub fn frontier_root(frontier: &[Digest], leaves: &[Leaf], size: u64) -> Digest {
    let Some(prefix) = size.checked_sub(leaves.len() as u64) else {
        return [0; 32];
    };
    let Some(mut edge) = crate::merkle::Frontier::from_peaks(prefix, frontier) else {
        return [0; 32];
    };
    for leaf in leaves {
        edge.push(leaf.hash());
    }
    edge.root()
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
    masking: Vec<bool>,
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

    /// Each record's masking class, as the archive's leaves commit to it
    /// (CONTRACT §5a), in page order.
    pub fn masking(&self) -> &[bool] {
        &self.masking
    }
}

/// Checks the page's contiguous positions and payload bytes against the archive.
/// Source metadata remains advisory. `VerifiedPage::end` comes from the archive.
/// A page carries bytes only, so each leaf must commit to the bytes under one
/// of the two classes; the class it commits to is `VerifiedPage::masking`.
pub fn page_matches(archive: &VerifiedArchive, page: &Page) -> Result<VerifiedPage, ProofError> {
    let end = archive.cut.end;
    let base = archive.cut.chain.base().0;
    let mut masking = Vec::with_capacity(page.records.len());
    if let Some(&(from, _)) = page.records.first() {
        if from.0 <= base
            || !rules::page_positions_ok(from.0, page.records.len() as u64, page.floor.0, end.0)
        {
            return Err(ProofError::Position);
        }
        for (offset, (position, bytes)) in page.records.iter().enumerate() {
            if position.0 != from.0 + offset as u64 {
                return Err(ProofError::Position);
            }
            let expected = archive.leaves[(position.0 - base - 1) as usize];
            let plain = expected.commits(bytes, false);
            let masked = !plain && expected.commits(bytes, true);
            if !rules::page_digest_ok(plain || masked) {
                return Err(ProofError::Leaf);
            }
            masking.push(masked);
        }
    }
    Ok(VerifiedPage {
        stream: archive.cut.chain.stream(),
        end,
        page: page.clone(),
        masking,
    })
}

/// The region's anchor set: every journal a verifier trusts, by id (A-anchor).
/// Signed time and segment chains are accepted against any of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnchorSet {
    anchors: BTreeMap<JournalId, Anchor>,
}

impl AnchorSet {
    /// Fails if two anchors name the same journal.
    pub fn new(anchors: impl IntoIterator<Item = Anchor>) -> Result<Self, ProofError> {
        let mut set = BTreeMap::new();
        for anchor in anchors {
            if set.insert(anchor.journal(), anchor).is_some() {
                return Err(ProofError::Anchor);
            }
        }
        Ok(Self { anchors: set })
    }

    pub fn get(&self, journal: JournalId) -> Option<&Anchor> {
        self.anchors.get(&journal)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Anchor> {
        self.anchors.values()
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }
}

/// `chain_link_ok(pred, next)` (annex 2 §2.2, VS6): `pred` ends with a
/// certified `Extend{next}` whose binding `extend_ok` checks, and both
/// segments' journals are anchored in the region's set. The tenure rules of
/// that `Extend` (config in force, Custody scope preservation) were checked
/// by `valid_next` when `pred`'s links were verified. The roster binding
/// of `next.members` to `roster(next.journal, next.roster_at)` is checked
/// when `next` itself is verified ([`verify_successor`]).
pub fn chain_link_ok(
    pred: &VerifiedChain,
    next: &Genesis,
    anchors: &AnchorSet,
) -> Result<(), ProofError> {
    let terminal = pred.terminal().ok_or(ProofError::Link)?;
    let names_next = matches!(&terminal.kind, LinkKind::Extend { next: named } if **named == *next);
    let pred_anchored = anchors
        .get(pred.journal())
        .is_some_and(|anchor| pred.verified_against(anchor));
    if rules::chain_link(
        names_next,
        names_next && authority::extend_ok(pred.genesis(), pred.stream(), terminal, next),
        pred_anchored,
        anchors.get(next.journal).is_some(),
    ) {
        Ok(())
    } else {
        Err(ProofError::Link)
    }
}

/// Verifies the segment `stream` of a virtual log under the region's anchor
/// set. A first segment (`prev = None`) needs no predecessor; a later one
/// needs its verified predecessor and [`chain_link_ok`]. Walking `j` links
/// costs `j` such checks: proofs across segments depend on moves, not
/// records.
pub fn verify_successor(
    anchors: &AnchorSet,
    pred: Option<&VerifiedChain>,
    stream: StreamId,
    auth: &Authority,
) -> Result<VerifiedChain, ProofError> {
    let anchor = anchors
        .get(auth.genesis.journal)
        .ok_or(ProofError::Anchor)?;
    match (pred, &auth.genesis.prev) {
        (None, None) => {}
        (Some(pred), Some(_)) => chain_link_ok(pred, &auth.genesis, anchors)?,
        _ => return Err(ProofError::Genesis),
    }
    verify_authority(anchor, stream, auth)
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
