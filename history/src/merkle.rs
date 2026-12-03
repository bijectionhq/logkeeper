//! RFC 6962 Merkle trees: the paged, append-only tree of a stream's leaves,
//! the small trees over one keeper round's statements, and proof checks.
//!
//! A leaf hashes as `SHA-256(0x00 ‖ leaf)` and a node as
//! `SHA-256(0x01 ‖ left ‖ right)`. The empty tree's root is `SHA-256("")`.

use std::{fmt, io, ops::Range, sync::Arc};

use sha2::{Digest as _, Sha256};

use crate::{Digest, Lsn, ProofError, StreamId};

/// Leaves per page. A tree and its snapshot share pages of this size.
pub const PAGE: usize = 256;

/// One leaf of a stream's tree, at its one-based position.
pub trait MerkleLeaf: Copy + Eq + fmt::Debug + Send + Sync + 'static {
    fn stream(&self) -> StreamId;
    fn at(&self) -> Lsn;
    /// Whether the leaf is well formed on its own.
    fn valid(&self) -> bool;
    /// The RFC 6962 leaf hash.
    fn hash(&self) -> Digest;
}

/// A full page whose leaves live in storage rather than memory.
pub trait StoredPage<L>: fmt::Debug + Send + Sync {
    fn load(&self) -> io::Result<Arc<[L]>>;
}

/// A tree read that needed a stored page and could not load it, or asked for
/// something the tree does not hold.
#[derive(Debug)]
pub enum ReadError {
    Proof(ProofError),
    Page(io::Error),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Proof(error) => error.fmt(f),
            Self::Page(error) => write!(f, "history page is unreadable: {error}"),
        }
    }
}

impl std::error::Error for ReadError {}

impl From<ProofError> for ReadError {
    fn from(error: ProofError) -> Self {
        Self::Proof(error)
    }
}

impl From<io::Error> for ReadError {
    fn from(error: io::Error) -> Self {
        Self::Page(error)
    }
}

/// Append-only Merkle tree indexed by one-based journal positions.
///
/// Leaves live in immutable full pages, each with its subtree root, and a
/// partial tail. A full page is held in memory until a snapshot stores it,
/// then only its root stays and its leaves are read back on demand. A clone
/// shares the page and level vectors until one side appends a page, and a
/// proof reads at most two pages.
#[derive(Clone, Debug)]
pub struct Tree<L> {
    stream: Option<StreamId>,
    pages: Arc<Vec<Page<L>>>,
    // Level h holds the root of every complete, aligned run of 2^h pages.
    levels: Arc<Vec<Vec<Digest>>>,
    tail: Vec<L>,
}

