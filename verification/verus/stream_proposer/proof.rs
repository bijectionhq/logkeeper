#![feature(proc_macro_hygiene)]

#[path = "../../../src/stream/proposer/ticket.rs"]
mod production;

#[path = "../../../src/stream/writer/decision.rs"]
mod decision;

mod laws;

fn main() {}
