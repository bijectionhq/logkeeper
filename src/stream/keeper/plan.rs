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

    use crate::stream::{
        keeper::wal::{Delivery, Groups, Output},
        wire::StreamId,
    };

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
        kernel::{Entry, Genesis, IdentityId},
    };
    use tokio::sync::oneshot;

    use crate::stream::keeper::{
        kernel::{self, Ctx, Delta, IdentityClass, KReply, KRequest, Life, ServiceStatus},
        ledger::{LEAF_WORD, LeafFill},
        life::Image,
        sigma::{ActivityImage, Images, StoredEntry},
        wal::{FRAME_OVERHEAD, Output, SEGMENT_BYTES},
        wal_replay::{CONTEXT_BYTES, Entry06, encode_logged, split_logged},
    };
    use crate::stream::{
        codec::invalid,
        kwire::{Certified, Reply, Request, codec},
    };

    pub struct Caller {
        pub identity: IdentityId,
        pub class: IdentityClass,
    }

    pub(in crate::stream::keeper) enum Work {
        Request {
            caller: Caller,
            request: Request,
            response: oneshot::Sender<Reply>,
        },
        Lose(StreamId),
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

    pub(in crate::stream::keeper) struct KernelPlan {
        pub round: RoundPlan<Reply>,
        pub fills: Vec<LeafFill>,
        pub sign: Vec<AfterSync>,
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

    pub(in crate::stream::keeper) fn chain_source(
        image: Option<&Image>,
    ) -> Result<(&Image, &Genesis), ServiceStatus> {
        let image = image.ok_or(ServiceStatus::NotFound)?;
        let genesis = image.genesis().ok_or(ServiceStatus::NotFound)?;
        Ok((image, genesis))
    }

    pub(in crate::stream::keeper) fn read_source(
        image: Option<&Image>,
        from: Lsn,
    ) -> Result<(&Image, Lsn), ServiceStatus> {
        let image = live_image(image)?;
        let Life::Live(state) = &image.meta else {
            unreachable!("checked live image")
        };
        if from < state.floor {
            return Err(ServiceStatus::Trimmed(state.floor));
        }
        Ok((image, state.floor))
    }

    pub(in crate::stream::keeper) fn path_source(
        image: Option<&Image>,
        at: Lsn,
        size: Lsn,
    ) -> Result<&Image, ServiceStatus> {
        let image = live_image(image)?;
        let head = image.committed_cut().0;
        if at.0 == 0 || at > size || size > head {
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
        pub learner_gaps: HashSet<StreamId>,
        #[cfg(feature = "testing")]
        pub outputs: Option<std::sync::Arc<dyn crate::stream::keeper::engine::Outputs>>,
        #[cfg(test)]
        pub sample_idle_once_per_round: bool,
    }

    pub(in crate::stream::keeper) fn plan_round(
        images: &mut Images,
        activity: &mut ActivityImage,
        work: impl IntoIterator<Item = Work>,
        input: RoundInput,
        dispatch: impl Fn(&Images, Request) -> io::Result<Output<Reply>>,
    ) -> io::Result<KernelPlan> {
        let mut plan = KernelPlan {
            round: RoundPlan::default(),
            fills: Vec::new(),
            sign: Vec::new(),
        };
        #[cfg(test)]
        let round_start_activity = input.sample_idle_once_per_round.then(|| activity.clone());
        // A later record-free publication may write leaves for any pending
        // records in the current images. Hold that space before admitting more.
        let mut free = input.free.saturating_sub(pending_leaf_budget(images));
        for next in work {
            let Work::Request {
                caller,
                request,
                response,
            } = next
            else {
                let Work::Lose(stream) = next else {
                    unreachable!()
                };
                free = free.saturating_sub(lose(images, &mut plan.round, stream));
                continue;
            };
            let Request::Kernel {
                stream,
                kernel: req,
                certified,
            } = request
            else {
                let read_stream = match &request {
                    Request::Read { stream, .. } => Some(*stream),
                    _ => None,
                };
                let output = match dispatch(images, request.clone()) {
                    Ok(output) => output,
                    Err(error) => {
                        let Some(stream) = read_stream.filter(|_| material_damaged(&error)) else {
                            return Err(error);
                        };
                        free = free.saturating_sub(lose(images, &mut plan.round, stream));
                        dispatch(images, request)?
                    }
                };
                plan.round.hold(response, output);
                continue;
            };
            let image = images.get(&stream);
            if !valid_join_id(stream, &req) {
                plan.round
                    .hold(response, Output::Reply(Reply::kernel(KReply::InvalidLink)));
                continue;
            }
            let decision_activity = &*activity;
            #[cfg(test)]
            let decision_activity = round_start_activity.as_ref().unwrap_or(decision_activity);
            let ctx = Ctx {
                identity: caller.identity,
                class: caller.class,
                keeper: input.keeper,
                key: input.key,
                idle_ms: decision_activity.idle_ms(stream, input.now),
                below_reserve: false,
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

    #[cfg(feature = "testing")]
    fn without_store(stream: StreamId, logged: Bytes) -> io::Result<Bytes> {
        let Entry06::Operation(body) = Entry06::decode(logged)? else {
            return Err(invalid("LKKEEP06 certificate write requires an Accept"));
        };
        let (request, _, context) = decode_operation(stream, body)?;
        // Replay keeps the same kernel request and the decision to omit its store write.
        encode_operation(stream, &request, None, context).map(Bytes::from)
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

    struct Change(Bytes, Delta<Bytes>, Option<Certified>, Option<LeafFill>);

    fn plan_operation(
        stream: StreamId,
        image: &Image,
        req: KRequest<Bytes>,
        certified: Option<Certified>,
        ctx: Ctx,
        free: u64,
        reserve: u64,
    ) -> Result<(KReply<Bytes>, bool, Option<Change>), PlanError> {
        if matches!(req, KRequest::Fetch { .. } | KRequest::Observe { .. }) {
            let view = image.pack_view();
            let (_, reply, activity) = kernel::step(&image.meta, &view, req, ctx);
            if let KReply::Entries { from, entries } = &reply {
                for (index, entry) in (*from as usize..).zip(entries) {
                    if matches!(
                        entry,
                        journal_history::kernel::Entry::Record(kernel::Record::Payload(_))
                    ) {
                        image.payload(index).map_err(PlanError::Storage)?;
                    }
                }
            }
            return Ok((reply, activity, None));
        }
        let possible_leaves = match &req {
            KRequest::Accept { entries, .. } => leaf_charge(entries),
            _ => 0,
        };
        let mut encoded = encode_operation(stream, &req, certified.as_ref(), ctx)
            .map_err(|_| PlanError::Request)?;
        // The kernel determines whether this Accept actually adds a record. In
        // particular, a retry, an empty publication or a new link may use reserve.
        let below = !reserve_admits(
            true,
            free,
            reserve,
            wal_charge(encoded.len()).saturating_add(possible_leaves),
        );
        encoded[CONTEXT_BYTES] = u8::from(below);
        let logged = Bytes::from(encoded);
        let decoded = Entry06::decode(logged.clone()).map_err(PlanError::Codec)?;
        let Entry06::Operation(body) = decoded else {
            unreachable!("encoded an operation")
        };
        let operation = decode_operation(stream, body).map_err(PlanError::Codec)?;
        let expected_ctx = Ctx {
            below_reserve: below,
            ..ctx
        };
        if operation != (req, certified, expected_ctx) {
            return Err(PlanError::Codec(invalid(
                "LKKEEP06 WAL operation failed its round trip",
            )));
        }
        let (delta, reply, activity, certified) =
            step_logged(image, stream, operation, ctx.keeper).map_err(PlanError::Storage)?;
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

    pub(in crate::stream::keeper) fn apply_replayed(
        keeper: KeeperId,
        images: &mut Images,
        stream: StreamId,
        entry: Entry06,
    ) -> io::Result<()> {
        let image = images.entry(stream).or_default();
        if matches!(image.meta, Life::Gone) {
            return Ok(());
        }
        let Entry06::Operation(body) = entry else {
            image.lose();
            return Ok(());
        };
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

    type LoggedOperation = (KRequest<Bytes>, Option<Certified>, Ctx);

    fn step_logged(
        image: &Image,
        stream: StreamId,
        (request, certified, context): LoggedOperation,
        keeper: KeeperId,
    ) -> io::Result<(Delta<Bytes>, KReply<Bytes>, bool, Option<Certified>)> {
        if context.keeper != keeper || !valid_join_id(stream, &request) {
            return Err(invalid(
                "LKKEEP06 WAL operation does not match its keeper or stream",
            ));
        }
        let view = image.pack_view();
        let (delta, reply, activity) = kernel::step(&image.meta, &view, request, context);
        view.check()?;
        Ok((delta, reply, activity, certified))
    }

    fn valid_join_id(stream: StreamId, request: &KRequest<Bytes>) -> bool {
        match request {
            KRequest::Join { genesis, .. } => genesis.stream_id() == Ok(stream),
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
                    total.saturating_add(leaf_charge(&image.entries[state.cut as usize..]))
                }
                _ => total,
            })
    }

    fn encode_operation(
        stream: StreamId,
        request: &KRequest<Bytes>,
        certified: Option<&Certified>,
        ctx: Ctx,
    ) -> io::Result<Vec<u8>> {
        let body = codec::encode_wal_request(stream, request, certified)?;
        body.len()
            .checked_add(CONTEXT_BYTES + 1)
            .ok_or_else(|| invalid("LKKEEP06 request length overflows"))?;
        let mut context = [0; CONTEXT_BYTES];
        let mut out = context.as_mut_slice();
        out.put_u8(match ctx.class {
            IdentityClass::Client => 0,
            IdentityClass::Writer => 1,
            IdentityClass::Repairer => 2,
        });
        out.put_slice(&ctx.identity);
        out.put_u128(ctx.keeper.0);
        out.put_slice(&ctx.key);
        out.put_u64(ctx.idle_ms);
        out.put_u8(u8::from(ctx.below_reserve));
        Ok(encode_logged(&context, &body))
    }

    fn decode_operation(stream: StreamId, body: Bytes) -> io::Result<LoggedOperation> {
        let (mut context, request) =
            split_logged(&body).ok_or_else(|| invalid("short LKKEEP06 WAL context"))?;
        let class = match context.get_u8() {
            0 => IdentityClass::Client,
            1 => IdentityClass::Writer,
            2 => IdentityClass::Repairer,
            _ => return Err(invalid("invalid LKKEEP06 caller class")),
        };
        let mut identity = [0; 32];
        context.copy_to_slice(&mut identity);
        let keeper = KeeperId(context.get_u128());
        let mut key = [0; 32];
        context.copy_to_slice(&mut key);
        let idle_ms = context.get_u64();
        let below_reserve = match context.get_u8() {
            0 => false,
            1 => true,
            _ => return Err(invalid("invalid LKKEEP06 reserve flag")),
        };
        let ctx = Ctx {
            identity,
            class,
            keeper,
            key,
            idle_ms,
            below_reserve,
        };
        let (request, certified) = codec::decode_wal_request(stream, body.slice_ref(request))?;
        if matches!(request, KRequest::Fetch { .. } | KRequest::Observe { .. }) {
            return Err(invalid("LKKEEP06 WAL contains a read-only request"));
        }
        Ok((request, certified, ctx))
    }

    #[cfg(test)]
    mod planner_tests {
        use super::*;
        use journal_history::{
            Lsn,
            kernel::{Ballot, Guard, Tenure},
        };

        #[test]
        fn wal_preserves_guard_and_context_and_rejects_wrong_routing() -> io::Result<()> {
            let stream = StreamId(3);
            let b = Ballot {
                epoch: 5,
                identity: [7; 32],
                proposal: 11,
                tenure: Tenure::Writer,
            };
            let ctx = Ctx {
                identity: b.identity,
                class: IdentityClass::Writer,
                keeper: KeeperId(1),
                key: [13; 32],
                idle_ms: 4200,
                below_reserve: true,
            };
            let requests = [
                KRequest::Promise {
                    b,
                    guard: Guard::Quiet { ms: 4600 },
                },
                KRequest::Accept {
                    b,
                    start: 17,
                    entries: vec![Entry::Record(kernel::Record::Payload(Bytes::from_static(
                        b"logged payload",
                    )))],
                    cut: 15,
                    floor: Lsn(4),
                },
                KRequest::Trim {
                    b,
                    through: Lsn(11),
                },
                KRequest::Discard { b },
            ];
            for request in requests {
                let Entry06::Operation(bytes) =
                    Entry06::decode(Bytes::from(encode_operation(stream, &request, None, ctx)?))?
                else {
                    unreachable!("encoded an operation")
                };
                assert!(decode_operation(StreamId(4), bytes.clone()).is_err());
                assert!(decode_operation(stream, bytes.slice(..bytes.len() - 1)).is_err());
                assert_eq!(decode_operation(stream, bytes)?, (request, None, ctx));
            }
            Ok(())
        }

        #[test]
        fn control_nd21_planner() -> io::Result<()> {
            use crate::stream::keeper::kernel::Sigma;
            use journal_history::{
                JournalId,
                kernel::{Entry, Genesis, Link, LinkKind, Member, Params, QUIET_MIN_MS},
            };
            let keeper = KeeperId(1);
            let writer = Ballot {
                epoch: 1,
                identity: [7; 32],
                proposal: 1,
                tenure: Tenure::Writer,
            };
            let repairer = Ballot {
                epoch: 2,
                identity: [8; 32],
                proposal: 2,
                tenure: Tenure::Custody,
            };
            let genesis = Genesis {
                journal: JournalId(1),
                creator: writer.identity,
                nonce: 31,
                roster_at: Lsn(1),
                params: Params {
                    n: 3,
                    quiet_ms: QUIET_MIN_MS,
                    quota_bytes: 4096,
                    max_record_bytes: 1024,
                    max_batch_bytes: 1024,
                },
                members: (1..=3)
                    .map(|id| {
                        (
                            Member {
                                keeper: KeeperId(id),
                                key: [id as u8; 32],
                            },
                            format!("zone-{id}"),
                        )
                    })
                    .collect(),
            };
            let stream = genesis.stream_id().unwrap();
            let custody_promise = KRequest::Promise {
                b: repairer,
                guard: Guard::None,
            };
            let original = Image {
                meta: Life::Live(Sigma {
                    genesis,
                    promised: Some(writer),
                    synced: Some(writer),
                    cut: 1,
                    floor: Lsn(1),
                }),
                entries: vec![Entry::Link(Link {
                    epoch: writer.epoch,
                    at: Lsn(0),
                    kind: LinkKind::Seal {
                        proposal: writer.proposal,
                        tenure: writer.tenure,
                    },
                })],
                ..Image::default()
            };
            let mut images = Images::from([(stream, original.clone())]);
            let mut activity = ActivityImage::recovered([stream], 0);
            let (first, _first_reply) = oneshot::channel();
            let (second, _second_reply) = oneshot::channel();
            let work = [
                Work::Request {
                    caller: Caller {
                        identity: writer.identity,
                        class: IdentityClass::Writer,
                    },
                    request: Request::kernel(
                        stream,
                        KRequest::Accept {
                            b: writer,
                            start: 1,
                            entries: vec![Entry::Record(kernel::Record::Payload(
                                Bytes::from_static(b"x"),
                            ))],
                            cut: 2,
                            floor: Lsn(1),
                        },
                    ),
                    response: first,
                },
                Work::Request {
                    caller: Caller {
                        identity: repairer.identity,
                        class: IdentityClass::Repairer,
                    },
                    request: Request::kernel(stream, custody_promise.clone()),
                    response: second,
                },
            ];
            let now = QUIET_MIN_MS * 2;
            let round_start_idle_ms = activity.idle_ms(stream, now);
            let plan = plan_round(
                &mut images,
                &mut activity,
                work,
                RoundInput {
                    now,
                    free: 1 << 20,
                    reserve: 1 << 18,
                    keeper,
                    key: [1; 32],
                    learner_gaps: HashSet::new(),
                    #[cfg(feature = "testing")]
                    outputs: None,
                    sample_idle_once_per_round: false,
                },
                |_, _| unreachable!(),
            )?;
            let held = |index: usize| &plan.round.deliveries[index].as_ref().unwrap().output;
            assert!(matches!(
                held(0),
                Output::Reply(Reply::Kernel {
                    kernel: KReply::Accepted { len: 2 },
                    ..
                })
            ));
            assert!(matches!(
                held(1),
                Output::Reply(Reply::Kernel {
                    kernel: KReply::Active { .. },
                    ..
                })
            ));
            assert_eq!(activity.idle_ms(stream, now), 0);
            assert_eq!(plan.round.entries.len(), 1);

            // Sampling once at round start would grant the competing ballot
            // even though the accepted record has renewed the writer's tenure.
            let stale_ctx = Ctx {
                identity: repairer.identity,
                class: IdentityClass::Repairer,
                keeper,
                key: [1; 32],
                idle_ms: round_start_idle_ms,
                below_reserve: false,
            };
            let (_, stale_reply, _, _) = step_logged(
                &images[&stream],
                stream,
                (custody_promise, None, stale_ctx),
                keeper,
            )?;
            assert!(matches!(stale_reply, KReply::Promised { .. }));

            let mut replayed = Images::from([(stream, original)]);
            for (stream, bytes) in plan.round.entries {
                apply_replayed(keeper, &mut replayed, stream, Entry06::decode(bytes)?)?;
            }
            assert_eq!(replayed[&stream].meta, images[&stream].meta);
            assert_eq!(replayed[&stream].entries, images[&stream].entries);
            Ok(())
        }
    }
}
#[cfg(not(verus_keep_ghost))]
pub use keeper_kernel::Caller;
#[cfg(not(verus_keep_ghost))]
pub(super) use keeper_kernel::{
    AfterSync, KernelPlan, RoundInput, Work, apply_replayed, chain_source, live_image, node_reply,
    path_source, pending_leaf_budget, plan_round, read_source,
};