impl<L> Default for Tree<L> {
    fn default() -> Self {
        Self {
            stream: None,
            pages: Arc::default(),
            levels: Arc::default(),
            tail: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
enum Page<L> {
    Resident(Arc<[L]>),
    Stored(Arc<dyn StoredPage<L>>),
}

// Every page's root is in the first level, so equal levels and tails are
// equal leaves, whichever pages are stored.
impl<L: MerkleLeaf> PartialEq for Tree<L> {
    fn eq(&self, other: &Self) -> bool {
        self.stream == other.stream && self.levels == other.levels && self.tail == other.tail
    }
}

impl<L: MerkleLeaf> Eq for Tree<L> {}

impl<L: MerkleLeaf> Tree<L> {
    pub fn append(&mut self, leaf: L) -> Result<(), ProofError> {
        Self::check_append(&leaf, self.size() + 1, self.stream)?;
        self.insert(leaf);
        Ok(())
    }

    pub fn extend(&mut self, leaves: impl IntoIterator<Item = L>) -> Result<(), ProofError> {
        let leaves: Vec<_> = leaves.into_iter().collect();
        let stream = self
            .stream
            .or_else(|| leaves.first().map(|leaf| leaf.stream()));
        for (index, leaf) in leaves.iter().enumerate() {
            Self::check_append(leaf, self.size() + index as u64 + 1, stream)?;
        }
        for leaf in leaves {
            self.insert(leaf);
        }
        Ok(())
    }

    fn check_append(leaf: &L, at: u64, stream: Option<StreamId>) -> Result<(), ProofError> {
        if !leaf.valid() || stream.is_some_and(|expected| expected != leaf.stream()) {
            return Err(ProofError::Leaf);
        }
        if leaf.at().0 != at {
            return Err(ProofError::Position);
        }
        Ok(())
    }

    fn insert(&mut self, leaf: L) {
        self.stream.get_or_insert(leaf.stream());
        self.tail.push(leaf);
        if self.tail.len() < PAGE {
            return;
        }
        let leaves: Arc<[L]> = std::mem::take(&mut self.tail).into();
        let mut hash = leaves_root(&leaves);
        let pages = Arc::make_mut(&mut self.pages);
        pages.push(Page::Resident(leaves));
        let mut nodes = pages.len();
        let levels = Arc::make_mut(&mut self.levels);
        let mut height = 0;
        loop {
            if height == levels.len() {
                levels.push(Vec::new());
            }
            let level = &mut levels[height];
            level.push(hash);
            if nodes % 2 == 1 {
                return;
            }
            hash = parent(level[level.len() - 2], hash);
            nodes /= 2;
            height += 1;
        }
    }

    /// The number of full pages.
    pub fn full_pages(&self) -> usize {
        self.pages.len()
    }

    /// The number of full pages whose leaves are in storage, not memory.
    pub fn stored_pages(&self) -> usize {
        self.pages
            .iter()
            .filter(|page| matches!(page, Page::Stored(_)))
            .count()
    }

    /// The root of full page `index`.
    pub fn page_root(&self, index: usize) -> Option<Digest> {
        self.levels.first()?.get(index).copied()
    }

    /// The leaves of page `index`: a full page, or the partial tail after
    /// the last one.
    /// A stored full page must match its retained root.
    pub fn page(&self, index: usize) -> io::Result<Arc<[L]>> {
        match self.pages.get(index) {
            Some(Page::Resident(leaves)) => Ok(leaves.clone()),
            Some(Page::Stored(page)) => {
                let leaves = page.load()?;
                if leaves.len() != PAGE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stored history page is not full",
                    ));
                }
                if self.page_root(index) != Some(leaves_root(&leaves)) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stored history page does not match its retained root",
                    ));
                }
                Ok(leaves)
            }
            None if index == self.pages.len() => Ok(self.tail.as_slice().into()),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "history page is beyond the tree",
            )),
        }
    }

    /// Lets full page `index` drop its leaves for `stored`, if its root is
    /// `root`. Returns whether the page is now stored.
    pub fn store(&mut self, index: usize, root: Digest, stored: Arc<dyn StoredPage<L>>) -> bool {
        if self.page_root(index) != Some(root) {
            return false;
        }
        Arc::make_mut(&mut self.pages)[index] = Page::Stored(stored);
        true
    }

    /// Every leaf in position order.
    pub fn leaves(&self) -> impl Iterator<Item = io::Result<L>> + '_ {
        let pages = self.pages.len() + usize::from(!self.tail.is_empty());
        (0..pages).flat_map(move |index| {
            let (leaves, error) = match self.page(index) {
                Ok(leaves) => (Some(leaves), None),
                Err(error) => (None, Some(error)),
            };
            leaves
                .into_iter()
                .flat_map(|leaves| (0..leaves.len()).map(move |offset| Ok(leaves[offset])))
                .chain(error.map(Err))
        })
    }

    /// The leaves at zero-based indexes `start..end`.
    pub fn leaf_range(&self, start: u64, end: u64) -> io::Result<Vec<L>> {
        Reader::new(self).leaf_range(start, end.min(self.size()))
    }

    pub fn leaf(&self, at: Lsn) -> io::Result<Option<L>> {
        let Some(index) = at.0.checked_sub(1).filter(|index| *index < self.size()) else {
            return Ok(None);
        };
        Ok(Reader::new(self).leaf_range(index, index + 1)?.pop())
    }

    pub fn stream(&self) -> Option<StreamId> {
        self.stream
    }

    pub fn size(&self) -> u64 {
        (self.pages.len() * PAGE + self.tail.len()) as u64
    }

    /// The current root, from page roots and the tail alone.
    pub fn root(&self) -> Digest {
        Reader::new(self)
            .root_range(0, self.size())
            .expect("the current root reads no stored page")
    }

    pub fn root_at(&self, size: u64) -> Result<Digest, ReadError> {
        if size > self.size() {
            return Err(ProofError::Position.into());
        }
        Ok(Reader::new(self).root_range(0, size)?)
    }

    pub fn inclusion(&self, at: Lsn, size: u64) -> Result<Vec<Digest>, ReadError> {
        if size > self.size() {
            return Err(ProofError::Position.into());
        }
        let mut reader = Reader::new(self);
        inclusion_ranges(at, size)?
            .into_iter()
            .map(|range| Ok(reader.root_range(range.start, range.end - range.start)?))
            .collect()
    }

    pub fn consistency(
        &self,
        earlier_size: u64,
        later_size: u64,
    ) -> Result<Vec<Digest>, ReadError> {
        if later_size > self.size() {
            return Err(ProofError::Position.into());
        }
        let mut reader = Reader::new(self);
        consistency_ranges(earlier_size, later_size)?
            .into_iter()
            .map(|range| Ok(reader.root_range(range.start, range.end - range.start)?))
            .collect()
    }
}

