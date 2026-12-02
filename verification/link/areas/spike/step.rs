use vstd::prelude::*;

pub struct Batch {
    pub records: Vec<[u8; 32]>,
    pub floor: u128,
}

pub enum Request {
    Keep { batch: Batch },
    Reset,
}

pub struct Tag(pub u128);

pub type Digest = [u8; 32];

#[verus_spec(out => ensures out@ == match req {
    Request::Keep { batch } => if epoch >= batch.floor { batch.records@ } else { Seq::empty() },
    Request::Reset => Seq::empty(),
})]
pub fn step(req: Request, epoch: u128) -> Vec<[u8; 32]> {
    match req {
        Request::Keep { batch } => {
            if epoch >= batch.floor {
                batch.records
            } else {
                Vec::new()
            }
        }
        Request::Reset => Vec::new(),
    }
}

verus! {

pub uninterp spec fn mark(tag: u128) -> u128;

pub open spec fn mark_tag(tag: Tag) -> u128 {
    mark(tag.0)
}

pub open spec fn scored_requests(
    entries: Seq<(u128, Digest)>,
    overrides: Map<u128, u128>,
) -> Seq<(u128, Digest)> {
    Seq::new(entries.len(), |i: int| {
        let (tag, digest) = entries[i];
        let score = if overrides.contains_key(tag) {
            overrides[tag]
        } else {
            mark_tag(Tag(tag))
        };
        (score, digest)
    })
}

}

fn main() {}
