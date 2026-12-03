//! Round data and the admission rules for the v6 keeper.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (!adds_record || reserve as int + wal_bytes as int <= free as int),
))]
pub(super) fn reserve_admits(adds_record: bool, free: u64, reserve: u64, wal_bytes: u64) -> bool {
    !adds_record || free >= reserve && wal_bytes <= free - reserve
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (first_missing >= floor),
))]
pub(super) fn ledger_complete(first_missing: u64, floor: u64) -> bool {
    first_missing >= floor
}

#[cfg(not(verus_keep_ghost))]
mod runtime {
    use std::{collections::VecDeque, io};

    use bytes::Bytes;
    use tokio::sync::oneshot;

    use journal_history::StreamId;

    use crate::stream::keeper::wal::{Delivery, Groups, Output};

    pub(in crate::stream::keeper) struct RoundPlan<R> {
        pub entries: VecDeque<(StreamId, Bytes)>,
        pub deliveries: Vec<Option<Delivery<R>>>,
    }

    impl<R> Default for RoundPlan<R> {
        fn default() -> Self {
            Self {
                entries: VecDeque::new(),
                deliveries: Vec::new(),
            }
        }
    }

    impl<R> RoundPlan<R> {
        pub fn hold(&mut self, done: oneshot::Sender<R>, output: Output<R>) {
            self.deliveries.push(Some(Delivery { done, output }));
        }

        pub fn into_groups(self) -> io::Result<(Groups, Vec<Option<Delivery<R>>>)> {
            Ok((Groups::new(self.entries)?, self.deliveries))
        }
    }

    pub(in crate::stream::keeper) fn run_plan<R: Send + 'static>(
        inline: bool,
        read: impl FnOnce() -> R + Send + 'static,
    ) -> Output<R> {
        Output::Plan(Box::new(move |done| {
            let deliver = move || {
                let _ = done.send(read());
            };
            if inline {
                deliver();
            } else {
                tokio::task::spawn_blocking(deliver);
            }
        }))
    }
}

#[cfg(not(verus_keep_ghost))]
pub(super) use runtime::{RoundPlan, run_plan};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_free_requests_can_use_the_reserve() {
        assert!(reserve_admits(false, 20, 100, 1_000));
        assert!(!reserve_admits(true, 20, 100, 0));
        assert!(reserve_admits(true, 110, 100, 10));
        assert!(!reserve_admits(true, 110, 100, 11));
    }

    #[test]
    fn control_nd12() {
        assert!(!ledger_complete(5, 6));
        assert!(ledger_complete(6, 6));
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (through <= leaves_durable)))]
pub(super) fn leaves_cover(through: u64, leaves_durable: u64) -> bool {
    through <= leaves_durable
}

#[cfg(not(verus_keep_ghost))]
mod keeper_kernel {
    use std::{collections::HashSet, io};

    use super::{RoundPlan, reserve_admits};
    use bytes::{Buf, BufMut, Bytes};
    use journal_history::{
        KeeperId, Lsn, StreamId,
        kernel::{
            CellId, Entry, ForgetFacts, Genesis, JournalId, Maintenance, NodeId, PoolId, Role,
            Scope,
        },
    };
    use tokio::sync::oneshot;

    use crate::stream::keeper::{
        kernel::{
            self, Ctx, Delta, KReply, KRequest, Life, ServiceStatus, forget_leaves_admits,
            forget_segment_admits, raised_create_floor, read_admits,
        },
        ledger::{LEAF_WORD, LeafFill},
        life::Image,
        sigma::{ActivityImage, Images, StoredEntry},
        wal::{FRAME_OVERHEAD, Output, SEGMENT_BYTES},
        wal_replay::{Entry06, KEEPER_STREAM, encode_logged, split_logged},
    };
    use crate::stream::kwire::{Certified, Reply, Request, codec};

    /// The authenticated peer of one request (`journal_history::kernel::Caller`),
    /// derived by the transport from the mTLS certificate (I5).
    pub use journal_history::kernel::Caller;

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    #[allow(clippy::large_enum_variant)] // plain data values, moved rarely; boxing would diverge from the Verus-mirrored shapes
    pub(in crate::stream::keeper) enum Work {
        Request {
            caller: Caller,
            request: Request,
            response: oneshot::Sender<Reply>,
        },
        Lose(StreamId),
        /// A keeper action outside `step`, with the facts the forget driver
        /// gathered (I8). The planner re-checks admissibility against the
        /// current image before logging it.
        Maintain {
            action: Maintenance,
            facts: ForgetFacts,
            response: Option<oneshot::Sender<Reply>>,
        },
    }

