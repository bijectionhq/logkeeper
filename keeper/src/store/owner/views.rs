//! The locally applied membership and routing for authenticated owner requests.

use std::{collections::{BTreeMap, HashMap}, sync::Arc};

use logkeeper_contract::{AdvanceRouting, AdvanceStream, FeedKey, FeedKeyRange, KeeperId, OwnerRoute, RangeTransition, Scope, SourceIncarnation};
use logkeeper_proto::ViewSnapshot;
use parking_lot::RwLock;

pub(super) const GRACE_US: i64 = 60_000_000;

struct Routes {
    epoch: u64,
    members: Arc<[SourceIncarnation]>,
    owners: HashMap<AdvanceStream, Vec<KeeperId>>,
    active: BTreeMap<FeedKey, AdvanceStream>,
    opening: HashMap<AdvanceStream, Arc<RangeTransition>>,
    closing: HashMap<AdvanceStream, Arc<RangeTransition>>,
    transitions: BTreeMap<u64, Arc<RangeTransition>>,
    closure_members: BTreeMap<u64, usize>,
}

struct PoolViews {
    current: Routes,
    recent: BTreeMap<u64, (i64, Routes)>,
    grace: BTreeMap<(i64, u64), ()>,
}

#[derive(Default)]
pub(super) struct Views(RwLock<HashMap<Scope, PoolViews>>);

pub(super) struct Access {
    pub(super) members: Arc<[SourceIncarnation]>,
    pub(super) owners: Vec<KeeperId>,
    pub(super) opening: Option<Arc<RangeTransition>>,
    pub(super) closing: Option<Arc<RangeTransition>>,
    pub(super) closure_members: usize,
}

impl Views {
    pub(super) fn install(&self, scope: Scope, epoch: u64, view: &ViewSnapshot, now_us: i64) {
        let mut views = self.0.write();
        if epoch == 0 || views.get(&scope).is_some_and(|prior| prior.current.epoch >= epoch) { return; }
        let members: Vec<_> = view.members.iter().map(|member| member.keeper).collect();
        let mut owners: HashMap<_, _> = view.ranges.iter().map(|range| {
            let stream = AdvanceStream { scope: scope.clone(), range: range.bounds.clone(), birth: range.birth };
            let owners = stream.owners(&members);
            (stream, owners)
        }).collect();
        let active = owners.keys().map(|stream| (stream.range.start.clone(), stream.clone())).collect();
        let mut opening = HashMap::new();
        let mut closing = HashMap::new();
        let mut transitions = BTreeMap::new();
        for change in &view.transitions {
            let transition = Arc::new(change.scoped(&scope));
            for stream in &transition.predecessors {
                closing.insert(stream.clone(), transition.clone());
                owners.entry(stream.clone()).or_insert_with(|| stream.owners(&members));
            }
            for stream in &transition.successors {
                opening.insert(stream.clone(), transition.clone());
            }
            transitions.insert(change.view, transition);
        }
        let mut births: Vec<_> = view.members.iter().map(|member| member.incarnation >> 64).collect();
        births.sort_unstable();
        let closure_members = transitions.keys().map(|view| {
            (*view, births.partition_point(|birth| *birth <= u128::from(*view)))
        }).collect();
        let routes = Routes { epoch, members: Arc::from(view.members.as_slice()), owners, active, opening, closing, transitions, closure_members };
        match views.get_mut(&scope) {
            Some(held) => {
                let before = std::mem::replace(&mut held.current, routes);
                while held.grace.first_key_value().is_some_and(|((until, _), _)| *until <= now_us) {
                    let ((_, expired), ()) = held.grace.pop_first().expect("due view grace");
                    held.recent.remove(&expired);
                }
                let until = now_us.saturating_add(GRACE_US).max(held.grace.last_key_value().map_or(i64::MIN, |((at, _), _)| *at));
                held.grace.insert((until, before.epoch), ());
                held.recent.insert(before.epoch, (until, before));
            }
            None => { views.insert(scope, PoolViews { current: routes, recent: BTreeMap::new(), grace: BTreeMap::new() }); }
        }
    }

    pub(super) fn get(&self, stream: &AdvanceStream, epoch: u64, now_us: i64, old: bool) -> Option<Access> {
        let views = self.0.read();
        let held = views.get(&stream.scope)?;
        let routes = if epoch == held.current.epoch {
            &held.current
        } else if old {
            let (until, routes) = held.recent.get(&epoch)?;
            if now_us >= *until { return None; }
            routes
        } else {
            return None;
        };
        let closing = held.current.closing.get(stream).cloned();
        let owners = routes.owners.get(stream)?.clone();
        let closure_members = closing.as_ref().and_then(|change| routes.closure_members.get(&change.view)).copied().unwrap_or_default();
        Some(Access { members: routes.members.clone(), owners, opening: held.current.opening.get(stream).cloned(), closing, closure_members })
    }

    pub(super) fn routing(&self, scope: &Scope, interval: &FeedKeyRange, held: &[AdvanceStream]) -> Option<AdvanceRouting> {
        let views = self.0.read();
        let routes = &views.get(scope)?.current;
        let (first, _) = routes.active.range(..=interval.start.clone()).next_back()?;
        let mut out = Vec::new();
        for (_, stream) in routes.active.range(first.clone()..) {
            if interval.end.as_ref().is_some_and(|end| &stream.range.start >= end) { break; }
            let owners = routes.owners[stream].clone();
            if owners.is_empty() { return None; }
            out.push(OwnerRoute { stream: stream.clone(), owners, active: true });
        }
        let mut included = std::collections::HashSet::new();
        for stream in held {
            if routes.active.get(&stream.range.start) == Some(stream) || !included.insert(stream) { continue; }
            let owners = routes.owners.get(stream)?.clone();
            if owners.is_empty() { return None; }
            out.push(OwnerRoute { stream: stream.clone(), owners, active: false });
        }
        Some(AdvanceRouting { view: routes.epoch, routes: out })
    }

    pub(super) fn oldest_readable(&self, scope: &Scope, now_us: i64) -> Option<u64> {
        let views = self.0.read();
        let held = views.get(scope)?;
        let next = now_us.checked_add(1)?;
        Some(held.grace.range((next, 0)..).next().map_or(held.current.epoch, |((_, epoch), _)| *epoch))
    }

    pub(super) fn is_retiring(&self, stream: &AdvanceStream) -> bool {
        self.0.read().get(&stream.scope).is_some_and(|view| view.current.closing.contains_key(stream))
    }

    pub(super) fn transition(&self, scope: &Scope, epoch: u64) -> Option<Arc<RangeTransition>> {
        self.0.read().get(scope)?.current.transitions.get(&epoch).cloned()
    }
}
