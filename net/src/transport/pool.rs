//! Connection selection and lifetime for a node's per-keeper pools.
//!
//! A session serves calls only while the keeper that answered it is
//! authenticated ([`PeerExpiry`], SPEC §7.4) and only under the node's
//! current certificate generation.

use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

use bytes::Bytes;
use h2::client::SendRequest;
use logkeeper_contract::KeeperId;
use parking_lot::Mutex;

use super::budget::STREAM_BYTES;
use super::peer::PeerExpiry;

/// Use one socket below this load. A second socket separates busy
/// connection windows under load and idles out when demand falls.
const SECOND_SOCKET_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct Pools(Mutex<HashMap<KeeperId, Arc<KeeperPool>>>);

#[derive(Default)]
pub(super) struct KeeperPool {
    pub(super) opening: tokio::sync::Mutex<()>,
    sessions: Mutex<Vec<Arc<Session>>>,
}

pub(super) struct PoolRef {
    keeper: KeeperId,
    pools: Arc<Pools>,
    // Drop the reference while holding the map lock so that the last
    // outstanding call or connection driver always removes the entry.
    entry: Option<Arc<KeeperPool>>,
}

pub(super) struct Session {
    generation: u64,
    keeper: PeerExpiry,
    pub(super) sender: SendRequest<Bytes>,
    load: AtomicUsize,
}

pub(super) struct Lease {
    pub(super) session: Arc<Session>,
    bytes: usize,
}

impl Pools {
    pub(super) fn get(self: &Arc<Self>, keeper: KeeperId) -> PoolRef {
        let entry = self.0.lock().entry(keeper).or_default().clone();
        PoolRef {
            keeper,
            pools: Arc::clone(self),
            entry: Some(entry),
        }
    }
}

impl std::ops::Deref for PoolRef {
    type Target = KeeperPool;

    fn deref(&self) -> &KeeperPool {
        self.entry.as_ref().expect("pool reference is live")
    }
}

impl Drop for PoolRef {
    fn drop(&mut self) {
        let mut pools = self.pools.0.lock();
        let entry = self.entry.take().expect("pool reference is live");
        if Arc::strong_count(&entry) == 2 {
            pools.remove(&self.keeper);
        }
        drop(entry);
    }
}

impl KeeperPool {
    /// Select a socket by current load among those of `generation` whose
    /// keeper is authenticated at `now_ms`. The flag asks for a second socket
    /// if the dial gate is available. The lease is the fallback during a dial.
    pub(super) fn select(&self, generation: u64, now_ms: u64, bytes: usize) -> Option<(Lease, bool)> {
        let sessions = self.sessions.lock();
        let mut current = sessions.iter().filter(|session| session.serves(generation, now_ms));
        let first = current.next()?;
        let first_load = first.load.load(Relaxed);
        let overloaded = first_load >= SECOND_SOCKET_BYTES;
        let (chosen, expand) = match current.next() {
            Some(second) if overloaded && second.load.load(Relaxed) < first_load => (second, false),
            Some(_) => (first, false),
            None => (first, overloaded),
        };
        Some((Lease::new(chosen, bytes), expand))
    }

    pub(super) fn install(
        &self,
        generation: u64,
        keeper: PeerExpiry,
        sender: SendRequest<Bytes>,
        now_ms: u64,
        bytes: usize,
    ) -> Lease {
        let session = Arc::new(Session {
            generation,
            keeper,
            sender,
            load: AtomicUsize::new(0),
        });
        let mut sessions = self.sessions.lock();
        sessions.retain(|session| session.serves(generation, now_ms));
        debug_assert!(sessions.len() < 2);
        let lease = Lease::new(&session, bytes);
        sessions.push(session);
        lease
    }

    pub(super) fn remove(&self, session: &Weak<Session>) {
        self.sessions
            .lock()
            .retain(|candidate| Arc::as_ptr(candidate) != session.as_ptr());
    }
}

impl Session {
    fn serves(&self, generation: u64, now_ms: u64) -> bool {
        self.generation == generation && self.keeper.contains(now_ms)
    }
}

impl Lease {
    fn new(session: &Arc<Session>, bytes: usize) -> Self {
        let bytes = bytes.max(STREAM_BYTES);
        session.load.fetch_add(bytes, Relaxed);
        Self {
            session: Arc::clone(session),
            bytes,
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.session.load.fetch_sub(self.bytes, Relaxed);
    }
}