/// One read of a tree, keeping the pages it loaded. The sub-page ranges of
/// a proof lie in the pages holding its leaf, its earlier size and its size.
struct Reader<'a, L> {
    tree: &'a Tree<L>,
    loaded: Vec<(usize, Arc<[L]>)>,
}

impl<'a, L: MerkleLeaf> Reader<'a, L> {
    fn new(tree: &'a Tree<L>) -> Self {
        Self {
            tree,
            loaded: Vec::new(),
        }
    }

    fn page(&mut self, index: usize) -> io::Result<Arc<[L]>> {
        if let Some((_, leaves)) = self.loaded.iter().find(|(loaded, _)| *loaded == index) {
            return Ok(leaves.clone());
        }
        let leaves = self.tree.page(index)?;
        self.loaded.push((index, leaves.clone()));
        Ok(leaves)
    }

    fn leaf_range(&mut self, start: u64, end: u64) -> io::Result<Vec<L>> {
        let page = PAGE as u64;
        let mut leaves = Vec::with_capacity(end.saturating_sub(start) as usize);
        let mut index = start;
        while index < end {
            let loaded = self.page((index / page) as usize)?;
            let from = (index % page) as usize;
            let to = (end - index / page * page).min(page) as usize;
            leaves.extend_from_slice(&loaded[from..to.min(loaded.len())]);
            index = (index / page + 1) * page;
        }
        Ok(leaves)
    }

    fn root_range(&mut self, start: u64, size: u64) -> io::Result<Digest> {
        if size == 0 {
            return Ok(empty_root());
        }
        let page = PAGE as u64;
        if size.is_power_of_two() && size >= page && start.is_multiple_of(size) {
            let height = (size / page).trailing_zeros() as usize;
            return Ok(self.tree.levels[height][(start / size) as usize]);
        }
        if size <= page && start / page == (start + size - 1) / page {
            return Ok(leaves_root(&self.leaf_range(start, start + size)?));
        }
        let split = split(size);
        Ok(parent(
            self.root_range(start, split)?,
            self.root_range(start + split, size - split)?,
        ))
    }
}

