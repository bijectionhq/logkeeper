#![feature(proc_macro_hygiene)]

pub type Digest = [u8; 32];

#[derive(Clone, Copy)]
pub struct KeeperId(pub u128);

pub enum ProofError {
    Certificate,
    Share,
}

#[path = "../../../history/src/stamp.rs"]
mod production;

mod laws;

fn main() {}
