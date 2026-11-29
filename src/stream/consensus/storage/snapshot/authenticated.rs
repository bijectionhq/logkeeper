//! A stream's authenticated tree in snapshot storage.
//!
//! Each complete subtree is an object named by its position and root: a
//! page holds its leaves, an inner subtree its children's roots and keys.
//! A snapshot names one frontier object, holding the frontier's roots and
//! keys and the partial tail, so opening a snapshot reads that object alone
//! and a subtree is read only when a proof needs it. The selected snapshot's
//! reach keeps every subtree within its size, so no handle per subtree is
//! held.

use std::{any::Any, io, sync::Arc};

use futures::{StreamExt, TryStreamExt, future::BoxFuture};
use crate::stream::consensus::legacy::StreamId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::invalid;
use crate::stream::consensus::{
    authenticated::{
        FANOUT, Hash, Leaf, Node, PAGE, Position, StoredNode, Subtree, Tree, Unstored,
        inner_root, leaves_root, span,
    },
    decode, encode,
    storage::objects::{Key, Object, Objects, Reach, tree_id},
};

/// A page of leaves or an inner subtree's children, with headroom.
pub(in crate::stream::consensus::storage) const MAX_NODE_BYTES: u64 = 48 * 1024;
/// Every height's frontier references and a tail page, with headroom.
pub(in crate::stream::consensus::storage) const MAX_FRONTIER_BYTES: u64 = 256 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct ChildRef {
    root: Hash,
    key: Key,
}

#[derive(Serialize, Deserialize)]
enum StoredBody {
    Leaves(Vec<Leaf>),
    Children(Vec<ChildRef>),
}

/// Frontier references by height, then the leaves after the last page.
/// A frontier object holds one, and so does a transferred image.
#[derive(Serialize, Deserialize)]
pub(super) struct Frontier {
    levels: Vec<Vec<ChildRef>>,
    tail: Vec<Leaf>,
}

/// What a selected snapshot holds of its tree: the frontier object, if the
/// frontier is not in the snapshot file itself, and the reach that keeps
/// the subtrees it names.
pub(super) struct Stored {
    _frontier: Option<Arc<Object>>,
    _reach: Reach,
}

/// Where a receiver reads the subtrees a transferred image names and it
/// lacks: the keeper that sent the image.
pub(in crate::stream::consensus) trait SubtreeSource: Send + Sync {
    fn subtree(&self, key: Key) -> BoxFuture<'static, io::Result<Vec<u8>>>;
}

// Subtree reads a transfer keeps in flight.
const FETCHES: usize = 16;

struct SnapshotNode {
    objects: Objects,
    position: Position,
    root: Hash,
    key: Key,
    // Frontier subtrees stay pinned; their descendants are pinned while read.
    pinned: Option<Arc<Object>>,
}

impl std::fmt::Debug for SnapshotNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotNode")
            .field("position", &self.position)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl StoredNode for SnapshotNode {
    fn load(&self) -> io::Result<Node> {
        let object = match &self.pinned {
            Some(object) => object.clone(),
            None => self.objects.pin(self.key)?,
        };
        decode_node(
            &self.objects,
            &object.read()?,
            self.key.scope,
            self.position,
            self.root,
        )
    }
}

fn reference(scope: StreamId, position: Position, child: ChildRef) -> io::Result<ChildRef> {
    if child.key.scope != scope
        || child.key.len > MAX_NODE_BYTES
        || Some(child.key.id) != tree_id(position.height, position.index, &child.root)
    {
        return Err(invalid("invalid authenticated subtree reference"));
    }
    Ok(child)
}

fn stored(objects: &Objects, position: Position, child: ChildRef, pinned: Option<Arc<Object>>) -> Subtree {
    Subtree::stored(
        child.root,
        Arc::new(SnapshotNode {
            objects: objects.clone(),
            position,
            root: child.root,
            key: child.key,
            pinned,
        }),
    )
}

