//! Reusable conformance for the log contract (`logkeeper_contract::LogApi`):
//! the suite any `LogApi` implementation runs ([`run`] over a [`LogHarness`])
//! and the history recorder and checker behind its export ([`Recorder`],
//! [`Call`], [`check`], at export format [`VERSION`]). A namespace of the test
//! kit's root: `logkeeper_testkit::conformance::run`.

mod log;
mod log_history;

pub use log::{LogHarness, run};
pub use log_history::{Call, Op, Outcome, Recorder, VERSION, check};
