use std::{any::Any, fmt, io, sync::Arc};

use crate::stream::consensus::legacy::{Lsn, StreamId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use super::{Hash, Leaf, ProofError};

/// Leaves per page, the height-zero subtree.
pub const PAGE: usize = 256;
/// Children of every inner subtree.
pub const FANOUT: usize = 256;
/// A height-6 subtree spans 2^56 leaves, more than any position reaches.
const MAX_HEIGHT: usize = 7;

/// The leaves a complete subtree of `height` spans.
pub fn span(height: usize) -> u64 {
    1 << (8 * (height + 1))
}

/// A complete subtree whose contents live in storage rather than memory.
pub trait StoredNode: fmt::Debug + Send + Sync + Any {
    fn load(&self) -> io::Result<Node>;
}

/// The contents of a complete subtree: a page's leaves, or the roots and
/// bodies of an inner subtree's children.
#[derive(Clone, Debug)]
pub enum Node {
    Leaves(Arc<[Leaf]>),
    Children(Arc<[Subtree]>),
}

/// A complete, aligned subtree and its Merkle root.
#[derive(Clone, Debug)]
pub struct Subtree {
    root: Hash,
    body: Body,
}

#[derive(Clone, Debug)]
enum Body {
    Resident(Node),
    Stored(Arc<dyn StoredNode>),
}

impl Subtree {
    pub fn stored(root: Hash, node: Arc<dyn StoredNode>) -> Self {
        Self {
            root,
            body: Body::Stored(node),
        }
    }

    pub fn root(&self) -> Hash {
        self.root
    }

    pub fn stored_node(&self) -> Option<&Arc<dyn StoredNode>> {
        match &self.body {
            Body::Stored(node) => Some(node),
            Body::Resident(_) => None,
        }
    }

    fn load(&self, height: usize) -> io::Result<Node> {
        let node = match &self.body {
            Body::Resident(node) => return Ok(node.clone()),
            Body::Stored(node) => node.load()?,
        };
        let complete = match (&node, height) {
            (Node::Leaves(leaves), 0) => leaves.len() == PAGE,
            (Node::Children(children), 1..) => children.len() == FANOUT,
            _ => false,
        };
        if !complete {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "stored authenticated subtree has the wrong shape",
            ));
        }
        Ok(node)
    }

    fn resident_leaves(&self) -> u64 {
        match &self.body {
            Body::Stored(_) => 0,
            Body::Resident(Node::Leaves(leaves)) => leaves.len() as u64,
            Body::Resident(Node::Children(children)) => {
                children.iter().map(Self::resident_leaves).sum()
            }
        }
    }

    fn unstored(&self) -> usize {
        match &self.body {
            Body::Stored(_) => 0,
            Body::Resident(Node::Leaves(_)) => 1,
            Body::Resident(Node::Children(children)) => {
                1 + children.iter().map(Self::unstored).sum::<usize>()
            }
        }
    }
}

/// The position of a complete subtree: its height, and its index among the
/// subtrees of that height.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub height: usize,
    pub index: u64,
}

impl Position {
    pub fn start(self) -> u64 {
        self.index * span(self.height)
    }

    pub fn end(self) -> u64 {
        (self.index + 1) * span(self.height)
    }
}

/// A complete subtree being stored: its leaves, or its children, which are
/// all stored already.
pub enum Unstored<'a> {
    Leaves(&'a [Leaf]),
    Children(&'a [Subtree]),
}

/// A tree read that needed a stored subtree and could not load it, or asked
/// for something the tree does not hold.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Proof(#[from] ProofError),
    #[error("authenticated subtree is unreadable: {0}")]
    Page(#[from] io::Error),
}

/// Append-only Merkle tree indexed by one-based journal positions.
///
/// The tree is a 256-ary tree of complete subtrees, whose Merkle roots are
/// the roots of the binary tree over the same leaves. Memory holds the
/// frontier: for each height, the complete subtrees after every higher one
/// (fewer than 256), and the partial tail page. A subtree that a snapshot
/// stored keeps only its root and a handle; one appended since stays
/// resident. The current root reads only the frontier, and a proof loads
/// the subtrees on the paths to its positions.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    stream: Option<StreamId>,
    frontier: Arc<Vec<Vec<Subtree>>>,
    tail: Vec<Leaf>,
}

// Equal frontier roots and tails are equal leaves, whichever subtrees are
// stored.
impl PartialEq for Tree {
    fn eq(&self, other: &Self) -> bool {
        let height = self.frontier.len().max(other.frontier.len());
        self.stream == other.stream
            && self.tail == other.tail
            && (0..height).all(|height| {
                self.level(height)
                    .iter()
                    .map(Subtree::root)
                    .eq(other.level(height).iter().map(Subtree::root))
            })
    }
}

