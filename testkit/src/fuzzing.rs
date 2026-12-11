//! Fuzzing of the keeper's request path: any in-scope caller reaches the
//! segment wire decoder ([`wire::decode_request`]) and then the keeper's
//! step function ([`Segments::step`]). It lives in the dev-only test kit
//! (the cargo-fuzz target in `fuzz/` depends on it), so normal builds do not
//! contain it.
//!
//! [`run`] reads its input as a sequence of calls, each
//! `caller u8 ‖ elapsed ms u8 ‖ length u16 ‖ body`, against a keeper that
//! already holds a segment with records. Every decoded request is stepped;
//! the reply and every event must round-trip through the wire, and the
//! events, replayed on a second keeper, must rebuild the same segments.
//! Any panic is a finding. [`seeds`] are encoded valid calls, so a fuzzer
//! (or [`mutate`]) starts from requests that reach deep paths.

use logkeeper_contract::Zone;
use logkeeper_contract::Caller;
use logkeeper_keeper::{KeeperIdentity, Segments};
use logkeeper_proto::{Event, SegRequest, SegState};
use logkeeper::sign_seal;
use logkeeper_proto::wire;
use logkeeper_contract::{
    CellId, DbId, DbRef, KeeperId, LOG_FORMAT, Lsn, Member, NodeId, PoolId, Predecessor, Record,
    SegmentGenesis, SegmentId, Signer, chain_base, chain_step,
};

use crate::sealed_fixture;

const QUIET_MS: u64 = 10;
const WRITER: u8 = 1;

fn caller(key: u8) -> Caller {
    Caller {
        key: [key; 32],
        node: logkeeper_contract::NodeId(1),
        scope: logkeeper_contract::Scope {
            cell: CellId::new("c").expect("a cell name"),
            // Callers 0x80 and up are out of scope.
            pool: PoolId::new(if key < 0x80 { "p" } else { "q" }).expect("a pool name"),
        },
        // Out-of-scope callers are also in another storage domain, so no
        // verb class admits them (R88).
        domain: logkeeper_contract::DomainId::new(if key < 0x80 { "domain" } else { "other" }),
    }
}

fn genesis(nonce: u128) -> SegmentGenesis {
    SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: logkeeper_contract::FeedKey::default(),
        db: DbRef {
            cell: CellId::new("c").expect("a cell name"),
            pool: PoolId::new("p").expect("a pool name"),
            db: DbId(1),
        },
        writer: [WRITER; 32],
        writer_node: NodeId(1),
        segment_key: signer().public_key(),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: ["a", "b", "c"]
            .iter()
            .zip(1..)
            .map(|(zone, k)| Member {
                keeper: KeeperId(k),
                zone: Zone::new(*zone).unwrap(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce,
    }
}

fn signer() -> Signer {
    Signer::from_seed(&[WRITER; 32])
}

/// The writer's appends of `batches` from position 1, signed.
fn appends(segment: SegmentId, batches: &[Vec<Record>]) -> Vec<SegRequest> {
    let signer = signer();
    let (mut chain, mut next) = (chain_base(segment), 1);
    batches
        .iter()
        .map(|records| {
            let previous = chain;
            chain = records.iter().fold(chain, |c, r| chain_step(&c, r));
            let at = Lsn(next);
            next += records.len() as u64;
            let last = Lsn(next - 1);
            SegRequest::Append {
                segment,
                at,
                records: records.clone(),
                seal: sign_seal(&signer, segment, last, Lsn(at.0 - 1), previous, chain,
                    crate::fixture_plain_root(last, Lsn(at.0 - 1)), Lsn(last.0 / 2)),
            }
        })
        .collect()
}

fn history() -> Vec<Vec<Record>> {
    let r = |b: &'static [u8]| sealed_fixture(false, b);
    vec![
        vec![r(b"a"), sealed_fixture(true, b"m")],
        vec![r(b"b")],
        vec![r(b"c"), r(b"d")],
    ]
}

/// A keeper holding segment 1 (records 1 and 2) and an empty segment 2,
/// with the events that built it.
fn keeper() -> (Segments, Vec<Event>, [SegmentId; 2]) {
    let mut keeper = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), QUIET_MS, 8);
    let (one, two) = (genesis(1), genesis(2));
    let ids = [one.id(), two.id()];
    let mut events = Vec::new();
    for g in [one, two] {
        events.extend(
            keeper
                .step(&caller(WRITER), 0, 0, SegRequest::Genesis { genesis: g })
                .1,
        );
    }
    let first = appends(ids[0], &history()).remove(0);
    events.extend(keeper.step(&caller(WRITER), 0, 0, first).1);
    (keeper, events, ids)
}

fn shape(state: &SegState) -> (bool, Lsn, Lsn, Lsn) {
    (
        state.is_fenced(),
        state.accepted,
        state.last_masking,
        state.base,
    )
}

