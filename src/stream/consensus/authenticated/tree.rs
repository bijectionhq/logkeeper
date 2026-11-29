use std::{fmt, io, sync::Arc};

use journal_contract::{Lsn, StreamId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::{Hash, Leaf, ProofError};

/// Leaves per page. A tree and its snapshot share pages of this size.
pub const PAGE: usize = 256;

/// A full page whose leaves live in storage rather than memory.
pub trait StoredPage: fmt::Debug + Send + Sync {
    fn load(&self) -> io::Result<Arc<[Leaf]>>;
}

/// A tree read that needed a stored page and could not load it, or asked for
/// something the tree does not hold.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Proof(#[from] ProofError),
    #[error("authenticated page is unreadable: {0}")]
    Page(#[from] io::Error),
}

/// Append-only Merkle tree indexed by one-based journal positions.
///
/// Leaves live in immutable full pages, each with its subtree root, and a
/// partial tail. A full page is held in memory until a snapshot stores it,
/// then only its root stays and its leaves are read back on demand. A clone
/// shares the page and level vectors until one side appends a page, and a
/// proof reads at most two pages.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    stream: Option<StreamId>,
    pages: Arc<Vec<Page>>,
    // Level h holds the root of every complete, aligned run of 2^h pages.
    levels: Arc<Vec<Vec<Hash>>>,
    tail: Vec<Leaf>,
}

#[derive(Clone, Debug)]
enum Page {
    Resident(Arc<[Leaf]>),
    Stored(Arc<dyn StoredPage>),
}

impl Page {
    fn load(&self) -> io::Result<Arc<[Leaf]>> {
        match self {
            Self::Resident(leaves) => Ok(leaves.clone()),
            Self::Stored(page) => {
                let leaves = page.load()?;
                if leaves.len() != PAGE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stored authenticated page is not full",
                    ));
                }
                Ok(leaves)
            }
        }
    }
}

// Every page's root is in the first level, so equal levels and tails are
// equal leaves, whichever pages are stored.
impl PartialEq for Tree {
    fn eq(&self, other: &Self) -> bool {
        self.stream == other.stream && self.levels == other.levels && self.tail == other.tail
    }
}

impl Eq for Tree {}

impl Tree {
    pub fn append(&mut self, leaf: Leaf) -> Result<(), ProofError> {
        Self::check_append(&leaf, self.size() + 1, self.stream)?;
        self.insert(leaf);
        Ok(())
    }

    pub fn extend(&mut self, leaves: impl IntoIterator<Item = Leaf>) -> Result<(), ProofError> {
        let leaves: Vec<_> = leaves.into_iter().collect();
        let stream = self.stream.or_else(|| leaves.first().map(|leaf| leaf.stream));
        for (index, leaf) in leaves.iter().enumerate() {
            let at = self.size() + index as u64 + 1;
            Self::check_append(leaf, at, stream)?;
        }
        for leaf in leaves {
            self.insert(leaf);
        }
        Ok(())
    }

    fn check_append(leaf: &Leaf, at: u64, stream: Option<StreamId>) -> Result<(), ProofError> {
        if !leaf.valid() || stream.is_some_and(|expected| expected != leaf.stream) {
            return Err(ProofError::Leaf);
        }
        if leaf.at.0 != at {
            return Err(ProofError::Position);
        }
        Ok(())
    }

    fn insert(&mut self, leaf: Leaf) {
        self.stream.get_or_insert(leaf.stream);
        self.tail.push(leaf);
        if self.tail.len() < PAGE {
            return;
        }
        let leaves: Arc<[Leaf]> = std::mem::take(&mut self.tail).into();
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
    pub fn page_root(&self, index: usize) -> Option<Hash> {
        self.levels.first()?.get(index).copied()
    }

    /// The leaves of page `index`: a full page, or the partial tail after
    /// the last one.
    pub fn page(&self, index: usize) -> io::Result<Arc<[Leaf]>> {
        match self.pages.get(index) {
            Some(page) => page.load(),
            None if index == self.pages.len() => Ok(self.tail.as_slice().into()),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "authenticated page is beyond the tree",
            )),
        }
    }

    /// Lets full page `index` drop its leaves for `stored`, if its root is
    /// `root`. Returns whether the page is now stored.
    pub fn store(&mut self, index: usize, root: Hash, stored: Arc<dyn StoredPage>) -> bool {
        if self.page_root(index) != Some(root) {
            return false;
        }
        Arc::make_mut(&mut self.pages)[index] = Page::Stored(stored);
        true
    }

    /// Every leaf in position order.
    pub fn leaves(&self) -> impl Iterator<Item = io::Result<Leaf>> + '_ {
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
    pub fn leaf_range(&self, start: u64, end: u64) -> io::Result<Vec<Leaf>> {
        Reader::new(self).leaf_range(start, end.min(self.size()))
    }

    pub fn leaf(&self, at: Lsn) -> io::Result<Option<Leaf>> {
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

    pub fn empty_root() -> Hash {
        Sha256::digest([]).into()
    }

    /// The current root, from page roots and the tail alone.
    pub fn root(&self) -> Hash {
        Reader::new(self)
            .root_range(0, self.size())
            .expect("the current root reads no stored page")
    }

    pub fn root_at(&self, size: u64) -> Result<Hash, ReadError> {
        if size > self.size() {
            return Err(ProofError::Position.into());
        }
        Ok(Reader::new(self).root_range(0, size)?)
    }

    pub fn inclusion(&self, at: Lsn, size: u64) -> Result<Vec<Hash>, ReadError> {
        if at.0 == 0 || at.0 > size || size > self.size() {
            return Err(ProofError::Position.into());
        }
        let mut path = Vec::new();
        Reader::new(self).inclusion_path(0, at.0 - 1, size, &mut path)?;
        Ok(path)
    }

    pub fn consistency(&self, earlier_size: u64, later_size: u64) -> Result<Vec<Hash>, ReadError> {
        if earlier_size > later_size || later_size > self.size() {
            return Err(ProofError::Position.into());
        }
        let mut path = Vec::new();
        if earlier_size != 0 {
            Reader::new(self).consistency_path(0, earlier_size, later_size, true, &mut path)?;
        }
        Ok(path)
    }
}