impl Eq for Tree {}

impl Tree {
    /// A tree from a stored frontier. Stored roots are trusted: the caller
    /// read them from storage it verified.
    pub fn from_frontier(
        stream: StreamId,
        frontier: Vec<Vec<Subtree>>,
        tail: Vec<Leaf>,
    ) -> Result<Self, ProofError> {
        if frontier.len() > MAX_HEIGHT
            || frontier.iter().any(|level| level.len() >= FANOUT)
            || tail.len() >= PAGE
        {
            return Err(ProofError::Position);
        }
        let mut tree = Self {
            stream: None,
            frontier: Arc::new(frontier),
            tail: Vec::new(),
        };
        if tree.size() > 0 {
            tree.stream = Some(stream);
        }
        let start = tree.size();
        for (offset, leaf) in tail.iter().enumerate() {
            Self::check_append(leaf, start + offset as u64 + 1, Some(stream))?;
        }
        if !tail.is_empty() {
            tree.stream = Some(stream);
        }
        tree.tail = tail;
        Ok(tree)
    }

    fn level(&self, height: usize) -> &[Subtree] {
        self.frontier.get(height).map_or(&[], Vec::as_slice)
    }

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
        let mut subtree = Subtree {
            root: leaves_root(&leaves),
            body: Body::Resident(Node::Leaves(leaves)),
        };
        let frontier = Arc::make_mut(&mut self.frontier);
        let mut height = 0;
        loop {
            if height == frontier.len() {
                frontier.push(Vec::new());
            }
            frontier[height].push(subtree);
            if frontier[height].len() < FANOUT {
                return;
            }
            let children: Arc<[Subtree]> = std::mem::take(&mut frontier[height]).into();
            subtree = Subtree {
                root: children_root(&children),
                body: Body::Resident(Node::Children(children)),
            };
            height += 1;
        }
    }

    /// The frontier's subtrees with their positions, highest first.
    pub fn frontier(&self) -> impl Iterator<Item = (Position, &Subtree)> + '_ {
        let mut start = 0;
        (0..self.frontier.len()).rev().flat_map(move |height| {
            let first = start / span(height);
            start += self.frontier[height].len() as u64 * span(height);
            self.frontier[height]
                .iter()
                .enumerate()
                .map(move |(offset, subtree)| {
                    (
                        Position {
                            height,
                            index: first + offset as u64,
                        },
                        subtree,
                    )
                })
        })
    }

    /// The leaves after the last complete page.
    pub fn tail(&self) -> &[Leaf] {
        &self.tail
    }

    /// The leaves held in memory: the tail and every page no snapshot has
    /// stored yet.
    pub fn resident_leaves(&self) -> u64 {
        self.frontier
            .iter()
            .flatten()
            .map(Subtree::resident_leaves)
            .sum::<u64>()
            + self.tail.len() as u64
    }

    /// The complete subtrees no snapshot has stored yet.
    pub fn unstored(&self) -> usize {
        self.frontier.iter().flatten().map(Subtree::unstored).sum()
    }

    /// Stores every resident complete subtree, children before parents, so
    /// that the frontier keeps only roots and stored handles.
    pub fn store_with(
        &mut self,
        mut write: impl FnMut(Position, Hash, Unstored<'_>) -> io::Result<Arc<dyn StoredNode>>,
    ) -> io::Result<()> {
        let positions: Vec<_> = self.frontier().map(|(position, _)| position).collect();
        let frontier = Arc::make_mut(&mut self.frontier);
        let mut entries = frontier.iter_mut().rev().flatten();
        for position in positions {
            store_subtree(entries.next().unwrap(), position, &mut write)?;
        }
        Ok(())
    }

    /// Takes the stored handles of `built`, a tree a snapshot stored, for
    /// each subtree of this tree with the same position and root. A subtree
    /// that differs stays as it is.
    pub fn adopt(&mut self, built: &Tree) {
        for (position, subtree) in built.frontier() {
            if let Some(node) = subtree.stored_node() {
                self.store_at(position, subtree.root, node.clone());
            }
        }
    }

    fn store_at(&mut self, position: Position, root: Hash, node: Arc<dyn StoredNode>) {
        let offset = position.start();
        let mut start = 0;
        let frontier = Arc::make_mut(&mut self.frontier);
        for height in (position.height..frontier.len()).rev() {
            let len = frontier[height].len() as u64 * span(height);
            if offset < start + len {
                let entry = &mut frontier[height][((offset - start) / span(height)) as usize];
                let entry_start = offset - (offset - start) % span(height);
                store_in(entry, height, entry_start, position, root, node);
                return;
            }
            start += len;
        }
    }

    /// Every leaf in position order.
    pub fn leaves(&self) -> Leaves<'_> {
        Leaves {
            reader: Reader::new(self),
            next: 0,
            page: None,
            failed: false,
        }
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
        self.complete() + self.tail.len() as u64
    }

    fn complete(&self) -> u64 {
        self.frontier
            .iter()
            .enumerate()
            .map(|(height, level)| level.len() as u64 * span(height))
            .sum()
    }

    pub fn empty_root() -> Hash {
        Sha256::digest([]).into()
    }

    /// The current root, from the frontier alone.
    pub fn root(&self) -> Hash {
        Reader::new(self)
            .root_range(0, self.size())
            .expect("the current root reads only the frontier")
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

fn store_subtree(
    subtree: &mut Subtree,
    position: Position,
    write: &mut impl FnMut(Position, Hash, Unstored<'_>) -> io::Result<Arc<dyn StoredNode>>,
) -> io::Result<()> {
    let node = match &subtree.body {
        Body::Stored(_) => return Ok(()),
        Body::Resident(Node::Leaves(leaves)) => {
            write(position, subtree.root, Unstored::Leaves(leaves))?
        }
        Body::Resident(Node::Children(children)) => {
            let mut children = children.to_vec();
            for (offset, child) in children.iter_mut().enumerate() {
                let index = position.index * FANOUT as u64 + offset as u64;
                store_subtree(
                    child,
                    Position {
                        height: position.height - 1,
                        index,
                    },
                    write,
                )?;
            }
            write(position, subtree.root, Unstored::Children(&children))?
        }
    };
    subtree.body = Body::Stored(node);
    Ok(())
}

fn store_in(
    subtree: &mut Subtree,
    height: usize,
    start: u64,
    position: Position,
    root: Hash,
    node: Arc<dyn StoredNode>,
) {
    if height == position.height {
        if subtree.root == root {
            subtree.body = Body::Stored(node);
        }
        return;
    }
    let Body::Resident(Node::Children(children)) = &subtree.body else {
        return;
    };
    let mut children = children.to_vec();
    let child = ((position.start() - start) / span(height - 1)) as usize;
    store_in(
        &mut children[child],
        height - 1,
        start + child as u64 * span(height - 1),
        position,
        root,
        node,
    );
    subtree.body = Body::Resident(Node::Children(children.into()));
}

/// Every leaf in position order, loading each stored page once.
pub struct Leaves<'a> {
    reader: Reader<'a>,
    next: u64,
    page: Option<(u64, Arc<[Leaf]>)>,
    failed: bool,
}

impl Iterator for Leaves<'_> {
    type Item = io::Result<Leaf>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.next >= self.reader.tree.size() {
            return None;
        }
        let page = self.next / PAGE as u64;
        if self.page.as_ref().is_none_or(|(loaded, _)| *loaded != page) {
            match self.reader.page(page) {
                Ok(leaves) => self.page = Some((page, leaves)),
                Err(error) => {
                    self.failed = true;
                    return Some(Err(error));
                }
            }
        }
        let leaf = self.page.as_ref().unwrap().1[(self.next % PAGE as u64) as usize];
        self.next += 1;
        Some(Ok(leaf))
    }
}