fn decode_body(bytes: &[u8], scope: StreamId, position: Position, root: Hash) -> io::Result<StoredBody> {
    let body: StoredBody = decode(bytes)?;
    let valid = match &body {
        StoredBody::Leaves(leaves) => {
            position.height == 0
                && leaves.len() == PAGE
                && leaves.iter().enumerate().all(|(offset, leaf)| {
                    leaf.valid()
                        && leaf.stream == scope
                        && leaf.at.0 == position.start() + offset as u64 + 1
                })
                && leaves_root(leaves) == root
        }
        StoredBody::Children(children) => {
            position.height > 0
                && children.len() == FANOUT
                && children.iter().enumerate().all(|(offset, child)| {
                    reference(scope, child_position(position, offset), *child).is_ok()
                })
                && inner_root(&children.iter().map(|child| child.root).collect::<Vec<_>>()) == root
        }
    };
    if !valid {
        return Err(invalid("invalid authenticated subtree"));
    }
    Ok(body)
}

fn child_position(position: Position, offset: usize) -> Position {
    Position {
        height: position.height - 1,
        index: position.index * FANOUT as u64 + offset as u64,
    }
}

fn decode_node(
    objects: &Objects,
    bytes: &[u8],
    scope: StreamId,
    position: Position,
    root: Hash,
) -> io::Result<Node> {
    Ok(match decode_body(bytes, scope, position, root)? {
        StoredBody::Leaves(leaves) => Node::Leaves(leaves.into()),
        StoredBody::Children(children) => Node::Children(
            children
                .into_iter()
                .enumerate()
                .map(|(offset, child)| stored(objects, child_position(position, offset), child, None))
                .collect(),
        ),
    })
}

fn child_ref(subtree: &Subtree) -> io::Result<ChildRef> {
    let node = subtree
        .stored_node()
        .and_then(|node| (node.as_ref() as &dyn Any).downcast_ref::<SnapshotNode>())
        .ok_or_else(|| invalid("authenticated subtree is not in snapshot storage"))?;
    Ok(ChildRef {
        root: subtree.root(),
        key: node.key,
    })
}

/// The bytes storing `tree` may take: every subtree no snapshot stored yet,
/// and a frontier object.
pub(super) fn reservation(tree: &Tree) -> u64 {
    (tree.unstored() as u64)
        .saturating_mul(MAX_NODE_BYTES)
        .saturating_add(MAX_FRONTIER_BYTES)
}

/// Stores every subtree of `tree` no snapshot stored yet, then its
/// frontier, leaving `tree` with stored handles.
pub(super) fn store(objects: &Objects, scope: StreamId, tree: &mut Tree) -> io::Result<(Key, Stored)> {
    let reach = objects.reach(scope, tree.size());
    tree.store_with(|position, root, unstored| {
        let body = match unstored {
            Unstored::Leaves(leaves) => StoredBody::Leaves(leaves.to_vec()),
            Unstored::Children(children) => StoredBody::Children(
                children.iter().map(child_ref).collect::<io::Result<_>>()?,
            ),
        };
        let bytes = encode(&body)?;
        if bytes.len() as u64 > MAX_NODE_BYTES {
            return Err(invalid("authenticated subtree exceeds its bound"));
        }
        let id = tree_id(position.height, position.index, &root)
            .ok_or_else(|| invalid("authenticated tree exceeds its addressable size"))?;
        let object = objects.put_tree(scope, id, &bytes)?;
        let key = object
            .key()
            .ok_or_else(|| invalid("authenticated subtree is not a standalone object"))?;
        Ok(Arc::new(SnapshotNode {
            objects: objects.clone(),
            position,
            root,
            key,
            pinned: Some(object),
        }) as Arc<dyn StoredNode>)
    })?;
    let bytes = encode(&frontier(tree)?)?;
    if bytes.len() as u64 > MAX_FRONTIER_BYTES {
        return Err(invalid("authenticated frontier exceeds its bound"));
    }
    let frontier = objects.put(scope, &bytes)?;
    let key = frontier
        .key()
        .ok_or_else(|| invalid("authenticated frontier is not a standalone object"))?;
    Ok((
        key,
        Stored {
            _frontier: Some(frontier),
            _reach: reach,
        },
    ))
}