/// One read of a tree, keeping the pages it loaded. The sub-page ranges of
/// a proof lie in the pages holding its leaf, its earlier size and its size.
struct Reader<'a> {
    tree: &'a Tree,
    loaded: Vec<(usize, Arc<[Leaf]>)>,
}

impl<'a> Reader<'a> {
    fn new(tree: &'a Tree) -> Self {
        Self {
            tree,
            loaded: Vec::new(),
        }
    }

    fn page(&mut self, index: usize) -> io::Result<Arc<[Leaf]>> {
        if let Some((_, leaves)) = self.loaded.iter().find(|(loaded, _)| *loaded == index) {
            return Ok(leaves.clone());
        }
        let leaves = self.tree.page(index)?;
        self.loaded.push((index, leaves.clone()));
        Ok(leaves)
    }

    fn leaf_range(&mut self, start: u64, end: u64) -> io::Result<Vec<Leaf>> {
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

    fn root_range(&mut self, start: u64, size: u64) -> io::Result<Hash> {
        if size == 0 {
            return Ok(Tree::empty_root());
        }
        let page = PAGE as u64;
        if size.is_power_of_two() && size >= page && start % size == 0 {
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

    fn inclusion_path(&mut self, start: u64, index: u64, size: u64, path: &mut Vec<Hash>) -> io::Result<()> {
        if size == 1 {
            return Ok(());
        }
        let split = split(size);
        if index < split {
            self.inclusion_path(start, index, split, path)?;
            path.push(self.root_range(start + split, size - split)?);
        } else {
            self.inclusion_path(start + split, index - split, size - split, path)?;
            path.push(self.root_range(start, split)?);
        }
        Ok(())
    }

    fn consistency_path(
        &mut self,
        start: u64,
        earlier: u64,
        size: u64,
        known: bool,
        path: &mut Vec<Hash>,
    ) -> io::Result<()> {
        if earlier == size {
            if !known {
                path.push(self.root_range(start, size)?);
            }
            return Ok(());
        }
        let split = split(size);
        if earlier <= split {
            self.consistency_path(start, earlier, split, known, path)?;
            path.push(self.root_range(start + split, size - split)?);
        } else {
            self.consistency_path(start + split, earlier - split, size - split, false, path)?;
            path.push(self.root_range(start, split)?);
        }
        Ok(())
    }
}

impl Serialize for Tree {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error, SerializeSeq};
        let mut sequence = serializer.serialize_seq(Some(self.size() as usize))?;
        for leaf in self.leaves() {
            sequence.serialize_element(&leaf.map_err(S::Error::custom)?)?;
        }
        sequence.end()
    }
}

impl<'de> Deserialize<'de> for Tree {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let leaves = Vec::<Leaf>::deserialize(deserializer)?;
        let mut tree = Self::default();
        tree.extend(leaves).map_err(serde::de::Error::custom)?;
        Ok(tree)
    }
}

/// The Merkle root of a contiguous run of leaves.
fn leaves_root(leaves: &[Leaf]) -> Hash {
    match leaves {
        [] => Tree::empty_root(),
        [leaf] => leaf.hash(),
        _ => {
            let (left, right) = leaves.split_at(split(leaves.len() as u64) as usize);
            parent(leaves_root(left), leaves_root(right))
        }
    }
}

fn parent(left: Hash, right: Hash) -> Hash {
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

pub(super) fn verify_inclusion(
    at: Lsn,
    leaf: Hash,
    size: u64,
    expected: Hash,
    path: &[Hash],
) -> Result<(), ProofError> {
    if at.0 == 0 || at.0 > size {
        return Err(ProofError::Position);
    }
    let mut path = path.iter().copied();
    let root = inclusion_root(&mut path, at.0 - 1, size, leaf)?;
    if root != expected || path.next().is_some() {
        return Err(ProofError::Path);
    }
    Ok(())
}

fn inclusion_root(
    path: &mut impl Iterator<Item = Hash>,
    index: u64,
    size: u64,
    leaf: Hash,
) -> Result<Hash, ProofError> {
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

pub(super) fn verify_consistency(
    earlier_size: u64,
    later_size: u64,
    earlier: Hash,
    later: Hash,
    path: &[Hash],
) -> Result<(), ProofError> {
    if earlier_size > later_size {
        return Err(ProofError::Position);
    }
    if earlier_size == 0 {
        return if earlier == Tree::empty_root() && path.is_empty() {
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
    path: &mut impl Iterator<Item = Hash>,
    earlier: u64,
    size: u64,
    known: Option<Hash>,
) -> Result<(Hash, Hash), ProofError> {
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
