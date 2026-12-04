//! The keeper's request path: the segment wire decoder, then the keeper's
//! step on every request it decodes (`logkeeper_testkit::fuzzing`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| logkeeper_testkit::fuzzing::run(data));