/// The frontier of `tree`, whose frontier subtrees are all stored.
pub(super) fn frontier(tree: &Tree) -> io::Result<Frontier> {
    let mut levels = Vec::<Vec<ChildRef>>::new();
    for (position, subtree) in tree.frontier() {
        if levels.len() <= position.height {
            levels.resize_with(position.height + 1, Vec::new);
        }
        levels[position.height].push(child_ref(subtree)?);
    }
    Ok(Frontier {
        levels,
        tail: tree.tail().to_vec(),
    })
}

fn validate_frontier_key(key: Key, scope: StreamId) -> io::Result<()> {
    if key.scope != scope || key.len > MAX_FRONTIER_BYTES {
        return Err(invalid("invalid authenticated frontier reference"));
    }
    Ok(())
}

fn decode_frontier(bytes: &[u8], scope: StreamId) -> io::Result<Vec<(Position, ChildRef)>> {
    frontier_references(&decode(bytes)?, scope)
}

fn frontier_references(frontier: &Frontier, scope: StreamId) -> io::Result<Vec<(Position, ChildRef)>> {
    let mut start = 0u64;
    let mut references = Vec::new();
    for height in (0..frontier.levels.len()).rev() {
        let level = &frontier.levels[height];
        if height >= 7 || level.len() >= FANOUT {
            return Err(invalid("invalid authenticated frontier"));
        }
        let first = start / span(height);
        for (offset, child) in level.iter().enumerate() {
            let position = Position {
                height,
                index: first + offset as u64,
            };
            references.push((position, reference(scope, position, *child)?));
        }
        start += level.len() as u64 * span(height);
    }
    Ok(references)
}

/// Opens the tree a snapshot's frontier object `key` names, reading no
/// subtree.
pub(super) fn open(objects: &Objects, scope: StreamId, key: Key) -> io::Result<(Tree, Stored)> {
    validate_frontier_key(key, scope)?;
    let object = objects.pin(key)?;
    let (tree, mut stored) = open_frontier(objects, scope, decode(&object.read()?)?)?;
    stored._frontier = Some(object);
    Ok((tree, stored))
}

/// Opens the tree `frontier` names, reading no subtree. A transferred
/// frontier's subtrees are fetched before the tree is read.
pub(super) fn open_frontier(objects: &Objects, scope: StreamId, frontier: Frontier) -> io::Result<(Tree, Stored)> {
    let references = frontier_references(&frontier, scope)?;
    let mut levels = Vec::<Vec<Subtree>>::new();
    for (position, child) in references {
        if levels.len() <= position.height {
            levels.resize_with(position.height + 1, Vec::new);
        }
        let pinned = objects.pin(child.key)?;
        levels[position.height].push(stored(objects, position, child, Some(pinned)));
    }
    let tree = Tree::from_frontier(scope, levels, frontier.tail)
        .map_err(|_| invalid("invalid authenticated snapshot tree"))?;
    let reach = objects.reach(scope, tree.size());
    Ok((
        tree,
        Stored {
            _frontier: None,
            _reach: reach,
        },
    ))
}

/// Fetches from `source` every subtree `tree` names that this keeper lacks,
/// storing children before their parent so that a stored inner subtree
/// always has its children. A subtree within `trusted`, the size of the
/// tree this keeper's selected snapshot reaches, is complete wherever it is
/// stored; one beyond it may be left from a transfer that failed, whose
/// children the reaper may have taken, so it is fetched again. Returns the
/// bytes fetched.
pub(super) async fn fetch(
    objects: &Objects,
    tree: &Tree,
    trusted: u64,
    source: Arc<dyn SubtreeSource>,
    admit: Arc<dyn Fn(u64) -> io::Result<()> + Send + Sync>,
) -> io::Result<u64> {
    let Some(scope) = tree.stream() else {
        return Ok(0);
    };
    let fetches = Arc::new(tokio::sync::Semaphore::new(FETCHES));
    let fetch = Fetch {
        objects: objects.clone(),
        scope,
        trusted,
        source,
        fetches,
        admit,
    };
    let mut fetched = 0;
    for (position, subtree) in tree.frontier() {
        fetched += fetch.subtree(position, child_ref(subtree)?).await?;
    }
    Ok(fetched)
}

