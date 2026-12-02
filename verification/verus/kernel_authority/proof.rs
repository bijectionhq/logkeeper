#![feature(proc_macro_hygiene)]

#[derive(Clone, Copy)]
pub struct Lsn(pub u64);

#[path = "../../../history/src/kernel/authority.rs"]
mod production;

mod laws;

fn main() {}
