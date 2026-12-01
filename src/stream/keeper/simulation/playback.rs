//! Executable input at the simulated transport and disk fault boundary.

use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::network::{Fault, random};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Schedule {
    schema_version: u32,
    suite: String,
    pub seed: u64,
    pub recover_with_quorum: bool,
    events: Vec<Event>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Event {
    id: u64,
    tick_ms: u64,
    #[serde(flatten)]
    step: Step,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Step {
    Send {
        identity: String,
        keeper: String,
        packet_id: u64,
        request_sha256: String,
        request_bytes: usize,
        decision: Decision,
    },
    Deliver {
        packet_id: u64,
        duplicate: bool,
    },
    DropRequest {
        packet_id: u64,
    },
    Reply {
        packet_id: u64,
        dropped: bool,
    },
    Wal {
        packet_id: u64,
        outcome: WalOutcome,
        durable_round_bytes: Vec<usize>,
    },
    Clock {
        name: String,
        advance_ms: u64,
    },
    Control {
        action: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WalOutcome {
    CrashBeforeWrite,
    LostUnsynced,
    Torn,
    Durable,
    CrashAfterSync,
}

#[derive(Default, Serialize)]
pub(super) struct WorkCounts {
    sent: usize,
    request_bytes: usize,
    delivered: usize,
    replies: usize,
    wal_rounds: usize,
    wal_bytes: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Decision {
    pub delivery_ms: u64,
    pub response_ms: u64,
    pub cut: usize,
    pub fault: Option<Fault>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Divergence {
    pub event_id: u64,
    pub expected: String,
    pub actual: String,
}

pub(super) struct Tape {
    schedule: Schedule,
    cursor: usize,
    playing: bool,
    jitter: u64,
    storage: u64,
    first_divergence: Option<Divergence>,
}

impl Schedule {
    pub(super) fn load(path: &Path) -> Self {
        let file = std::fs::File::open(path).expect("open saved schedule");
        let schedule: Self = serde_json::from_reader(file).expect("decode saved schedule");
        assert_eq!(schedule.schema_version, 1);
        assert_eq!(schedule.suite, "logkeeper");
        assert!(!schedule.events.is_empty(), "saved schedule was empty");
        for (index, event) in schedule.events.iter().enumerate() {
            assert_eq!(
                event.id,
                index as u64 + 1,
                "saved event IDs must be contiguous"
            );
            if index != 0 {
                assert!(event.tick_ms >= schedule.events[index - 1].tick_ms);
            }
        }
        schedule
    }

    pub(super) fn write(&self, path: &Path) -> std::io::Result<()> {
        let file = std::fs::File::options()
            .create_new(true)
            .write(true)
            .open(path)?;
        serde_json::to_writer_pretty(file, self)?;
        Ok(())
    }

    pub(super) fn work_counts(&self) -> WorkCounts {
        let mut counts = WorkCounts::default();
        for event in &self.events {
            match &event.step {
                Step::Send { request_bytes, .. } => {
                    counts.sent += 1;
                    counts.request_bytes += request_bytes;
                }
                Step::Deliver { .. } => counts.delivered += 1,
                Step::Reply { .. } => counts.replies += 1,
                Step::Wal {
                    durable_round_bytes,
                    ..
                } => {
                    counts.wal_rounds += durable_round_bytes.len();
                    counts.wal_bytes += durable_round_bytes.iter().sum::<usize>();
                }
                _ => {}
            }
        }
        counts
    }

    pub(super) fn prefix(&self, through: u64) -> Self {
        let mut schedule = self.clone();
        schedule.events.truncate(through as usize);
        schedule
    }
}

impl Tape {
    pub(super) fn record(seed: u64, recover_with_quorum: bool) -> Self {
        Self {
            schedule: Schedule {
                schema_version: 1,
                suite: "logkeeper".to_owned(),
                seed,
                recover_with_quorum,
                events: Vec::new(),
            },
            cursor: 0,
            playing: false,
            jitter: sub_seed(seed, b"packet-delay"),
            storage: sub_seed(seed, b"wal-cut"),
            first_divergence: None,
        }
    }

    pub(super) fn play(schedule: Schedule) -> Self {
        Self {
            schedule,
            cursor: 0,
            playing: true,
            jitter: 0,
            storage: 0,
            first_divergence: None,
        }
    }

    pub(super) fn schedule(&self) -> &Schedule {
        &self.schedule
    }

    pub(super) fn failure(&self) -> Option<&Divergence> {
        self.first_divergence.as_ref()
    }

    pub(super) fn packet(
        &mut self,
        tick_ms: u64,
        identity: String,
        keeper: String,
        packet_id: u64,
        request: &[u8],
        slow: u64,
        armed: Option<Fault>,
    ) -> Decision {
        let decision = if self.playing {
            match self
                .schedule
                .events
                .get(self.cursor)
                .map(|event| &event.step)
            {
                Some(Step::Send { decision, .. }) => *decision,
                _ => self.diverge(format!("send packet {packet_id} to keeper {keeper}")),
            }
        } else {
            let jitter = random(&mut self.jitter);
            Decision {
                delivery_ms: 1 + jitter % 7 + slow,
                response_ms: 1 + (jitter >> 8) % 7 + slow,
                cut: 1 + (random(&mut self.storage) % 120) as usize,
                fault: armed,
            }
        };
        self.step(
            tick_ms,
            Step::Send {
                identity,
                keeper,
                packet_id,
                request_sha256: format!("{:x}", Sha256::digest(request)),
                request_bytes: request.len(),
                decision,
            },
        );
        decision
    }

    /// In playback mode asynchronous effects wait for their saved predecessor.
    /// A step omitted altogether is reported immediately rather than timing out.
    pub(super) fn ready(&mut self, step: &Step) -> bool {
        if !self.playing {
            return true;
        }
        let remaining = &self.schedule.events[self.cursor..];
        if remaining.first().is_some_and(|event| &event.step == step) {
            return true;
        }
        if remaining.iter().any(|event| &event.step == step) {
            return false;
        }
        self.diverge(format!("{step:?}"))
    }

    pub(super) fn step(&mut self, tick_ms: u64, step: Step) {
        let id = self.cursor as u64 + 1;
        let actual = Event { id, tick_ms, step };
        if self.playing {
            if self.schedule.events.get(self.cursor) != Some(&actual) {
                self.diverge(format!("{actual:?}"));
            }
        } else {
            self.schedule.events.push(actual);
        }
        self.cursor += 1;
    }

    pub(super) fn finish(&mut self) {
        assert!(
            self.first_divergence.is_none(),
            "a background transport task diverged from the saved schedule"
        );
        if self.cursor != self.schedule.events.len() {
            self.diverge("end of native history".to_owned());
        }
    }

    pub(super) fn deadline(&mut self) {
        if self.playing && self.cursor < self.schedule.events.len() {
            self.remember_divergence("virtual deadline before saved event".to_owned());
        }
    }

    fn remember_divergence(&mut self, actual: String) -> &Divergence {
        let expected = self.schedule.events.get(self.cursor).map_or_else(
            || "end of saved schedule".to_owned(),
            |event| format!("{event:?}"),
        );
        self.first_divergence.get_or_insert(Divergence {
            event_id: self.cursor as u64 + 1,
            expected,
            actual,
        })
    }

    fn diverge(&mut self, actual: String) -> ! {
        let failure = self.remember_divergence(actual);
        panic!(
            "first saved schedule divergence at {}: expected {}, observed {}",
            failure.event_id, failure.expected, failure.actual
        )
    }
}

fn sub_seed(seed: u64, domain: &[u8]) -> u64 {
    let mut hash = Sha256::new();
    hash.update(b"logkeeper.simulation.v1/");
    hash.update(domain);
    hash.update(seed.to_le_bytes());
    u64::from_le_bytes(hash.finalize()[..8].try_into().unwrap())
}
