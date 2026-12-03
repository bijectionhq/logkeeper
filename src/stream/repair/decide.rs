//! Takeover policy over observations made before the first custody promise.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(verus_keep_ghost)]
use crate::authority::majority;
#[cfg(not(verus_keep_ghost))]
use journal_history::kernel::authority::majority;

#[cfg(test)]
use super::mutation::Mutation;

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum MemberStatus {
    Healthy,
    Silent { for_ms: u64 },
    NotFound,
    Retired,
    Rekeyed,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum DueKind {
    Lost,
    Rotate,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum Due {
    Lost(usize),
    Rotate(usize),
}

#[cfg(verus_keep_ghost)]
verus! {
    impl Due {
        pub(crate) open spec fn spec_slot(self) -> usize {
            match self {
                Self::Lost(slot) | Self::Rotate(slot) => slot,
            }
        }
    }
}

impl Due {
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == self.spec_slot()))]
    pub(crate) fn slot(self) -> usize {
        match self {
            Self::Lost(slot) | Self::Rotate(slot) => slot,
        }
    }
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) open spec fn spec_due_kind(
        status: MemberStatus,
        lane_timeout_ms: u64,
    ) -> Option<DueKind> {
        match status {
            MemberStatus::Healthy => None,
            MemberStatus::Silent { for_ms } =>
                if for_ms >= lane_timeout_ms { Some(DueKind::Lost) } else { None },
            MemberStatus::NotFound => Some(DueKind::Lost),
            MemberStatus::Retired => Some(DueKind::Lost),
            MemberStatus::Rekeyed => Some(DueKind::Rotate),
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_due_kind(status, lane_timeout_ms)
))]
fn due_kind(status: MemberStatus, lane_timeout_ms: u64) -> Option<DueKind> {
    #[cfg(test)]
    match status {
        MemberStatus::NotFound if Mutation::NotFoundNotLost.enabled() => return None,
        MemberStatus::Retired if Mutation::RetiredNotLost.enabled() => return None,
        _ => {}
    }
    match status {
        MemberStatus::Healthy => None,
        MemberStatus::Silent { for_ms } if for_ms >= lane_timeout_ms => Some(DueKind::Lost),
        MemberStatus::Silent { .. } => None,
        MemberStatus::NotFound => Some(DueKind::Lost),
        MemberStatus::Retired => Some(DueKind::Lost),
        MemberStatus::Rekeyed => Some(DueKind::Rotate),
    }
}

/// Pick the first slot that needs attention, in governing ensemble order.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures match out {
        None => forall|i: int| 0 <= i < status@.len() ==>
            #[trigger] spec_due_kind(status@[i], lane_timeout_ms).is_none(),
        Some(due) => {
            let (slot, kind) = match due {
                Due::Lost(slot) => (slot as int, DueKind::Lost),
                Due::Rotate(slot) => (slot as int, DueKind::Rotate),
            };
            0 <= slot < status@.len()
                && spec_due_kind(status@[slot], lane_timeout_ms) == Some(kind)
                && forall|i: int| 0 <= i < slot ==>
                    #[trigger] spec_due_kind(status@[i], lane_timeout_ms).is_none()
        },
    }
))]
pub(crate) fn due(status: &[MemberStatus], lane_timeout_ms: u64) -> Option<Due> {
    let mut slot = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            0 <= slot <= status@.len(),
            forall|i: int| 0 <= i < slot ==>
                #[trigger] spec_due_kind(status@[i], lane_timeout_ms).is_none(),
        decreases status@.len() - slot,
    ))]
    while slot < status.len() {
        let kind = due_kind(status[slot], lane_timeout_ms);
        match kind {
            Some(DueKind::Lost) => return Some(Due::Lost(slot)),
            Some(DueKind::Rotate) => return Some(Due::Rotate(slot)),
            None => slot += 1,
        }
    }
    None
}