/// The disjoint zero-based ranges whose roots form an inclusion proof, in
/// proof order. A reader may hash them in position order and rearrange the roots.
pub fn inclusion_ranges(at: Lsn, size: u64) -> Result<Vec<Range<u64>>, ProofError> {
    if at.0 == 0 || at.0 > size {
        return Err(ProofError::Position);
    }
    let mut path = Vec::new();
    let (mut start, mut end) = (0, size);
    let index = at.0 - 1;
    while end - start > 1 {
        let mid = start + split(end - start);
        if index < mid {
            path.push(mid..end);
            end = mid;
        } else {
            path.push(start..mid);
            start = mid;
        }
    }
    path.reverse();
    Ok(path)
}

/// The disjoint zero-based ranges whose roots form a consistency proof, in
/// proof order.
pub fn consistency_ranges(earlier: u64, later: u64) -> Result<Vec<Range<u64>>, ProofError> {
    if earlier > later {
        return Err(ProofError::Position);
    }
    let mut path = Vec::new();
    if earlier == 0 {
        return Ok(path);
    }
    let (mut start, mut end) = (0, later);
    while earlier < end {
        let mid = start + split(end - start);
        if earlier <= mid {
            path.push(mid..end);
            end = mid;
        } else {
            path.push(start..mid);
            start = mid;
        }
    }
    if start != 0 {
        path.push(start..end);
    }
    path.reverse();
    Ok(path)
}

/// The right edge of an append-only tree: the root of every maximal aligned
/// subtree, enough to extend the tree and compute its root without its leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frontier {
    size: u64,
    // (height, root) of each maximal aligned subtree, in decreasing height.
    peaks: Vec<(u32, Digest)>,
}

impl Frontier {
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The roots of the maximal aligned subtrees, from left to right.
    pub fn peaks(&self) -> impl Iterator<Item = Digest> + '_ {
        self.peaks.iter().map(|&(_, root)| root)
    }

    /// Restores a frontier from the peaks of a prefix of `size` leaves.
    pub fn from_peaks(size: u64, peaks: &[Digest]) -> Option<Self> {
        if peaks.len() != size.count_ones() as usize {
            return None;
        }
        let heights = (0..u64::BITS)
            .rev()
            .filter(|height| size & (1 << height) != 0);
        Some(Self {
            size,
            peaks: heights.zip(peaks.iter().copied()).collect(),
        })
    }

    /// Appends one leaf hash.
    pub fn push(&mut self, leaf: Digest) {
        let mut node = (0, leaf);
        while let Some(&(height, left)) = self.peaks.last() {
            if height != node.0 {
                break;
            }
            self.peaks.pop();
            node = (height + 1, parent(left, node.1));
        }
        self.peaks.push(node);
        self.size += 1;
    }

    /// The root of the tree so far, by the same split rule as [`root`].
    pub fn root(&self) -> Digest {
        let mut peaks = self.peaks.iter().rev();
        let Some(&(_, mut root)) = peaks.next() else {
            return empty_root();
        };
        for &(_, left) in peaks {
            root = parent(left, root);
        }
        root
    }
}

/// The root of the empty tree.
pub fn empty_root() -> Digest {
    Sha256::digest([]).into()
}

/// The RFC 6962 hash of one leaf's bytes.
pub fn leaf_hash(bytes: &[u8]) -> Digest {
    let mut digest = Sha256::new();
    digest.update([0]);
    digest.update(bytes);
    digest.finalize().into()
}

/// The root over leaf hashes, as for one keeper round's statements.
pub fn root(hashes: &[Digest]) -> Digest {
    match hashes {
        [] => empty_root(),
        [hash] => *hash,
        _ => {
            let (left, right) = hashes.split_at(split(hashes.len() as u64) as usize);
            parent(root(left), root(right))
        }
    }
}

/// The inclusion path of `hashes[index]`, leaf first.
pub fn path(hashes: &[Digest], index: usize) -> Vec<Digest> {
    let mut path = Vec::new();
    let (mut start, mut size, mut index) = (0, hashes.len(), index);
    let mut siblings = Vec::new();
    while size > 1 {
        let split = split(size as u64) as usize;
        if index < split {
            siblings.push(root(&hashes[start + split..start + size]));
            size = split;
        } else {
            siblings.push(root(&hashes[start..start + split]));
            start += split;
            index -= split;
            size -= split;
        }
    }
    // Siblings were found root first; a path lists them leaf first.
    while let Some(sibling) = siblings.pop() {
        path.push(sibling);
    }
    path
}

