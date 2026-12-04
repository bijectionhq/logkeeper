#![feature(proc_macro_hygiene)]

mod laws;
#[path = "../../../law/src/segment.rs"]
mod segment;
#[path = "../../../law/src/acceptance.rs"]
mod acceptance;
#[path = "../../../law/src/head.rs"]
mod head;
#[path = "../../../law/src/scale.rs"]
mod scale;