    pub(in crate::stream::keeper) enum AfterSync {
        Observe {
            delivery: usize,
            stream: StreamId,
            image: Image,
        },
        Committed {
            stream: StreamId,
            image: Image,
        },
    }

    /// Ledger work that follows a planned forget.
    pub(in crate::stream::keeper) enum LedgerForget {
        /// Drop the ledger words of leaves `1..=records` of the segment tree.
        Leaves { stream: StreamId, records: u64 },
        /// Remove the segment's ledger.
        Segment(StreamId),
    }

    pub(in crate::stream::keeper) struct KernelPlan {
        pub round: RoundPlan<Reply>,
        pub fills: Vec<LeafFill>,
        pub sign: Vec<AfterSync>,
        /// Ledger truncations to run after the round is durable.
        pub forgets: Vec<LedgerForget>,
        /// Segments whose forgetting the driver should check (`Forget`).
        pub schedule: Vec<StreamId>,
    }

    pub(in crate::stream::keeper) fn node_reply<T>(
        data: Option<T>,
        reply: impl FnOnce(T) -> Reply,
    ) -> Reply {
        data.map_or_else(
            || Reply::Refused(kernel::service_refusal(ServiceStatus::Unavailable)),
            reply,
        )
    }

    pub(in crate::stream::keeper) fn live_image(
        image: Option<&Image>,
    ) -> Result<&Image, ServiceStatus> {
        image
            .filter(|image| matches!(image.meta, Life::Live(_)))
            .ok_or(ServiceStatus::NotFound)
    }