fn leaves_root<L: MerkleLeaf>(leaves: &[L]) -> Digest {
    match leaves {
        [] => empty_root(),
        [leaf] => leaf.hash(),
        _ => {
            let (left, right) = leaves.split_at(split(leaves.len() as u64) as usize);
            parent(leaves_root(left), leaves_root(right))
        }
    }
}

fn parent(left: Digest, right: Digest) -> Digest {
    let mut digest = Sha256::new();
    digest.update([1]);
    digest.update(left);
    digest.update(right);
    digest.finalize().into()
}

// The largest power of two strictly smaller than size.
fn split(size: u64) -> u64 {
    1 << (size - 1).ilog2()
}

/// Checks that `leaf` is at one-based `at` in the tree of `size` with root `expected`.
pub fn verify_inclusion(
    at: u64,
    leaf: Digest,
    size: u64,
    expected: Digest,
    path: &[Digest],
) -> Result<(), ProofError> {
    if root_from_path(at, leaf, size, path)? != expected {
        return Err(ProofError::Path);
    }
    Ok(())
}

/// The root of the tree of `size` in which `leaf` is at one-based `at` with `path`.
pub fn root_from_path(
    at: u64,
    leaf: Digest,
    size: u64,
    path: &[Digest],
) -> Result<Digest, ProofError> {
    if at == 0 || at > size {
        return Err(ProofError::Position);
    }
    let mut path = path.iter().copied();
    let root = inclusion_root(&mut path, at - 1, size, leaf)?;
    if path.next().is_some() {
        return Err(ProofError::Path);
    }
    Ok(root)
}

fn inclusion_root(
    path: &mut impl Iterator<Item = Digest>,
    index: u64,
    size: u64,
    leaf: Digest,
) -> Result<Digest, ProofError> {
    if size == 1 {
        return Ok(leaf);
    }
    let split = split(size);
    if index < split {
        let left = inclusion_root(path, index, split, leaf)?;
        Ok(parent(left, path.next().ok_or(ProofError::Path)?))
    } else {
        let right = inclusion_root(path, index - split, size - split, leaf)?;
        Ok(parent(path.next().ok_or(ProofError::Path)?, right))
    }
}

/// Checks that the tree of `earlier_size` with root `earlier` is a prefix of
/// the tree of `later_size` with root `later`.
pub fn verify_consistency(
    earlier_size: u64,
    later_size: u64,
    earlier: Digest,
    later: Digest,
    path: &[Digest],
) -> Result<(), ProofError> {
    if earlier_size > later_size {
        return Err(ProofError::Position);
    }
    if earlier_size == 0 {
        return if earlier == empty_root() && path.is_empty() {
            Ok(())
        } else {
            Err(ProofError::Path)
        };
    }
    let mut path = path.iter().copied();
    let roots = consistency_roots(&mut path, earlier_size, later_size, Some(earlier))?;
    if roots != (earlier, later) || path.next().is_some() {
        return Err(ProofError::Path);
    }
    Ok(())
}

fn consistency_roots(
    path: &mut impl Iterator<Item = Digest>,
    earlier: u64,
    size: u64,
    known: Option<Digest>,
) -> Result<(Digest, Digest), ProofError> {
    if earlier == size {
        let root = known.or_else(|| path.next()).ok_or(ProofError::Path)?;
        return Ok((root, root));
    }
    let split = split(size);
    if earlier <= split {
        let (earlier, left) = consistency_roots(path, earlier, split, known)?;
        let right = path.next().ok_or(ProofError::Path)?;
        Ok((earlier, parent(left, right)))
    } else {
        let (before, after) = consistency_roots(path, earlier - split, size - split, None)?;
        let left = path.next().ok_or(ProofError::Path)?;
        Ok((parent(left, before), parent(left, after)))
    }
}