struct Fetch {
    objects: Objects,
    scope: StreamId,
    trusted: u64,
    source: Arc<dyn SubtreeSource>,
    fetches: Arc<tokio::sync::Semaphore>,
    // Books disk space for a subtree before it is written.
    admit: Arc<dyn Fn(u64) -> io::Result<()> + Send + Sync>,
}

impl Fetch {
    fn subtree(&self, position: Position, child: ChildRef) -> BoxFuture<'_, io::Result<u64>> {
        Box::pin(async move {
            let objects = self.objects.clone();
            let present = tokio::task::spawn_blocking(move || objects.has(child.key))
                .await
                .map_err(io::Error::other)?;
            if present && position.end() <= self.trusted {
                return Ok(0);
            }
            let bytes = {
                let _permit = self.fetches.acquire().await.map_err(io::Error::other)?;
                self.source.subtree(child.key).await?
            };
            if bytes.len() as u64 != child.key.len
                || <[u8; 32]>::from(Sha256::digest(&bytes)) != child.key.digest
            {
                return Err(invalid("fetched authenticated subtree differs from its reference"));
            }
            let mut fetched = bytes.len() as u64;
            if let StoredBody::Children(children) = decode_body(&bytes, self.scope, position, child.root)? {
                fetched += futures::stream::iter(children.into_iter().enumerate())
                    .map(|(offset, grandchild)| self.subtree(child_position(position, offset), grandchild))
                    .buffer_unordered(FETCHES)
                    .try_fold(0, |total, bytes| async move { Ok(total + bytes) })
                    .await?;
            }
            (self.admit)(child.key.len)?;
            let objects = self.objects.clone();
            let scope = self.scope;
            let stored = tokio::task::spawn_blocking(move || objects.put_tree(scope, child.key.id, &bytes))
                .await
                .map_err(io::Error::other)??;
            if stored.key() != Some(child.key) {
                return Err(invalid("stored authenticated subtree differs from its reference"));
            }
            Ok(fetched)
        })
    }
}

/// One object the scrubber checks in a snapshot's tree.
pub(in crate::stream::consensus::storage) struct Check(Checked);

enum Checked {
    Frontier(Key),
    Subtree(Position, ChildRef),
}

impl Check {
    pub fn frontier(key: Key, scope: StreamId) -> io::Result<Self> {
        validate_frontier_key(key, scope)?;
        Ok(Self(Checked::Frontier(key)))
    }

    pub fn key(&self) -> Key {
        match &self.0 {
            Checked::Frontier(key) => *key,
            Checked::Subtree(_, child) => child.key,
        }
    }

    /// Validates the object's bytes, returning the objects it names.
    pub fn scrub(&self, bytes: &[u8], scope: StreamId) -> io::Result<Vec<Check>> {
        match &self.0 {
            Checked::Frontier(_) => Ok(decode_frontier(bytes, scope)?
                .into_iter()
                .map(|(position, child)| Self(Checked::Subtree(position, child)))
                .collect()),
            Checked::Subtree(position, child) => {
                match decode_body(bytes, scope, *position, child.root)? {
                    StoredBody::Leaves(_) => Ok(Vec::new()),
                    StoredBody::Children(children) => Ok(children
                        .into_iter()
                        .enumerate()
                        .map(|(offset, child)| Self(Checked::Subtree(child_position(*position, offset), child)))
                        .collect()),
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) fn frontier_page_key(tree: &Tree) -> io::Result<(Position, Key)> {
    let (position, subtree) = tree
        .frontier()
        .find(|(position, _)| position.height == 0)
        .ok_or_else(|| invalid("no frontier page"))?;
    Ok((position, child_ref(subtree)?.key))
}
