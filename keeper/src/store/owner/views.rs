//! The locally applied membership and routing for authenticated owner requests.

use std::{collections::{BTreeMap, HashMap}, sync::Arc};

use logkeeper_contract::{AdvanceStream, KeeperId, Scope, SourceIncarnation};
use logkeeper_proto::ViewSnapshot;
use parking_lot::RwLock;

const GRACE_US: i64 = 60_000_000;

struct Routes {
    epoch: u64,
    members: Arc<[SourceIncarnation]>,
    owners: HashMap<AdvanceStream, Vec<KeeperId>>,
}

struct PoolViews {
    current: Routes,
    recent: BTreeMap<u64, (i64, Routes)>,
}

#[derive(Default)]
pub(super) struct Views(RwLock<HashMap<Scope, PoolViews>>);

pub(super) struct Access {
    pub(super) members: Arc<[SourceIncarnation]>,
    pub(super) owners: Vec<KeeperId>,
}

impl Views {
    pub(super) fn install(&self, scope: Scope, epoch: u64, view: &ViewSnapshot, now_us: i64) {
        let mut views = self.0.write();
        if epoch == 0 || views.get(&scope).is_some_and(|prior| prior.current.epoch >= epoch) { return; }
        let members: Vec<_> = view.members.iter().map(|member| member.keeper).collect();
        let owners = view.ranges.iter().map(|range| {
            let stream = AdvanceStream { scope: scope.clone(), range: range.bounds.clone(), birth: range.birth };
            let owners = stream.owners(&members);
            (stream, owners)
        }).collect();
        let routes = Routes { epoch, members: Arc::from(view.members.as_slice()), owners };
        match views.get_mut(&scope) {
            Some(held) => {
                let before = std::mem::replace(&mut held.current, routes);
                held.recent.retain(|_, (until, _)| now_us < *until);
                held.recent.insert(before.epoch, (now_us.saturating_add(GRACE_US), before));
            }
            None => { views.insert(scope, PoolViews { current: routes, recent: BTreeMap::new() }); }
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
        Some(Access { members: routes.members.clone(), owners: routes.owners.get(stream)?.clone() })
    }
}