// Subtrees a reader keeps per height: a proof's paths to its positions
// cross at most a few subtrees of each height.
const LOADED_PER_HEIGHT: usize = 4;

/// One read of a tree, keeping the subtrees it loaded most recently.
struct Reader<'a> {
    tree: &'a Tree,
    loaded: Vec<Vec<(u64, Node)>>,
}

impl<'a> Reader<'a> {
    fn new(tree: &'a Tree) -> Self {
        Self {
            tree,
            loaded: Vec::new(),
        }
    }

    fn load(&mut self, position: Position, subtree: &Subtree) -> io::Result<Node> {
        if self.loaded.len() <= position.height {
            self.loaded.resize_with(position.height + 1, Vec::new);
        }
        let loaded = &mut self.loaded[position.height];
        if let Some((_, node)) = loaded.iter().find(|(index, _)| *index == position.index) {
            return Ok(node.clone());
        }
        let node = subtree.load(position.height)?;
        if loaded.len() == LOADED_PER_HEIGHT {
            loaded.remove(0);
        }
        loaded.push((position.index, node.clone()));
        Ok(node)
    }

    /// The complete subtree at `position`, if the tree holds one.
    fn locate(&mut self, position: Position) -> io::Result<Option<Subtree>> {
        let tree = self.tree;
        let offset = position.start();
        let mut start = 0;
        for height in (position.height..tree.frontier.len()).rev() {
            let len = tree.frontier[height].len() as u64 * span(height);
            if offset >= start + len {
                start += len;
                continue;
            }
            let index = (offset - start) / span(height);
            let mut subtree = tree.frontier[height][index as usize].clone();
            let mut at = Position {
                height,
                index: start / span(height) + index,
            };
            while at.height > position.height {
                let Node::Children(children) = self.load(at, &subtree)? else {
                    unreachable!("an inner subtree loads its children");
                };
                let child = (offset - at.start()) / span(at.height - 1);
                subtree = children[child as usize].clone();
                at = Position {
                    height: at.height - 1,
                    index: at.index * FANOUT as u64 + child,
                };
            }
            return Ok(Some(subtree));
        }
        Ok(None)
    }