/// Runs one fuzz input. Panics only on a finding.
pub fn run(data: &[u8]) {
    let (mut keeper, mut events, _) = keeper();
    let mut now = 0u64;
    let mut rest = data;
    while rest.len() >= 4 {
        let (who, elapsed) = (rest[0], u64::from(rest[1]));
        let len = usize::from(u16::from_be_bytes([rest[2], rest[3]])).min(rest.len() - 4);
        let body = &rest[4..4 + len];
        rest = &rest[4 + len..];
        now += elapsed;
        let Some(request) = wire::decode_request(body) else {
            continue;
        };
        let (reply, stepped) = keeper.step(&caller(who), now, 0, request);
        assert_eq!(wire::decode_reply(&wire::encode_reply(&reply)), Some(reply));
        for event in &stepped {
            assert_eq!(
                wire::decode_event(&wire::encode_event(event)).as_ref(),
                Some(event)
            );
        }
        events.extend(stepped);
    }
    // Replay rebuilds what the steps left (commit and silence are volatile).
    let mut replayed = Segments::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None), QUIET_MS, 8);
    for event in events {
        replayed.replay(event, 0).expect("valid replay event");
    }
    let mut left: Vec<_> = keeper
        .list()
        .into_iter()
        .map(|(id, s)| (id, shape(&s)))
        .collect();
    let mut rebuilt: Vec<_> = replayed
        .list()
        .into_iter()
        .map(|(id, s)| (id, shape(&s)))
        .collect();
    left.sort();
    rebuilt.sort();
    assert_eq!(left, rebuilt);
}

/// One call of [`run`]'s input format.
pub fn call(who: u8, elapsed: u8, request: &SegRequest) -> Vec<u8> {
    frame(who, elapsed, &wire::encode_request(request))
}

fn frame(who: u8, elapsed: u8, body: &[u8]) -> Vec<u8> {
    let len = u16::try_from(body.len()).unwrap_or(u16::MAX);
    let mut out = vec![who, elapsed];
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body[..usize::from(len)]);
    out
}

/// Encoded valid calls, each a seed input, reaching every request kind on
/// both segments, from the writer, an in-scope caller and an outsider.
pub fn seeds() -> Vec<Vec<u8>> {
    let (_, _, [one, two]) = keeper();
    let mut requests = appends(one, &history()).split_off(1);
    let records = history().concat();
    let chain = records
        .iter()
        .fold(chain_base(one), |c, r| chain_step(&c, r));
    // The last batch of `history()`: positions 4 and 5, after 3.
    let previous = records[..3]
        .iter()
        .fold(chain_base(one), |c, r| chain_step(&c, r));
    let seal = sign_seal(&signer(), one, Lsn(records.len() as u64), Lsn(3), previous, chain, crate::fixture_plain_root(Lsn(records.len() as u64), Lsn(3)), Lsn(1));
    requests.extend([
        SegRequest::Beacon { segment: one, seal },
        SegRequest::Fence { segment: one },
        SegRequest::Repair {
            segment: one,
            at: Lsn(3),
            records: records[2..].to_vec(),
            seals: vec![seal],
        },
        SegRequest::Query { segment: one },
        SegRequest::Read {
            segment: one,
            from: Lsn(1),
            max: 16,
        },
        SegRequest::Read {
            segment: two,
            from: Lsn(1),
            max: 16,
        },
        SegRequest::Describe { segment: one },
        SegRequest::Trim {
            segment: one,
            through: Lsn(2),
        },
        SegRequest::Drop { segment: one },
        SegRequest::Fence { segment: two },
        SegRequest::Drop { segment: two },
        SegRequest::Genesis {
            genesis: genesis(3),
        },
    ]);
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for who in [WRITER, 2, 0x90] {
        for request in &requests {
            seeds.push(call(who, 0, request));
        }
        // The whole sequence as one input, with time passing.
        seeds.push(requests.iter().flat_map(|r| call(who, 20, r)).collect());
    }
    seeds
}

/// A small deterministic mutator for the normal test suite: flips, sets,
/// inserts, deletes and splices bytes of `input`, using `random`.
pub fn mutate(input: &[u8], other: &[u8], mut random: impl FnMut() -> u64) -> Vec<u8> {
    let mut out = input.to_vec();
    for _ in 0..1 + random() % 4 {
        let at = if out.is_empty() {
            0
        } else {
            (random() % out.len() as u64) as usize
        };
        match random() % 6 {
            0 if !out.is_empty() => out[at] ^= 1 << (random() % 8),
            1 if !out.is_empty() => out[at] = random() as u8,
            2 => out.insert(at, random() as u8),
            3 if !out.is_empty() => {
                out.remove(at);
            }
            4 if !other.is_empty() => {
                let from = (random() % other.len() as u64) as usize;
                let take = (random() % 16) as usize;
                let end = (from + take).min(other.len());
                out.splice(at..at, other[from..end].iter().copied());
            }
            _ => out.truncate(at),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Gen(u64);
    impl Gen {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    #[test]
    fn the_seeds_decode_and_step() {
        for seed in seeds() {
            run(&seed);
        }
    }

    /// Arbitrary and mutated bytes into the decoder, then the step: never a
    /// panic, replies and events round-trip, replay agrees.
    #[test]
    fn arbitrary_requests_never_panic_the_keeper() {
        let seeds = seeds();
        let mut g = Gen(0x5eed_1234_abcd_0001);
        // `LOGKEEPER_FUZZ_ITERATIONS` raises the count for a longer run.
        let iterations = std::env::var("LOGKEEPER_FUZZ_ITERATIONS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(3_000u64);
        for i in 0..iterations {
            let input = if i.is_multiple_of(5) {
                let len = (g.next() % 96) as usize;
                let body: Vec<u8> = (0..len).map(|_| g.next() as u8).collect();
                // Bare random bytes, as a body and as a raw input.
                let mut input = frame(g.next() as u8, g.next() as u8, &body);
                input.extend(body);
                input
            } else {
                let a = &seeds[(g.next() % seeds.len() as u64) as usize];
                let b = &seeds[(g.next() % seeds.len() as u64) as usize];
                let mut input = mutate(a, b, || g.next());
                if g.next().is_multiple_of(3) {
                    input.extend_from_slice(b);
                }
                input
            };
            run(&input);
        }
    }
}
