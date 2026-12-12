//! The locally applied membership and routing for authenticated owner requests.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use logkeeper_contract::{
    AdvanceRouting, AdvanceStream, FeedKey, FeedKeyRange, KeeperId, OwnerRoute, RangeTransition,
    Scope, SourceIncarnation,
};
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
}

#[derive(Debug)]
pub(super) enum AccessError {
    MissingView,
    MissingStream,
}

impl Views {
    pub(super) fn install(&self, scope: Scope, epoch: u64, view: &ViewSnapshot, now_us: i64) {
        let mut views = self.0.write();
        if epoch == 0
            || views
                .get(&scope)
                .is_some_and(|prior| prior.current.epoch >= epoch)
        {
            return;
        }
        let members: Vec<_> = view.members.iter().map(|member| member.keeper).collect();
        let mut owners: HashMap<_, _> = view
            .ranges
            .iter()
            .map(|range| {
                let stream = AdvanceStream {
                    scope: scope.clone(),
                    range: range.bounds.clone(),
                    birth: range.birth,
                };
                let owners = stream.owners(&members);
                (stream, owners)
            })
            .collect();
        let active = owners
            .keys()
            .map(|stream| (stream.range.start.clone(), stream.clone()))
            .collect();
        let mut opening = HashMap::new();
        let mut closing = HashMap::new();
        let mut transitions = BTreeMap::new();
        for change in &view.transitions {
            let transition = Arc::new(change.scoped(&scope));
            for stream in &transition.predecessors {
                closing.insert(stream.clone(), transition.clone());
                owners
                    .entry(stream.clone())
                    .or_insert_with(|| stream.owners(&members));
            }
            for stream in &transition.successors {
                opening.insert(stream.clone(), transition.clone());
            }
            transitions.insert(change.view, transition);
        }
        let routes = Routes {
            epoch,
            members: Arc::from(view.members.as_slice()),
            owners,
            active,
            opening,
            closing,
            transitions,
        };
        match views.get_mut(&scope) {
            Some(held) => {
                let before = std::mem::replace(&mut held.current, routes);
                while held
                    .grace
                    .first_key_value()
                    .is_some_and(|((until, _), _)| *until <= now_us)
                {
                    let ((_, expired), ()) = held.grace.pop_first().expect("due view grace");
                    held.recent.remove(&expired);
                }
                let until = now_us.saturating_add(GRACE_US).max(
                    held.grace
                        .last_key_value()
                        .map_or(i64::MIN, |((at, _), _)| *at),
                );
                held.grace.insert((until, before.epoch), ());
                held.recent.insert(before.epoch, (until, before));
            }
            None => {
                views.insert(
                    scope,
                    PoolViews {
                        current: routes,
                        recent: BTreeMap::new(),
                        grace: BTreeMap::new(),
                    },
                );
            }
        }
    }

    pub(super) fn get(
        &self,
        stream: &AdvanceStream,
        epoch: u64,
        now_us: i64,
        old: bool,
    ) -> Result<Access, AccessError> {
        let views = self.0.read();
        let held = views.get(&stream.scope).ok_or(AccessError::MissingView)?;
        let routes = if epoch == held.current.epoch {
            &held.current
        } else if old {
            let (until, routes) = held.recent.get(&epoch).ok_or(AccessError::MissingView)?;
            if now_us >= *until {
                return Err(AccessError::MissingView);
            }
            routes
        } else {
            return Err(AccessError::MissingView);
        };
        let closing = held.current.closing.get(stream).cloned();
        let owners = routes
            .owners
            .get(stream)
            .ok_or(AccessError::MissingStream)?
            .clone();
        Ok(Access {
            members: routes.members.clone(),
            owners,
            opening: held.current.opening.get(stream).cloned(),
            closing,
        })
    }