    /// The roots of the children of the inner subtree at `position`: a
    /// complete one, or the partial one whose children are a frontier level.
    fn children_roots(&mut self, position: Position) -> io::Result<Vec<Hash>> {
        if let Some(subtree) = self.locate(position)? {
            let Node::Children(children) = self.load(position, &subtree)? else {
                unreachable!("an inner subtree loads its children");
            };
            return Ok(children.iter().map(Subtree::root).collect());
        }
        Ok(self
            .tree
            .level(position.height - 1)
            .iter()
            .map(Subtree::root)
            .collect())
    }

    fn page(&mut self, page: u64) -> io::Result<Arc<[Leaf]>> {
        let position = Position {
            height: 0,
            index: page,
        };
        if position.end() > self.tree.complete() {
            return Ok(self.tree.tail.as_slice().into());
        }
        let subtree = self
            .locate(position)?
            .expect("a complete page lies in the frontier");
        let Node::Leaves(leaves) = self.load(position, &subtree)? else {
            unreachable!("a page loads its leaves");
        };
        Ok(leaves)
    }

    fn leaf_range(&mut self, start: u64, end: u64) -> io::Result<Vec<Leaf>> {
        let page = PAGE as u64;
        let mut leaves = Vec::with_capacity(end.saturating_sub(start) as usize);
        let mut index = start;
        while index < end {
            let loaded = self.page(index / page)?;
            let base = index / page * page;
            let from = (index - base) as usize;
            let to = ((end - base).min(page) as usize).min(loaded.len());
            leaves.extend_from_slice(&loaded[from..to]);
            index = base + page;
        }
        Ok(leaves)
    }

    // An aligned power-of-two run of at least a page: a complete subtree,
    // or a run of children of one inner subtree.
    fn aligned_root(&mut self, start: u64, size: u64) -> io::Result<Hash> {
        let bits = size.trailing_zeros() as usize;
        if bits % 8 == 0 {
            let position = Position {
                height: bits / 8 - 1,
                index: start / size,
            };
            return Ok(self
                .locate(position)?
                .expect("a run inside the tree is a complete subtree")
                .root);
        }
        let height = bits / 8;
        let position = Position {
            height,
            index: start / span(height),
        };
        let child = (start % span(height) / span(height - 1)) as usize;
        let count = (size / span(height - 1)) as usize;
        let roots = self.children_roots(position)?;
        Ok(balanced(&roots[child..child + count]))
    }

    fn root_range(&mut self, start: u64, size: u64) -> io::Result<Hash> {
        if size == 0 {
            return Ok(Tree::empty_root());
        }
        let page = PAGE as u64;
        if size.is_power_of_two() && size >= page && start % size == 0 {
            return self.aligned_root(start, size);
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

/// The root of a complete inner subtree from its children's roots.
pub fn inner_root(roots: &[Hash]) -> Hash {
    balanced(roots)
}

fn children_root(children: &[Subtree]) -> Hash {
    balanced(&children.iter().map(Subtree::root).collect::<Vec<_>>())
}

// The root over a power-of-two run of aligned subtree roots.
fn balanced(roots: &[Hash]) -> Hash {
    match roots {
        [root] => *root,
        _ => {
            let (left, right) = roots.split_at(roots.len() / 2);
            parent(balanced(left), balanced(right))
        }
    }
}

/// The Merkle root of a contiguous run of leaves.
pub fn leaves_root(leaves: &[Leaf]) -> Hash {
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