    /// A live copy the caller may read (`writer_scope ∪ reader_scope`, a
    /// steward of the genesis cell or journal, a repairer or a keeper).
    pub(in crate::stream::keeper) fn readable_image<'a>(
        image: Option<&'a Image>,
        caller: &Caller,
    ) -> Result<&'a Image, ServiceStatus> {
        let image = live_image(image)?;
        let Life::Live(state) = &image.meta else {
            unreachable!("checked live image")
        };
        if !read_admits(&state.genesis, caller) {
            return Err(ServiceStatus::Unauthorized);
        }
        Ok(image)
    }

    pub(in crate::stream::keeper) fn chain_source<'a>(
        image: Option<&'a Image>,
        caller: &Caller,
    ) -> Result<(&'a Image, &'a Genesis), ServiceStatus> {
        let image = readable_image(image, caller)?;
        let genesis = image.genesis().ok_or(ServiceStatus::NotFound)?;
        Ok((image, genesis))
    }

    pub(in crate::stream::keeper) fn read_source<'a>(
        image: Option<&'a Image>,
        caller: &Caller,
        from: Lsn,
    ) -> Result<(&'a Image, Lsn), ServiceStatus> {
        let image = readable_image(image, caller)?;
        let Life::Live(state) = &image.meta else {
            unreachable!("checked live image")
        };
        if from < state.floor {
            return Err(ServiceStatus::Trimmed(state.floor));
        }
        Ok((image, state.floor))
    }

    /// `Path{at, size}` in virtual positions: `base < at <= size <= head`,
    /// and `at` is a retained leaf.
    pub(in crate::stream::keeper) fn path_source<'a>(
        image: Option<&'a Image>,
        caller: &Caller,
        at: Lsn,
        size: Lsn,
    ) -> Result<&'a Image, ServiceStatus> {
        let image = readable_image(image, caller)?;
        let head = image.committed_cut().0;
        if at <= image.first_position() || at > size || size > head {
            return Err(ServiceStatus::AboveHead(head));
        }
        Ok(image)
    }

    pub(in crate::stream::keeper) struct RoundInput {
        pub now: u64,
        pub free: u64,
        pub reserve: u64,
        pub keeper: KeeperId,
        pub key: [u8; 32],
        /// The journal whose roster enrolled this keeper. Its steward raises
        /// `create_floor` and requests forgetting.
        pub journal: JournalId,
        /// The cell this keeper's certificate names. Its stewards may mark
        /// segments for shedding.
        pub cell: CellId,
        /// `Q_cell`: the floor of every genesis's `q_W` on this keeper.
        pub q_cell_ms: u64,
        pub learner_gaps: HashSet<StreamId>,
        #[cfg(feature = "testing")]
        pub outputs: Option<std::sync::Arc<dyn crate::stream::keeper::engine::Outputs>>,
        #[cfg(test)]
        pub sample_idle_once_per_round: bool,
    }

    /// The steward serving the keeper's journal (its `roster` class): it
    /// raises the create floor and requests forgetting.
    fn journal_steward(caller: &Caller, journal: JournalId) -> bool {
        matches!(caller.role, Role::Steward) && caller.journal == Some(journal)
    }

    /// The keeper's reconciler: the steward of its journal, or a steward of
    /// its cell (the custody class).
    fn reconciler(caller: &Caller, input: &RoundInput) -> bool {
        journal_steward(caller, input.journal)
            || (matches!(caller.role, Role::Steward) && caller.scope.cell == input.cell)
    }

    pub(in crate::stream::keeper) fn plan_round(
        images: &mut Images,
        create_floor: &mut Lsn,
        activity: &mut ActivityImage,
        work: impl IntoIterator<Item = Work>,
        input: RoundInput,
        dispatch: impl Fn(&Images, &Caller, Request) -> io::Result<Output<Reply>>,
    ) -> io::Result<KernelPlan> {
        let mut plan = KernelPlan {
            round: RoundPlan::default(),
            fills: Vec::new(),
            sign: Vec::new(),
            forgets: Vec::new(),
            schedule: Vec::new(),
        };
        #[cfg(test)]
        let round_start_activity = input.sample_idle_once_per_round.then(|| activity.clone());
        // A later record-free publication may write leaves for any pending
        // records in the current images. Hold that space before admitting more.
        let mut free = input.free.saturating_sub(pending_leaf_budget(images));
        for next in work {
            let (caller, request, response) = match next {
                Work::Lose(stream) => {
                    free = free.saturating_sub(lose(images, &mut plan.round, stream));
                    continue;
                }
                Work::Maintain {
                    action,
                    facts,
                    response,
                } => {
                    let reply = maintain(images, *create_floor, &mut plan, &action, &facts)?;
                    if let Some(response) = response {
                        plan.round.hold(response, Output::Reply(reply));
                    }
                    continue;
                }
                Work::Request {
                    caller,
                    request,
                    response,
                } => (caller, request, response),
            };
            let (stream, req, certified) = match request {
                Request::Kernel {
                    stream,
                    kernel,
                    certified,
                } => (stream, kernel, certified),
                Request::RaiseCreateFloor { to } => {
                    if !journal_steward(&caller, input.journal) {
                        plan.round.hold(
                            response,
                            Output::Reply(Reply::Refused(kernel::service_refusal(
                                ServiceStatus::Unauthorized,
                            ))),
                        );
                        continue;
                    }
                    let raised = raised_create_floor(*create_floor, to);
                    if raised > *create_floor {
                        let entry = Entry06::encode_maintenance(&encode_maintenance(
                            &Maintenance::RaiseCreateFloor { to: raised },
                        ));
                        free = free.saturating_sub(wal_charge(entry.len()));
                        plan.round.entries.push_back((KEEPER_STREAM, entry));
                        *create_floor = raised;
                    }
                    plan.round.hold(
                        response,
                        Output::Reply(Reply::Floor {
                            create_floor: raised,
                        }),
                    );
                    continue;
                }
                Request::Shed { stream, for_ms } => {
                    // A writer-visible overload (`Due::Overloaded`): the
                    // custody class cannot claim a hot segment, so it asks
                    // the segment's own writer to extend it away. Volatile:
                    // the mark only changes what `Observe` reports.
                    if !reconciler(&caller, &input) {
                        plan.round.hold(
                            response,
                            Output::Reply(Reply::Refused(kernel::service_refusal(
                                ServiceStatus::Unauthorized,
                            ))),
                        );
                        continue;
                    }
                    let live = matches!(
                        images.get(&stream).map(|image| &image.meta),
                        Some(Life::Live(_))
                    );
                    let reply = if live {
                        Reply::Shedding {
                            for_ms: activity.shed(stream, input.now, for_ms),
                        }
                    } else {
                        Reply::Refused(kernel::service_refusal(ServiceStatus::NotFound))
                    };
                    plan.round.hold(response, Output::Reply(reply));
                    continue;
                }
                Request::Forget { stream } => {
                    if !journal_steward(&caller, input.journal)
                        && !matches!(caller.role, Role::Keeper)
                    {
                        plan.round.hold(
                            response,
                            Output::Reply(Reply::Refused(kernel::service_refusal(
                                ServiceStatus::Unauthorized,
                            ))),
                        );
                        continue;
                    }
                    let reply = forgot(images.get(&stream));
                    if matches!(images.get(&stream).map(|image| &image.meta), Some(Life::Live(_))) {
                        plan.schedule.push(stream);
                    }
                    plan.round.hold(response, Output::Reply(reply));
                    continue;
                }
                request => {
                    let read_stream = match &request {
                        Request::Read { stream, .. } => Some(*stream),
                        _ => None,
                    };
                    let output = match dispatch(images, &caller, request.clone()) {
                        Ok(output) => output,
                        Err(error) => {
                            let Some(stream) = read_stream.filter(|_| material_damaged(&error))
                            else {
                                return Err(error);
                            };
                            free = free.saturating_sub(lose(images, &mut plan.round, stream));
                            dispatch(images, &caller, request)?
                        }
                    };
                    plan.round.hold(response, output);
                    continue;
                }
            };
            if stream == KEEPER_STREAM || !valid_join_id(stream, &req) {
                plan.round
                    .hold(response, Output::Reply(Reply::kernel(KReply::InvalidLink)));
                continue;
            }
            let image = images.get(&stream);
            let decision_activity = &*activity;
            #[cfg(test)]
            let decision_activity = round_start_activity.as_ref().unwrap_or(decision_activity);
            let ctx = Ctx {
                caller,
                stream,
                keeper: input.keeper,
                key: input.key,
                idle_ms: decision_activity.idle_ms(stream, input.now),
                below_reserve: false,
                create_floor: *create_floor,
                q_cell_ms: input.q_cell_ms,
                overloaded: decision_activity.overloaded(stream, input.now),
                last_masking: image.map_or(Lsn(0), |image| image.last_masking),
            };
            let vacant = Image::default();
            let before = image.unwrap_or(&vacant);
            let absent = matches!(before.meta, Life::Absent);
            let outcome = plan_operation(stream, before, req, certified, ctx, free, input.reserve);
            let (reply, active, change) = match outcome {
                Ok(outcome) => outcome,
                Err(PlanError::Request) => {
                    plan.round
                        .hold(response, Output::Reply(Reply::kernel(KReply::Busy)));
                    continue;
                }
                Err(PlanError::Codec(error)) => return Err(error),
                Err(PlanError::Storage(error)) if material_damaged(&error) => {
                    free = free.saturating_sub(lose(images, &mut plan.round, stream));
                    plan.round
                        .hold(response, Output::Reply(Reply::kernel(KReply::Gone)));
                    continue;
                }
                Err(PlanError::Storage(error)) => return Err(error),
            };
            if matches!(reply, KReply::Accepted { .. }) && input.learner_gaps.contains(&stream) {
                plan.round
                    .hold(response, Output::Reply(Reply::kernel(KReply::Busy)));
                continue;
            }
            activity.record(stream, input.now, active);
            if let Some(Change(logged, delta, certified, fill)) = change {
                #[cfg(feature = "testing")]
                let (logged, certified) = if certified.as_ref().is_some_and(|attachment| {
                    input
                        .outputs
                        .as_ref()
                        .is_some_and(|outputs| !outputs.allow_store(stream, attachment))
                }) {
                    (without_store(stream, logged)?, None)
                } else {
                    (logged, certified)
                };
                if let Some(fill) = fill {
                    plan.fills.push(fill);
                }
                let new_leaves = match &delta {
                    Delta::Accept { entries, .. } => leaf_charge(entries),
                    _ => 0,
                };
                free = free.saturating_sub(wal_charge(logged.len()).saturating_add(new_leaves));
                plan.round.entries.push_back((stream, logged));
                let image = images.entry(stream).or_default();
                let old_cut = image.committed().len();
                image.apply(delta, certified)?;
                if image.committed().len() > old_cut {
                    plan.sign.push(AfterSync::Committed {
                        stream,
                        image: image.clone(),
                    });
                }
            }
            if matches!(reply, KReply::Observed { .. }) {
                let image = images.get(&stream).expect("Observe requires a live image");
                plan.sign.push(AfterSync::Observe {
                    delivery: plan.round.deliveries.len(),
                    stream,
                    image: image.clone(),
                });
            }
            let reply = if absent && matches!(reply, KReply::Gone) {
                Reply::Refused(kernel::service_refusal(ServiceStatus::NotFound))
            } else {
                Reply::kernel(reply)
            };
            plan.round.hold(response, Output::Reply(reply));
        }
        Ok(plan)
    }

    /// What has been forgotten of a copy so far.
    fn forgot(image: Option<&Image>) -> Reply {
        match image {
            Some(image) if matches!(image.meta, Life::Live(_)) => Reply::Forgot {
                leaves_through: image.first_position(),
                segment: false,
            },
            Some(image) if matches!(image.meta, Life::Gone) => {
                Reply::Refused(kernel::service_refusal(ServiceStatus::NotFound))
            }
            _ => Reply::Forgot {
                leaves_through: Lsn(0),
                segment: true,
            },
        }
    }

    /// Plan one maintenance action: re-check the kernel's admissibility on
    /// the current image, log it, then apply it (annex 2 §2.3; none is a
    /// `lose`).
    fn maintain(
        images: &mut Images,
        create_floor: Lsn,
        plan: &mut KernelPlan,
        action: &Maintenance,
        facts: &ForgetFacts,
    ) -> io::Result<Reply> {
        let (stream, admitted) = match action {
            Maintenance::ForgetLeaves { stream, through } => {
                let admitted = images.get(stream).is_some_and(|image| match &image.meta {
                    Life::Live(state) => {
                        forget_leaves_admits(state, facts, *through)
                            && *through > image.first_position()
                    }
                    _ => false,
                });
                (*stream, admitted)
            }
            Maintenance::ForgetSegment { stream } => {
                let admitted = images.get(stream).is_some_and(|image| match &image.meta {
                    Life::Live(state) => {
                        forget_segment_admits(state, &image.pack_view(), create_floor, facts)
                    }
                    _ => false,
                });
                (*stream, admitted)
            }
            // Raised only by `RaiseCreateFloor` requests.
            Maintenance::RaiseCreateFloor { .. } => (KEEPER_STREAM, false),
        };
        if !admitted {
            return Ok(forgot(images.get(&stream)));
        }
        plan.round.entries.push_back((
            stream,
            Entry06::encode_maintenance(&encode_maintenance(action)),
        ));
        apply_maintenance(images, stream, action, Some(&mut plan.forgets))?;
        Ok(forgot(images.get(&stream)))
    }

    /// Apply a logged maintenance action to the images. The ledger work is
    /// returned to the caller, which runs it after the WAL entry is durable.
    pub(in crate::stream::keeper) fn apply_maintenance(
        images: &mut Images,
        stream: StreamId,
        action: &Maintenance,
        forgets: Option<&mut Vec<LedgerForget>>,
    ) -> io::Result<()> {
        match action {
            Maintenance::ForgetLeaves { through, .. } => {
                let image = images
                    .get_mut(&stream)
                    .ok_or_else(|| invalid("LKKEEP06 forget of an unknown copy"))?;
                if !image.applies(action) {
                    return Err(invalid("LKKEEP06 forget of a copy that is not live"));
                }
                image.forget_leaves(*through)?;
                if let Some(forgets) = forgets {
                    forgets.push(LedgerForget::Leaves {
                        stream,
                        records: image.forgotten.records,
                    });
                }
            }
            Maintenance::ForgetSegment { .. } => {
                if images.remove(&stream).is_some_and(|image| !image.applies(action)) {
                    return Err(invalid("LKKEEP06 forget of a copy that is not live"));
                }
                if let Some(forgets) = forgets {
                    forgets.push(LedgerForget::Segment(stream));
                }
            }
            Maintenance::RaiseCreateFloor { .. } => {
                return Err(invalid("LKKEEP06 create floor logged under a segment"));
            }
        }
        Ok(())
    }

    pub(in crate::stream::keeper) fn encode_maintenance(action: &Maintenance) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 16 + 8);
        match action {
            Maintenance::ForgetLeaves { stream, through } => {
                out.put_u8(1);
                out.put_u128(stream.0);
                out.put_u64(through.0);
            }
            Maintenance::ForgetSegment { stream } => {
                out.put_u8(2);
                out.put_u128(stream.0);
            }
            Maintenance::RaiseCreateFloor { to } => {
                out.put_u8(3);
                out.put_u64(to.0);
            }
        }
        out
    }

    pub(in crate::stream::keeper) fn decode_maintenance(mut body: &[u8]) -> io::Result<Maintenance> {
        let short = || invalid("invalid LKKEEP06 maintenance entry");
        if body.is_empty() {
            return Err(short());
        }
        let action = match body.get_u8() {
            1 if body.len() == 24 => Maintenance::ForgetLeaves {
                stream: StreamId(body.get_u128()),
                through: Lsn(body.get_u64()),
            },
            2 if body.len() == 16 => Maintenance::ForgetSegment {
                stream: StreamId(body.get_u128()),
            },
            3 if body.len() == 8 => Maintenance::RaiseCreateFloor {
                to: Lsn(body.get_u64()),
            },
            _ => return Err(short()),
        };
        Ok(action)
    }

    #[cfg(feature = "testing")]
    fn without_store(stream: StreamId, logged: Bytes) -> io::Result<Bytes> {
        let Entry06::Operation(body) = Entry06::decode(logged)? else {
            return Err(invalid("LKKEEP06 certificate write requires an Accept"));
        };
        let (request, _, context) = decode_operation(stream, body)?;
        // Replay keeps the same kernel request and the decision to omit its store write.
        encode_operation(stream, &request, None, &context).map(Bytes::from)
    }

    fn material_damaged(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
        )
    }

    fn lose(images: &mut Images, plan: &mut RoundPlan<Reply>, stream: StreamId) -> u64 {
        let image = images.entry(stream).or_default();
        if matches!(image.meta, Life::Gone) {
            return 0;
        }
        image.lose();
        let entry = Entry06::encode_lose();
        let charge = wal_charge(entry.len());
        plan.entries.push_back((stream, entry));
        charge
    }

    enum PlanError {
        Request,
        Codec(io::Error),
        Storage(io::Error),
    }

    struct Change(Bytes, Delta<crate::stream::Body>, Option<Certified>, Option<LeafFill>);

    fn plan_operation(
        stream: StreamId,
        image: &Image,
        req: KRequest<crate::stream::Body>,
        certified: Option<Certified>,
        ctx: Ctx,
        free: u64,
        reserve: u64,
    ) -> Result<(KReply<crate::stream::Body>, bool, Option<Change>), PlanError> {
        if matches!(req, KRequest::Fetch { .. } | KRequest::Observe { .. }) {
            let view = image.pack_view();
            let (_, reply, activity) = kernel::step(&image.meta, &view, req, ctx);
            if let KReply::Entries { from, entries } = &reply {
                for (index, entry) in (*from..).zip(entries) {
                    if matches!(
                        entry,
                        journal_history::kernel::Entry::Record(kernel::Record::Payload(_))
                    ) && let Some(local) = image.local(index)
                    {
                        image.payload(local).map_err(PlanError::Storage)?;
                    }
                }
            }
            return Ok((reply, activity, None));
        }
        let possible_leaves = match &req {
            KRequest::Accept { entries, .. } => leaf_charge(entries),
            _ => 0,
        };
        let encoded = encode_operation(stream, &req, certified.as_ref(), &ctx)
            .map_err(|_| PlanError::Request)?;
        // The kernel determines whether this Accept actually adds a record. In
        // particular, a retry, an empty publication or a new link may use reserve.
        let below = !reserve_admits(
            true,
            free,
            reserve,
            wal_charge(encoded.len()).saturating_add(possible_leaves),
        );
        let ctx = Ctx {
            below_reserve: below,
            ..ctx
        };
        let encoded = if below {
            encode_operation(stream, &req, certified.as_ref(), &ctx)
                .map_err(|_| PlanError::Request)?
        } else {
            encoded
        };
        let logged = Bytes::from(encoded);
        let decoded = Entry06::decode(logged.clone()).map_err(PlanError::Codec)?;
        let Entry06::Operation(body) = decoded else {
            unreachable!("encoded an operation")
        };
        let operation = decode_operation(stream, body).map_err(PlanError::Codec)?;
        if operation != (req, certified, ctx) {
            return Err(PlanError::Codec(invalid(
                "LKKEEP06 WAL operation failed its round trip",
            )));
        }
        let keeper = operation.2.keeper;
        let (delta, reply, activity, certified) =
            step_logged(image, stream, operation, keeper).map_err(PlanError::Storage)?;
        if matches!(delta, Delta::None) {
            return Ok((reply, activity, None));
        }
        let fill = image
            .prepare_leaves(stream, &delta)
            .map_err(PlanError::Storage)?;
        Ok((
            reply,
            activity,
            Some(Change(logged, delta, certified, fill)),
        ))
    }

    /// Replay one WAL entry into the recovered images and create floor.
    pub(in crate::stream::keeper) fn apply_replayed(
        keeper: KeeperId,
        state: &mut (Images, Lsn),
        stream: StreamId,
        entry: Entry06,
    ) -> io::Result<()> {
        let (images, create_floor) = state;
        if stream == KEEPER_STREAM {
            return match entry {
                Entry06::Maintenance(body) => match decode_maintenance(&body)? {
                    Maintenance::RaiseCreateFloor { to } => {
                        *create_floor = raised_create_floor(*create_floor, to);
                        Ok(())
                    }
                    _ => Err(invalid("LKKEEP06 segment maintenance under the keeper stream")),
                },
                // A damaged floor raise only refuses fewer creates; the
                // journal's steward raises it again.
                Entry06::Lose => Ok(()),
                Entry06::Operation(_) => {
                    Err(invalid("LKKEEP06 kernel operation under the keeper stream"))
                }
            };
        }
        if matches!(images.get(&stream).map(|image| &image.meta), Some(Life::Gone)) {
            return Ok(());
        }
        let body = match entry {
            Entry06::Lose => {
                images.entry(stream).or_default().lose();
                return Ok(());
            }
            Entry06::Maintenance(body) => {
                let action = decode_maintenance(&body)?;
                // The ledger was truncated after the entry became durable;
                // replay finds it already in that state or longer, which the
                // ledger check tolerates.
                return apply_maintenance(images, stream, &action, None);
            }
            Entry06::Operation(body) => body,
        };
        let image = images.entry(stream).or_default();
        let operation = decode_operation(stream, body)?;
        let (delta, _, _, certified) = step_logged(image, stream, operation, keeper)?;
        if matches!(delta, Delta::None) {
            return Err(invalid("LKKEEP06 WAL operation is not replayable"));
        }
        image.apply(delta, certified)?;
        if !image.material_complete() {
            return Err(invalid("LKKEEP06 WAL operation misses durable material"));
        }
        Ok(())
    }

    type LoggedOperation = (KRequest<crate::stream::Body>, Option<Certified>, Ctx);

    /// A replayed operation's kernel delta and reply, whether it changed the
    /// image, and the certificates it carried.
    type Stepped = (Delta<crate::stream::Body>, KReply<crate::stream::Body>, bool, Option<Certified>);

    fn step_logged(
        image: &Image,
        stream: StreamId,
        (request, certified, context): LoggedOperation,
        keeper: KeeperId,
    ) -> io::Result<Stepped> {
        if context.keeper != keeper || context.stream != stream || !valid_join_id(stream, &request)
        {
            return Err(invalid(
                "LKKEEP06 WAL operation does not match its keeper or stream",
            ));
        }
        let view = image.pack_view();
        let (delta, reply, activity) = kernel::step(&image.meta, &view, request, context);
        view.check()?;
        Ok((delta, reply, activity, certified))
    }

    fn valid_join_id(stream: StreamId, request: &KRequest<crate::stream::Body>) -> bool {
        match request {
            KRequest::Join { genesis } => genesis.stream_id() == Ok(stream),
            _ => true,
        }
    }

    fn wal_charge(encoded: usize) -> u64 {
        // A fresh segment has room after the continuation marker and fragment
        // header. Allow an extra segment for a partially used starting segment.
        const SEGMENT_PAYLOAD: u64 = SEGMENT_BYTES - (2 * FRAME_OVERHEAD as u64 + 1);
        let payload = encoded as u64;
        let segments = payload.div_ceil(SEGMENT_PAYLOAD) + 1;
        payload.saturating_add(segments.saturating_mul(4096))
    }

    fn leaf_charge(entries: &[StoredEntry]) -> u64 {
        entries
            .iter()
            .filter(|entry| matches!(entry, Entry::Record(_)))
            .count() as u64
            * LEAF_WORD
    }

    pub(in crate::stream::keeper) fn pending_leaf_budget(images: &Images) -> u64 {
        images
            .values()
            .fold(0u64, |total, image| match &image.meta {
                Life::Live(state) => {
                    let from = state.cut.saturating_sub(image.forgotten.entries) as usize;
                    total.saturating_add(leaf_charge(&image.entries[from.min(image.entries.len())..]))
                }
                _ => total,
            })
    }

    fn role_code(role: Role) -> u8 {
        match role {
            Role::Node => 0,
            Role::Steward => 1,
            Role::Repairer => 2,
            Role::Keeper => 3,
        }
    }

    fn put_name(out: &mut Vec<u8>, name: &str) -> io::Result<()> {
        let len = u8::try_from(name.len()).map_err(|_| invalid("LKKEEP06 scope name too long"))?;
        out.put_u8(len);
        out.put_slice(name.as_bytes());
        Ok(())
    }

    fn get_name(context: &mut &[u8]) -> io::Result<String> {
        if context.is_empty() {
            return Err(invalid("short LKKEEP06 WAL context"));
        }
        let len = context.get_u8() as usize;
        if context.len() < len {
            return Err(invalid("short LKKEEP06 WAL context"));
        }
        let name = std::str::from_utf8(&context[..len])
            .map_err(|_| invalid("invalid LKKEEP06 scope name"))?
            .to_owned();
        context.advance(len);
        Ok(name)
    }

    /// Fixed tail of the logged context after the caller's journal: node,
    /// keeper, keeper key, idle, reserve flag, create floor, `Q_cell` and
    /// the shed flag.
    const CONTEXT_TAIL: usize = 16 + 16 + 32 + 8 + 1 + 8 + 8 + 1 + 8;

    /// The logged context: the caller (key, role, scope, journal, node) and
    /// the keeper inputs `step` read. The segment id is the frame's stream.
    fn encode_context(ctx: &Ctx) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(32 + 1 + 2 * 256 + 17 + CONTEXT_TAIL);
        out.put_slice(&ctx.caller.key);
        out.put_u8(role_code(ctx.caller.role));
        put_name(&mut out, ctx.caller.scope.cell.as_str())?;
        put_name(&mut out, ctx.caller.scope.pool.as_str())?;
        match ctx.caller.journal {
            Some(journal) => {
                out.put_u8(1);
                out.put_u128(journal.0);
            }
            None => out.put_u8(0),
        }
        out.put_u128(ctx.caller.node.0);
        out.put_u128(ctx.keeper.0);
        out.put_slice(&ctx.key);
        out.put_u64(ctx.idle_ms);
        out.put_u8(u8::from(ctx.below_reserve));
        out.put_u64(ctx.create_floor.0);
        out.put_u64(ctx.q_cell_ms);
        out.put_u8(u8::from(ctx.overloaded));
        out.put_u64(ctx.last_masking.0);
        Ok(out)
    }

    fn decode_context(stream: StreamId, mut context: &[u8]) -> io::Result<Ctx> {
        let short = || invalid("short LKKEEP06 WAL context");
        if context.len() < 33 {
            return Err(short());
        }
        let mut key = [0; 32];
        context.copy_to_slice(&mut key);
        let role = match context.get_u8() {
            0 => Role::Node,
            1 => Role::Steward,
            2 => Role::Repairer,
            3 => Role::Keeper,
            _ => return Err(invalid("invalid LKKEEP06 caller role")),
        };
        let cell = CellId::new(get_name(&mut context)?)
            .ok_or_else(|| invalid("invalid LKKEEP06 caller cell"))?;
        let pool = PoolId::new(get_name(&mut context)?)
            .ok_or_else(|| invalid("invalid LKKEEP06 caller pool"))?;
        if context.is_empty() {
            return Err(short());
        }
        let journal = match context.get_u8() {
            0 => None,
            1 if context.len() >= 16 => Some(JournalId(context.get_u128())),
            _ => return Err(invalid("invalid LKKEEP06 caller journal")),
        };
        if context.len() != CONTEXT_TAIL {
            return Err(short());
        }
        let node = NodeId(context.get_u128());
        let keeper = KeeperId(context.get_u128());
        let mut keeper_key = [0; 32];
        context.copy_to_slice(&mut keeper_key);
        let idle_ms = context.get_u64();
        let below_reserve = match context.get_u8() {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid LKKEEP06 reserve flag")),
        };
        let create_floor = Lsn(context.get_u64());
        let q_cell_ms = context.get_u64();
        let overloaded = match context.get_u8() {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid LKKEEP06 shed flag")),
        };
        let last_masking = Lsn(context.get_u64());
        Ok(Ctx {
            caller: Caller {
                key,
                role,
                scope: Scope { cell, pool },
                journal,
                node,
            },
            stream,
            keeper,
            key: keeper_key,
            idle_ms,
            below_reserve,
            create_floor,
            q_cell_ms,
            overloaded,
            last_masking,
        })
    }

    fn encode_operation(
        stream: StreamId,
        request: &KRequest<crate::stream::Body>,
        certified: Option<&Certified>,
        ctx: &Ctx,
    ) -> io::Result<Vec<u8>> {
        let body = codec::encode_wal_request(stream, request, certified)?;
        let context = encode_context(ctx)?;
        Ok(encode_logged(&context, &body))
    }

    fn decode_operation(stream: StreamId, body: Bytes) -> io::Result<LoggedOperation> {
        let (context, request) =
            split_logged(&body).ok_or_else(|| invalid("short LKKEEP06 WAL context"))?;
        let ctx = decode_context(stream, context)?;
        let (request, certified) = codec::decode_wal_request(stream, body.slice_ref(request))?;
        if matches!(request, KRequest::Fetch { .. } | KRequest::Observe { .. }) {
            return Err(invalid("LKKEEP06 WAL contains a read-only request"));
        }
        Ok((request, certified, ctx))
    }
}
#[cfg(not(verus_keep_ghost))]
pub use keeper_kernel::Caller;
#[cfg(not(verus_keep_ghost))]
pub(super) use keeper_kernel::{
    AfterSync, KernelPlan, LedgerForget, RoundInput, Work, apply_replayed, chain_source,
    live_image, node_reply, path_source, pending_leaf_budget, plan_round, read_source,
    readable_image,
};