    pub(super) fn routing(
        &self,
        scope: &Scope,
        interval: &FeedKeyRange,
        held: &[AdvanceStream],
    ) -> Option<AdvanceRouting> {
        let views = self.0.read();
        let routes = &views.get(scope)?.current;
        let (first, _) = routes.active.range(..=interval.start.clone()).next_back()?;
        let mut out = Vec::new();
        for (_, stream) in routes.active.range(first.clone()..) {
            if interval
                .end
                .as_ref()
                .is_some_and(|end| &stream.range.start >= end)
            {
                break;
            }
            let owners = routes.owners[stream].clone();
            if owners.is_empty() {
                return None;
            }
            out.push(OwnerRoute {
                stream: stream.clone(),
                owners,
                active: true,
            });
        }
        let mut included = std::collections::HashSet::new();
        for stream in held {
            if routes.active.get(&stream.range.start) == Some(stream) || !included.insert(stream) {
                continue;
            }
            let Some(owners) = routes.owners.get(stream).cloned() else {
                if stream.birth > routes.epoch {
                    return None;
                }
                continue;
            };
            if owners.is_empty() {
                return None;
            }
            out.push(OwnerRoute {
                stream: stream.clone(),
                owners,
                active: false,
            });
        }
        Some(AdvanceRouting {
            view: routes.epoch,
            routes: out,
        })
    }

    pub(super) fn oldest_readable(&self, scope: &Scope, now_us: i64) -> Option<u64> {
        let views = self.0.read();
        let held = views.get(scope)?;
        let next = now_us.checked_add(1)?;
        Some(
            held.grace
                .range((next, 0)..)
                .next()
                .map_or(held.current.epoch, |((_, epoch), _)| *epoch),
        )
    }

    pub(super) fn is_recent_owner(
        &self,
        stream: &AdvanceStream,
        owner: KeeperId,
        now_us: i64,
    ) -> bool {
        let views = self.0.read();
        let Some(held) = views.get(&stream.scope) else {
            return false;
        };
        held.recent.values().any(|(until, routes)| {
            now_us < *until
                && routes
                    .owners
                    .get(stream)
                    .is_some_and(|owners| owners.contains(&owner))
        })
    }

    pub(super) fn is_retiring(&self, stream: &AdvanceStream) -> bool {
        self.0
            .read()
            .get(&stream.scope)
            .is_some_and(|view| view.current.closing.contains_key(stream))
    }

    pub(super) fn transition(&self, scope: &Scope, epoch: u64) -> Option<Arc<RangeTransition>> {
        self.0
            .read()
            .get(scope)?
            .current
            .transitions
            .get(&epoch)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use logkeeper_contract::{CellId, OwnerRoute, PoolId};
    use logkeeper_proto::RangeId;

    use super::*;

    /// POOLFEED-OWNER-RENDEZVOUS: the owner hash does not bind the scope, so a stream's
    /// owners are scoped only by ranking over its own pool's membership. Two pools with
    /// an identical range id and disjoint memberships must each rank only their own members.
    #[test]
    fn identical_range_ids_in_two_pools_rank_only_their_own_members() {
        let scope = |pool: &str| Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new(pool).unwrap(),
        };
        let member = |keeper: u128| SourceIncarnation {
            keeper: KeeperId(keeper),
            incarnation: (1 << 64) | keeper,
        };
        let range = RangeId {
            bounds: FeedKeyRange::default(),
            birth: 1,
        };
        let pools = [(scope("alpha"), 1..=8u128), (scope("beta"), 9..=16u128)];
        let views = Views::default();
        for (scope, keepers) in &pools {
            let view = ViewSnapshot {
                transitions: Vec::new(),
                members: keepers.clone().map(member).collect(),
                ranges: vec![range.clone()],
            };
            views.install(scope.clone(), 1, &view, 0);
        }

        let mut rankings = Vec::new();
        for (scope, keepers) in &pools {
            let members: Vec<_> = keepers.clone().map(KeeperId).collect();
            let stream = AdvanceStream {
                scope: scope.clone(),
                range: range.bounds.clone(),
                birth: range.birth,
            };
            let expected = stream.owners(&members);
            assert_eq!(expected.len(), 3);

            let access = views.get(&stream, 1, 0, false).expect("installed stream");
            assert_eq!(access.owners, expected);
            assert!(
                access.owners.iter().all(|owner| members.contains(owner)),
                "{scope:?} ranked a foreign member"
            );
            assert!(
                access
                    .members
                    .iter()
                    .all(|source| members.contains(&source.keeper))
            );

            let routing = views
                .routing(scope, &range.bounds, &[])
                .expect("routable scope");
            assert_eq!(
                routing.routes,
                vec![OwnerRoute {
                    stream,
                    owners: expected.clone(),
                    active: true
                }]
            );
            rankings.push(expected);
        }
        assert_ne!(rankings[0], rankings[1]);
    }
}
