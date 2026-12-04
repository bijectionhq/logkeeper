#![feature(proc_macro_hygiene)]

mod laws;
#[path = "../../../src/stream/log/rules.rs"]
mod rules;
#[path = "../../../contract/src/rules.rs"]
mod contract_rules;