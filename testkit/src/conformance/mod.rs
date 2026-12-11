//! Reusable conformance for the log contract (the role traits
//! `logkeeper_contract::{Heads, HeadReads, SegmentReads, Writer, Maintenance, Clock}`): the
//! suite any implementation runs ([`run`] over a [`LogHarness`])
//! and the history recorder and checker behind its export ([`Recorder`],
//! [`Call`], [`check`], at export format [`VERSION`]). A namespace of the test
//! kit's root: `logkeeper_testkit::conformance::run`.

mod log;
mod log_history;

pub use log::{LogHarness, run, run_advances, run_equivocation, run_live_move};
pub use log_history::{Call, Op, Outcome, Recorder, VERSION, check};