/// An answering retired keeper can still vote in the outgoing ensemble.
/// Recent silence is inconclusive until it reaches the lane timeout.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_usable(status, lane_timeout_ms)
))]
fn usable(status: MemberStatus, lane_timeout_ms: u64) -> bool {
    match status {
        MemberStatus::NotFound => false,
        MemberStatus::Silent { for_ms } => for_ms < lane_timeout_ms,
        _ => true,
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) struct ProbeView {
    pub(crate) promised_epoch: Option<u64>,
    pub(crate) idle_ms: u64,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) struct Probe {
    /// Membership is relative to the verified pre-seal tip.
    pub(crate) member: bool,
    /// Only a live copy returns a view.
    pub(crate) view: Option<ProbeView>,
}

/// One probe per keeper, with one status per slot in the verified ensemble.
/// The destination and discard candidates are computed against that same
/// ensemble. The destination is for the first due slot.
pub(crate) struct Observation<K, Destination = K> {
    pub(crate) status: Vec<MemberStatus>,
    pub(crate) probes: Vec<Probe>,
    pub(crate) destination: Option<Destination>,
    pub(crate) discard: Vec<K>,
    pub(crate) quiet_ms: u64,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum SealResult {
    Sealed,
    Fenced { custody: bool },
    Active,
    Unavailable,
    Unauthorized,
}

#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum Decision<'a, K, Destination = K> {
    Healthy,
    Discard(&'a [K]),
    Active,
    Unknown,
    Degraded,
    Lost,
    Failed,
    Seal {
        epoch: u64,
    },
    RetrySame,
    Reconfigure {
        cause: Due,
        destination: Destination,
    },
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) open spec fn spec_quiet_witness(probe: Probe, quiet_ms: u64) -> bool {
        probe.member && match probe.view {
            Some(view) => view.idle_ms >= quiet_ms,
            None => false,
        }
    }

    pub(crate) open spec fn spec_active_witness(probe: Probe, quiet_ms: u64) -> bool {
        match probe.view {
            Some(view) => view.idle_ms < quiet_ms,
            None => false,
        }
    }

    pub(crate) open spec fn spec_usable(status: MemberStatus, lane_timeout_ms: u64) -> bool {
        match status {
            MemberStatus::NotFound => false,
            MemberStatus::Silent { for_ms } => for_ms < lane_timeout_ms,
            _ => true,
        }
    }

    pub(crate) open spec fn count_usable(status: Seq<MemberStatus>, i: nat, lane_timeout_ms: u64) -> nat
        decreases i,
    {
        if i == 0 { 0 } else {
            count_usable(status, (i - 1) as nat, lane_timeout_ms)
                + if spec_usable(status[i - 1], lane_timeout_ms) { 1nat } else { 0nat }
        }
    }

    pub(crate) open spec fn count_quiet(probes: Seq<Probe>, i: nat, quiet_ms: u64) -> nat
        decreases i,
    {
        if i == 0 { 0 } else {
            count_quiet(probes, (i - 1) as nat, quiet_ms)
                + if spec_quiet_witness(probes[i - 1], quiet_ms) { 1nat } else { 0nat }
        }
    }

    pub(crate) open spec fn observed_epoch(probe: Probe) -> u64 {
        match probe.view {
            Some(ProbeView { promised_epoch: Some(epoch), .. }) => epoch,
            _ => 0,
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_quiet_witness(probe, quiet_ms)
))]
fn quiet_witness(probe: Probe, quiet_ms: u64) -> bool {
    #[cfg(test)]
    if Mutation::SilentIsQuiet.enabled() {
        return probe.member && !matches!(probe.view, Some(view) if view.idle_ms < quiet_ms);
    }
    probe.member && matches!(probe.view, Some(view) if view.idle_ms >= quiet_ms)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_active_witness(probe, quiet_ms)
))]
fn active_witness(probe: Probe, quiet_ms: u64) -> bool {
    #[cfg(test)]
    if Mutation::IgnoreLearners.enabled() && !probe.member {
        return false;
    }
    matches!(probe.view, Some(view) if view.idle_ms < quiet_ms)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == count_usable(status@, status@.len(), lane_timeout_ms)
))]
fn usable_count(status: &[MemberStatus], lane_timeout_ms: u64) -> usize {
    let mut count = 0;
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant i <= status@.len(), count <= i,
            count == count_usable(status@, i as nat, lane_timeout_ms),
        decreases status@.len() - i,
    ))]
    while i < status.len() {
        let eligible = usable(status[i], lane_timeout_ms);
        #[cfg(verus_keep_ghost)]
        proof! {
            reveal_with_fuel(count_usable, 2);
            assert(count_usable(status@, (i + 1) as nat, lane_timeout_ms)
                == count + if eligible { 1int } else { 0int });
        }
        if eligible {
            count += 1;
        }
        i += 1;
    }
    count
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.0 <==> (exists|i: int| 0 <= i < probes@.len()
        && #[trigger] spec_active_witness(probes@[i], quiet_ms)),
        out.1 == count_quiet(probes@, probes@.len(), quiet_ms),
        forall|i: int| 0 <= i < probes@.len() ==> #[trigger] observed_epoch(probes@[i]) <= out.2,
        out.2 == 0 || (exists|i: int| 0 <= i < probes@.len()
            && #[trigger] observed_epoch(probes@[i]) == out.2),
))]
fn probe_evidence(probes: &[Probe], quiet_ms: u64) -> (bool, usize, u64) {
    let mut any_active = false;
    let mut quiet_count = 0;
    let mut max_epoch = 0;
    let mut i = 0;

    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= probes@.len(), quiet_count <= i,
            any_active <==> (exists|j: int| 0 <= j < i
                && #[trigger] spec_active_witness(probes@[j], quiet_ms)),
            quiet_count == count_quiet(probes@, i as nat, quiet_ms),
            forall|j: int| 0 <= j < i ==> #[trigger] observed_epoch(probes@[j]) <= max_epoch,
            max_epoch == 0 || (exists|j: int| 0 <= j < i
                && #[trigger] observed_epoch(probes@[j]) == max_epoch),
        decreases probes@.len() - i,
    ))]
    while i < probes.len() {
        let probe = probes[i];
        let quiet = quiet_witness(probe, quiet_ms);
        #[cfg(verus_keep_ghost)]
        proof! {
            reveal_with_fuel(count_quiet, 2);
            assert(count_quiet(probes@, (i + 1) as nat, quiet_ms)
                == quiet_count + if quiet { 1int } else { 0int });
        }
        if quiet {
            quiet_count += 1;
        }
        any_active = any_active || active_witness(probe, quiet_ms);
        if let Some(ProbeView {
            promised_epoch: Some(epoch),
            ..
        }) = probe.view
        {
            if max_epoch < epoch {
                #[cfg(verus_keep_ghost)]
                proof! {
                    assert(observed_epoch(probes@[i as int]) == epoch);
                    assert(exists|j: int| 0 <= j < i + 1
                        && #[trigger] observed_epoch(probes@[j]) == epoch);
                }
                max_epoch = epoch;
            }
        }
        i += 1;
    }
    (any_active, quiet_count, max_epoch)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires n <= u8::MAX,
    ensures out == (count > n / 2)
))]
fn has_quorum(n: usize, count: usize) -> bool {
    #[cfg(test)]
    if Mutation::QuorumOffByOne.enabled() {
        return count >= n / 2;
    }
    majority(n as u8, count)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (!member && !unavailable && domains_ok)
))]
pub(crate) fn spare_is_eligible(member: bool, unavailable: bool, domains_ok: bool) -> bool {
    #[cfg(test)]
    if Mutation::DomainBlindSpare.enabled() {
        return !member && !unavailable;
    }
    !member && !unavailable && domains_ok
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum Action {
    Active,
    Unknown,
    Degraded,
    Lost,
    Failed,
    Seal { epoch: u64 },
    RetrySame,
    Move,
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(crate) open spec fn spec_preflight(
        n: usize,
        usable_count: usize,
        has_destination: bool,
        any_active: bool,
        quiet_count: usize,
    ) -> Option<Action> {
        if 2 * usable_count as int <= n as int {
            Some(Action::Lost)
        } else if !has_destination {
            Some(Action::Degraded)
        } else if any_active {
            Some(Action::Active)
        } else if 2 * quiet_count as int <= n as int {
            Some(Action::Unknown)
        } else {
            None
        }
    }

    pub(crate) open spec fn spec_retry_same(has_attempt: bool, retries_left: usize) -> bool {
        has_attempt && retries_left > 0
    }

    pub(crate) open spec fn spec_next_epoch(max_epoch: u64) -> Option<u64> {
        if max_epoch == u64::MAX { None } else { Some((max_epoch + 1) as u64) }
    }

    pub(crate) open spec fn spec_action(
        n: usize,
        usable_count: usize,
        has_destination: bool,
        any_active: bool,
        quiet_count: usize,
        last: Option<SealResult>,
        has_attempt: bool,
        retries_left: u8,
        max_epoch: u64,
    ) -> Action {
        match spec_preflight(n, usable_count, has_destination, any_active, quiet_count) {
            Some(refusal) => refusal,
            None => match last {
                Some(SealResult::Sealed) => Action::Move,
                Some(SealResult::Fenced { .. } | SealResult::Active) => Action::Active,
                Some(SealResult::Unavailable) =>
                    if spec_retry_same(has_attempt, retries_left as usize) { Action::RetrySame } else { Action::Unknown },
                Some(SealResult::Unauthorized) => Action::Failed,
                None => if has_attempt {
                    Action::Unknown
                } else {
                    match spec_next_epoch(max_epoch) {
                        None => Action::Failed,
                        Some(epoch) => Action::Seal { epoch },
                    }
                },
            },
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires n <= u8::MAX,
    ensures out == spec_preflight(n, usable_count, has_destination, any_active, quiet_count)
))]
fn preflight(
    n: usize,
    usable_count: usize,
    has_destination: bool,
    any_active: bool,
    quiet_count: usize,
) -> Option<Action> {
    if !has_quorum(n, usable_count) {
        return Some(Action::Lost);
    }
    #[cfg(test)]
    let has_destination = has_destination || (Mutation::SealBeforeSpare.enabled() && !any_active);
    if !has_destination {
        return Some(Action::Degraded);
    }
    if any_active {
        return Some(Action::Active);
    }
    if !has_quorum(n, quiet_count) {
        return Some(Action::Unknown);
    }
    None
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_retry_same(has_attempt, retries_left as usize)
))]
fn retry_same(has_attempt: bool, retries_left: u8) -> bool {
    has_attempt && retries_left > 0
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == spec_next_epoch(max_epoch)
))]
fn next_epoch(max_epoch: u64) -> Option<u64> {
    if max_epoch == u64::MAX {
        None
    } else {
        #[cfg(test)]
        if Mutation::SealAtMax.enabled() {
            return Some(max_epoch);
        }
        Some(max_epoch + 1)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires n <= u8::MAX,
    ensures out == spec_action(n, usable_count, has_destination, any_active, quiet_count,
        last, has_attempt, retries_left, max_epoch)
))]
fn action(
    n: usize,
    usable_count: usize,
    has_destination: bool,
    (any_active, quiet_count): (bool, usize),
    last: Option<SealResult>,
    has_attempt: bool,
    retries_left: u8,
    max_epoch: u64,
) -> Action {
    if let Some(refusal) = preflight(n, usable_count, has_destination, any_active, quiet_count) {
        return refusal;
    }
    #[cfg(test)]
    match last {
        Some(SealResult::Fenced { .. }) if Mutation::ResealOnFenced.enabled() => {
            if let Some(epoch) = max_epoch.checked_add(1) {
                return Action::Seal { epoch };
            }
        }
        Some(SealResult::Unavailable)
            if Mutation::FreshEpochOnUnavailable.enabled()
                && retry_same(has_attempt, retries_left) =>
        {
            // The first attempt already used the observed maximum plus one.
            if let Some(epoch) = max_epoch.checked_add(2) {
                return Action::Seal { epoch };
            }
        }
        _ => {}
    }
    match last {
        Some(SealResult::Sealed) => Action::Move,
        Some(SealResult::Fenced { .. } | SealResult::Active) => Action::Active,
        Some(SealResult::Unavailable) if retry_same(has_attempt, retries_left) => Action::RetrySame,
        Some(SealResult::Unavailable) => Action::Unknown,
        Some(SealResult::Unauthorized) => Action::Failed,
        None if has_attempt => Action::Unknown,
        None => match next_epoch(max_epoch) {
            Some(epoch) => Action::Seal { epoch },
            None => Action::Failed,
        },
    }
}

