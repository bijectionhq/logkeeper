#![feature(proc_macro_hygiene)]

#[path = "../../../src/stream/proposer/ticket.rs"]
mod production;

#[path = "../../../src/stream/proposer/observe.rs"]
mod observe;

mod laws;

fn main() {}
