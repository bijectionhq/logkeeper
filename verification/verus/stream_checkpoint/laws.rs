use super::checkpoint_bytes::{checkpoint_step, life_row_tag};
use vstd::prelude::*;

verus! {
    fn checkpoint_machine_retire_after_index(stage: u8, event: u8) {
        let next = checkpoint_step(stage, event);
        assert(next == Some(5u8) <==> stage == 4 && event == 4);
        assert(next == Some(0u8) <==> stage == 5 && event == 5);
    }

    fn snapshot_life_tag_identity(tag: u8) {
        let encoded = life_row_tag(tag);
        if let Some(tag) = encoded {
            let decoded = life_row_tag(tag);
            assert(decoded == encoded);
        }
        assert(encoded.is_some() <==> tag <= 2);
    }
}