/// Decide one step using a fixed observation. Only `last` and the retry
/// budget change after the custodian starts acquiring promises.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out matches Decision::Seal { epoch } ==> (
            last.is_none() && !has_attempt && obs.destination.is_some()
            && count_usable(obs.status@, obs.status@.len(), lane_timeout_ms) > obs.status@.len() / 2
            && count_quiet(obs.probes@, obs.probes@.len(), obs.quiet_ms) > obs.status@.len() / 2
            && (forall|i: int| 0 <= i < obs.probes@.len()
                ==> !#[trigger] spec_active_witness(obs.probes@[i], obs.quiet_ms))
            && (forall|i: int| 0 <= i < obs.probes@.len()
                ==> #[trigger] observed_epoch(obs.probes@[i]) < epoch)
        ),
        out matches Decision::RetrySame ==> (
            last == Some(SealResult::Unavailable) && has_attempt && retries_left > 0
        ),
        out matches Decision::Reconfigure { cause, destination } ==> (
            last == Some(SealResult::Sealed) && obs.destination == Some(destination)
            && (match cause {
                Due::Lost(slot) => slot < obs.status@.len()
                    && spec_due_kind(obs.status@[slot as int], lane_timeout_ms) == Some(DueKind::Lost),
                Due::Rotate(slot) => slot < obs.status@.len()
                    && spec_due_kind(obs.status@[slot as int], lane_timeout_ms) == Some(DueKind::Rotate),
            })
        ),
))]
pub(crate) fn decide<K, Destination: Copy>(
    obs: &Observation<K, Destination>,
    lane_timeout_ms: u64,
    last: Option<SealResult>,
    has_attempt: bool,
    retries_left: u8,
) -> Decision<'_, K, Destination> {
    let Some(cause) = due(&obs.status, lane_timeout_ms) else {
        return if obs.discard.is_empty() {
            Decision::Healthy
        } else {
            Decision::Discard(&obs.discard)
        };
    };

    let n = obs.status.len();
    if n > u8::MAX as usize {
        return Decision::Failed;
    }
    let usable_count = usable_count(&obs.status, lane_timeout_ms);
    let (any_active, quiet_count, max_epoch) = probe_evidence(&obs.probes, obs.quiet_ms);

    match action(
        n,
        usable_count,
        obs.destination.is_some(),
        (any_active, quiet_count),
        last,
        has_attempt,
        retries_left,
        max_epoch,
    ) {
        Action::Active => Decision::Active,
        Action::Unknown => Decision::Unknown,
        Action::Degraded => Decision::Degraded,
        Action::Lost => Decision::Lost,
        Action::Failed => Decision::Failed,
        Action::Seal { epoch } => Decision::Seal { epoch },
        Action::RetrySame => Decision::RetrySame,
        Action::Move => match obs.destination {
            Some(destination) => Decision::Reconfigure { cause, destination },
            None => Decision::Degraded,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUIET: u64 = 10;
    const LANE: u64 = 5;

    fn view(member: bool, idle_ms: u64, promised_epoch: u64) -> Probe {
        Probe {
            member,
            view: Some(ProbeView {
                promised_epoch: Some(promised_epoch),
                idle_ms,
            }),
        }
    }

    fn impaired() -> Observation<u128> {
        Observation {
            status: vec![
                MemberStatus::Healthy,
                MemberStatus::Healthy,
                MemberStatus::NotFound,
            ],
            probes: vec![view(true, QUIET, 13), view(true, QUIET, 14)],
            destination: Some(4),
            discard: Vec::new(),
            quiet_ms: QUIET,
        }
    }

    #[test]
    fn first_due_uses_the_same_order_for_loss_and_rotation() {
        let status = [
            MemberStatus::Healthy,
            MemberStatus::Silent { for_ms: LANE - 1 },
            MemberStatus::Rekeyed,
            MemberStatus::Retired,
        ];
        assert_eq!(due(&status, LANE), Some(Due::Rotate(2)));
        assert_eq!(due(&status[..2], LANE), None);
        assert_eq!(due(&status[3..], LANE), Some(Due::Lost(0)));
        assert_eq!(
            due(&[MemberStatus::Silent { for_ms: LANE }], LANE),
            Some(Due::Lost(0))
        );
    }

    #[test]
    fn scans_all_answering_copies_for_activity_and_promises() {
        let mut obs = impaired();
        obs.probes.push(view(false, QUIET - 1, 21));
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Active);
        obs.probes[2] = view(false, QUIET, 21);
        assert_eq!(
            decide(&obs, LANE, None, false, 0),
            Decision::Seal { epoch: 22 }
        );
        obs.probes[2] = view(false, QUIET, u64::MAX);
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Failed);
    }

    #[test]
    fn an_unanswered_member_does_not_count_as_quiet() {
        let mut obs = impaired();
        obs.quiet_ms = 0;
        obs.probes[1].view = None;
        obs.probes.push(view(false, QUIET, 30));
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Unknown);
    }

    #[test]
    fn unavailable_can_only_retry_an_existing_attempt() {
        let obs = impaired();
        let unavailable = Some(SealResult::Unavailable);
        assert_eq!(
            decide(&obs, LANE, unavailable, true, 2),
            Decision::RetrySame
        );
        assert_eq!(decide(&obs, LANE, unavailable, false, 2), Decision::Unknown);
        assert_eq!(decide(&obs, LANE, unavailable, true, 0), Decision::Unknown);
        assert_eq!(decide(&obs, LANE, None, true, 2), Decision::Unknown);
        for refusal in [SealResult::Fenced { custody: false }, SealResult::Active] {
            assert_eq!(decide(&obs, LANE, Some(refusal), true, 2), Decision::Active);
        }
        assert_eq!(
            decide(&obs, LANE, Some(SealResult::Unauthorized), true, 2),
            Decision::Failed
        );
    }

    #[test]
    fn no_destination_and_majority_loss_precede_sealing() {
        let mut obs = impaired();
        obs.destination = None;
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Degraded);
        obs.status[1] = MemberStatus::Silent { for_ms: LANE };
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Lost);
    }

    #[test]
    fn a_reachable_retired_member_can_vote_for_its_replacement() {
        let mut obs = impaired();
        obs.status[0] = MemberStatus::Retired;
        assert_eq!(
            decide(&obs, LANE, Some(SealResult::Sealed), true, 0),
            Decision::Reconfigure {
                cause: Due::Lost(0),
                destination: 4
            }
        );
        obs.status[0] = MemberStatus::Rekeyed;
        obs.destination = Some(1);
        assert_eq!(
            decide(&obs, LANE, Some(SealResult::Sealed), true, 0),
            Decision::Reconfigure {
                cause: Due::Rotate(0),
                destination: 1
            }
        );
    }

    #[test]
    fn healthy_cleanup_has_no_seal() {
        let mut obs = impaired();
        obs.status[2] = MemberStatus::Healthy;
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Healthy);
        obs.discard.push(5);
        assert_eq!(decide(&obs, LANE, None, false, 0), Decision::Discard(&[5]));
    }
}
