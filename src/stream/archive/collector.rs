//! The archive collector: the retention law (README §B.4, EG13 / CO-12).
//!
//! - `records` slices are deleted once wholly below the log floor: every
//!   position they hold was trimmed, so no RTDB replay, install or backward
//!   read reaches them.
//! - A hint is deleted once a later hint's base is below the floor: its
//!   segment lies wholly below the floor, so it is forgotten or about to be,
//!   and the later hint already serves every walk. The newest hint is kept.
//! - `leaves`, terminals and `root` are the signed history (G10) and stay
//!   while the log lives. Nothing here deletes them.

use std::io;

use journal_history::{Lsn, StreamId};

use super::Archive;
use super::names::{SliceKind, hint_name, parse_slice, slice_prefix};

impl Archive {
    /// Applies the retention law to `log` given its floor (first retained
    /// position). Segments are found from the root and the hints.
    pub async fn collect(&self, log: StreamId, floor: Lsn) -> io::Result<()> {
        let hints = self.hint_names(log).await?;
        let mut segments: Vec<StreamId> = hints.iter().map(|(_, segment)| *segment).collect();
        if let Some(root) = self.root(log).await?
            && let Ok(id) = root.stream_id()
        {
            segments.push(id);
        }
        for segment in segments {
            self.collect_segment(log, segment, floor).await?;
        }
        // `hints` is in descending base: keep the newest, and any hint whose
        // successor hint is not yet below the floor.
        for pair in hints.windows(2) {
            let (newer_base, _) = pair[0];
            let (base, segment) = pair[1];
            if newer_base < floor {
                self.store.delete(&hint_name(log, base, segment)).await?;
            }
        }
        Ok(())
    }

    /// Deletes `segment`'s `records` slices that end below `floor`.
    pub async fn collect_segment(
        &self,
        log: StreamId,
        segment: StreamId,
        floor: Lsn,
    ) -> io::Result<()> {
        let done = self
            .state
            .lock()
            .uploads
            .get(&segment)
            .map_or(Lsn(0), |upload| upload.collected);
        if floor <= done {
            return Ok(());
        }
        let prefix = slice_prefix(log, segment, SliceKind::Records);
        for key in self.store.list(&prefix).await? {
            let Some(name) = parse_slice(&prefix, &key) else {
                continue;
            };
            if name.from >= floor {
                break;
            }
            if name.to < floor {
                self.store.delete(&key).await?;
            }
        }
        if let Some(upload) = self.state.lock().uploads.get_mut(&segment) {
            upload.collected = upload.collected.max(floor);
        }
        Ok(())
    }
}
