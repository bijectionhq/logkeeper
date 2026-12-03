//! The keeper's request path: the segment wire decoder, then the keeper's
//! step on every request it decodes (`logkeeper::stream::log::fuzzing`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| logkeeper::stream::log::fuzzing::run(data));
