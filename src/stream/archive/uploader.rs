//! The uploader and the confirm step (annex 2 §2.7, EA3′, D8).
//!
//! Per hosted segment, one pass:
//! 0. **Disposed logs.** Nothing is written for a log whose archive the
//!    collector disposed (`collector.rs`): on first sight of a segment whose
//!    committed terminal is `End{dispose: true}`, a log with no root attempt
//!    left is taken as disposed.
//! 1. **Hint.** A successor holding a committed entry advances the log's
//!    hint register (`register.rs`); keepers are its only writer (R6).
//! 2. **Confirm.** Slices already in the archive that start at the confirmed
//!    cut are read and compared with this keeper's own committed bytes;
//!    any matching object counts, whoever uploaded it (CS-F4).
//! 3. **Upload.** If nothing matched, the slice `may_upload` allows is
//!    uploaded create-only by the first-ranked member, by the others after
//!    their follower delays. A `Created` put confirms (EA3′); an `Exists`
//!    put is read back and compared.
//! 4. **Terminal.** Once leaves are confirmed through a committed terminal,
//!    the terminal object (links at the terminal position with a
//!    certificate covering the terminal) is uploaded or confirmed.
//!
//! No step checks a signature (X1); the keeper trusts only its own bytes.

use std::io;
use std::time::Instant;

use bytes::Bytes;
use futures::StreamExt as _;
use journal_history::attest::{Certificate, Leaf, Link as Envelope};
use journal_history::{Lsn, StreamId};

use crate::stream::{Body, keeper::SegmentSource};

use super::names::{
    SliceKind, content_tag, parse_slice, parse_terminal, slice_cursor, slice_name, slice_prefix,
    terminal_name, terminal_prefix,
};
use super::object::{
    self, decode_leaves, decode_records, decode_terminal, encode_leaves, encode_records,
    encode_terminal, leaves_content, records_content, terminal_content,
};
use super::plan::{
    CommittedView, MAX_SLICE_BYTES, disposal_granted, effective_rank, envelopes, may_upload,
    slice_links, terminal_links, upload_rank,
};
use super::store::Put;
use super::{Archive, Upload, invalid};

/// The source a pass reads from: lane A's keeper shell.
type Source<'a> = &'a (dyn SegmentSource + Sync);

impl Archive {
    /// One uploader pass over `segments` (the segments this keeper hosts).
    /// Returns each segment's confirmed cut after the pass. Errors on one
    /// segment do not stop the others; the first is returned only if no
    /// segment made progress.
    pub async fn run_uploads(
        &self,
        source: Source<'_>,
        segments: &[StreamId],
    ) -> io::Result<Vec<(StreamId, Lsn)>> {
        self.me()?;
        let results: Vec<_> = futures::stream::iter(segments.iter().copied())
            .map(|segment| async move { (segment, self.upload_segment(source, segment).await) })
            .buffer_unordered(self.config.parallel.max(1))
            .collect()
            .await;
        let mut cuts = Vec::with_capacity(results.len());
        let mut first_error = None;
        for (segment, result) in results {
            match result {
                Ok(Some(cut)) => cuts.push((segment, cut)),
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                    cuts.push((segment, self.confirmed(segment).await));
                }
            }
        }
        match first_error {
            Some(error) if cuts.iter().all(|(_, cut)| cut.0 == 0) => Err(error),
            _ => Ok(cuts),
        }
    }

    async fn upload_segment(&self, source: Source<'_>, segment: StreamId) -> io::Result<Option<Lsn>> {
        let Some(view) = source.committed(segment) else {
            return Ok(None);
        };
        let log = view.genesis.log_id();
        let me = self.me()?;
        let start = view.base.max(view.forgotten);
        let (upload, fresh) = {
            let mut state = self.state.lock();
            let fresh = !state.uploads.contains_key(&segment);
            let upload = state.uploads.entry(segment).or_insert_with(|| Upload {
                confirmed: start,
                terminal: false,
                hinted: false,
                waiting: None,
            });
            // A forget below the cut implies it was confirmed (forget_leaves
            // requires it), including across a restart.
            upload.confirmed = upload.confirmed.max(start);
            (upload.clone(), fresh)
        };

        // A disposed log's archive stays gone. The collector deletes root
        // attempts before the `End` terminal, so on first sight (after a
        // restart, say) no root attempt means a disposal at least reached
        // its last steps.
        if self.disposed(log) {
            return Ok(Some(upload.confirmed));
        }
        if fresh
            && disposal_granted(view.terminal.as_ref())
            && self.root_attempts(log).await?.is_empty()
        {
            self.mark_disposed(log);
            return Ok(Some(upload.confirmed));
        }

        if view.genesis.prev.is_some() && view.witnessed() && !upload.hinted {
            self.advance_hint(log, &view.genesis).await?;
            self.update(segment, |upload| upload.hinted = true);
        }

        let links = envelopes(segment, &view.genesis, &view.links)
            .map_err(|_| invalid("unencodable committed links"))?;
        let mut confirmed = upload.confirmed;
        loop {
            confirmed = self
                .confirm_existing(source, log, segment, &view, &links, confirmed)
                .await?;
            let rank = upload_rank(&view.genesis, segment, confirmed, me).unwrap_or(usize::MAX);
            let waited = self.waited(segment, confirmed);
            let rank = effective_rank(rank, waited, view.terminal.is_some());
            let Some((from, to)) = may_upload(&view, confirmed, rank) else {
                break;
            };
            match self
                .upload_slice(source, log, segment, &view, &links, from, to)
                .await?
            {
                Some(to) => confirmed = self.advance(segment, to),
                None => break,
            }
        }

        if let Some(terminal) = &view.terminal
            && confirmed >= terminal.at
            && !upload.terminal
            && self
                .confirm_terminal(source, log, segment, terminal.at, &links)
                .await?
        {
            self.update(segment, |upload| upload.terminal = true);
        }
        Ok(Some(confirmed))
    }

    fn update(&self, segment: StreamId, change: impl FnOnce(&mut Upload)) {
        if let Some(upload) = self.state.lock().uploads.get_mut(&segment) {
            change(upload);
        }
    }

    /// Raises the confirmed cut monotonically; returns the new cut.
    fn advance(&self, segment: StreamId, to: Lsn) -> Lsn {
        let mut state = self.state.lock();
        let upload = state.uploads.get_mut(&segment).expect("segment registered");
        upload.confirmed = upload.confirmed.max(to);
        upload.waiting = None;
        upload.confirmed
    }

    /// Follower delays elapsed while waiting for the slice at `from`.
    fn waited(&self, segment: StreamId, from: Lsn) -> u32 {
        let mut state = self.state.lock();
        let Some(upload) = state.uploads.get_mut(&segment) else {
            return 0;
        };
        match upload.waiting {
            Some((at, since)) if at == from => {
                let delay = self.config.follower_delay.as_millis().max(1);
                u32::try_from(since.elapsed().as_millis() / delay).unwrap_or(u32::MAX)
            }
            _ => {
                upload.waiting = Some((from, Instant::now()));
                0
            }
        }
    }

    /// Advances `confirmed` over existing slices that start at it and match
    /// this keeper's own committed bytes.
    async fn confirm_existing(
        &self,
        source: Source<'_>,
        log: StreamId,
        segment: StreamId,
        view: &CommittedView,
        links: &[Envelope],
        mut confirmed: Lsn,
    ) -> io::Result<Lsn> {
        let prefix = slice_prefix(log, segment, SliceKind::Leaves);
        let keys = self
            .store
            .list_after(&prefix, &slice_cursor(log, segment, SliceKind::Leaves, confirmed))
            .await?;
        let mut names: Vec<_> = keys
            .iter()
            .filter_map(|key| {
                parse_slice(log, segment, SliceKind::Leaves, key).map(|name| (name, key))
            })
            .filter(|(name, _)| name.to <= view.cut)
            .collect();
        // Longest jump first among slices starting at the cut.
        names.sort_by(|(a, _), (b, _)| a.from.cmp(&b.from).then(b.to.cmp(&a.to)));
        loop {
            let mut advanced = false;
            for (name, key) in names.iter().filter(|(name, _)| name.from == confirmed) {
                let Some(bytes) = self.store.get(key).await? else {
                    continue;
                };
                let Some((slice, content)) = decode_leaves(&bytes) else {
                    continue;
                };
                if content_tag(&content) != name.tag
                    || slice.segment != segment
                    || slice.from != name.from
                    || slice.to != name.to
                {
                    continue;
                }
                let own = source.leaves(segment, slice.from, slice.to)?;
                if own != slice.leaves || slice_links(links, slice.from, slice.to) != slice.links {
                    continue;
                }
                if !self
                    .confirm_records(source, log, segment, view, slice.from, slice.to)
                    .await?
                {
                    continue;
                }
                confirmed = self.advance(segment, slice.to);
                advanced = true;
                break;
            }
            if !advanced {
                return Ok(confirmed);
            }
        }
    }

    /// Records over `(from, to]` above this keeper's floor are archived: a
    /// records slice for the same range holds each of them byte-identical.
    /// Uploads this keeper's own records slice if none does.
    async fn confirm_records(
        &self,
        source: Source<'_>,
        log: StreamId,
        segment: StreamId,
        view: &CommittedView,
        from: Lsn,
        to: Lsn,
    ) -> io::Result<bool> {
        let own = source.records(segment, from, to)?;
        let own: Vec<_> = own.into_iter().filter(|(at, _)| *at >= view.floor).collect();
        if own.is_empty() {
            return Ok(true);
        }
        let prefix = slice_prefix(log, segment, SliceKind::Records);
        let keys = self
            .store
            .list_after(&prefix, &slice_cursor(log, segment, SliceKind::Records, from))
            .await?;
        // Records slices are log-wide, in position order: stop past `from`.
        for key in &keys {
            let Some(name) = parse_slice(log, segment, SliceKind::Records, key) else {
                continue;
            };
            if name.from > from {
                break;
            }
            if name.segment != segment || name.from != from || name.to != to {
                continue;
            }
            if let Some(bytes) = self.store.get(key).await?
                && records_match(&bytes, name.tag, segment, from, to, &own)
            {
                return Ok(true);
            }
        }
        self.put_records(log, segment, from, to, &own).await
    }

    async fn put_records(
        &self,
        log: StreamId,
        segment: StreamId,
        from: Lsn,
        to: Lsn,
        records: &[(Lsn, Body)],
    ) -> io::Result<bool> {
        let content =
            records_content(segment, from, to, records).ok_or_else(|| invalid("records slice too large"))?;
        let encoded = encode_records(&content).ok_or_else(|| invalid("records slice too large"))?;
        let key = slice_name(log, segment, SliceKind::Records, from, to, &encoded.content);
        self.put_confirmed(&key, encoded.bytes, |bytes| {
            records_match(bytes, content_tag(&encoded.content), segment, from, to, records)
        })
        .await
    }

    /// Creates `key` with `bytes`; on `Exists`, reads back and applies `same`.
    async fn put_confirmed(
        &self,
        key: &str,
        bytes: Bytes,
        same: impl Fn(&[u8]) -> bool,
    ) -> io::Result<bool> {
        match self.store.put_create_only(key, bytes).await? {
            Put::Created => Ok(true),
            Put::Exists => Ok(self
                .store
                .get(key)
                .await?
                .is_some_and(|existing| same(&existing))),
        }
    }

    /// Uploads `(from, to']` for the highest certificate `to' <= to`, records
    /// first, then leaves. Returns the confirmed end, or `None` if no slice
    /// could be confirmed now.
    #[allow(clippy::too_many_arguments)]
    async fn upload_slice(
        &self,
        source: Source<'_>,
        log: StreamId,
        segment: StreamId,
        view: &CommittedView,
        links: &[Envelope],
        from: Lsn,
        to: Lsn,
    ) -> io::Result<Option<Lsn>> {
        let Some((certificate, to)) = certificate_in(source, segment, from, to)
            .or_else(|| certificate_in(source, segment, from, view.certified.min(view.cut)))
        else {
            return Ok(None);
        };
        // Fit the records body; shrink to an earlier certificate if needed.
        let (certificate, to, records) =
            match fit_records(source, segment, view, from, certificate, to)? {
                Some(fitted) => fitted,
                None => return Ok(None),
            };
        if !records.is_empty() && !self.put_records(log, segment, from, to, &records).await? {
            return Ok(None);
        }
        let leaves = source.leaves(segment, from, to)?;
        if leaves.len() as u64 != to.0 - from.0 {
            return Err(invalid("keeper leaves do not cover the slice"));
        }
        let slice_links = slice_links(links, from, to);
        let content = leaves_content(segment, from, to, &leaves, &slice_links)
            .ok_or_else(|| invalid("leaves slice too large"))?;
        let encoded =
            encode_leaves(&content, &certificate).ok_or_else(|| invalid("leaves slice too large"))?;
        let key = slice_name(log, segment, SliceKind::Leaves, from, to, &encoded.content);
        let confirmed = self
            .put_confirmed(&key, encoded.bytes, |bytes| {
                leaves_match(bytes, content_tag(&encoded.content), segment, from, to, &leaves, &slice_links)
            })
            .await?;
        Ok(confirmed.then_some(to))
    }

    /// Uploads or confirms the terminal object: links at `at` through a
    /// certificate covering the terminal link.
    async fn confirm_terminal(
        &self,
        source: Source<'_>,
        log: StreamId,
        segment: StreamId,
        at: Lsn,
        links: &[Envelope],
    ) -> io::Result<bool> {
        let Some(terminal_index) = links
            .iter()
            .find(|link| link.entry.at == at && is_terminal(link))
            .map(|link| link.index)
        else {
            return Ok(false);
        };
        let Some(certificate) = source.certificate(segment, at) else {
            return Ok(false);
        };
        let statement = certificate.statement;
        if statement.stream != segment || statement.size != at.0 || statement.link < terminal_index {
            return Ok(false);
        }
        let carried = terminal_links(links, at, statement.link);
        if carried.last().map(|link| link.index) != Some(statement.link) {
            return Ok(false);
        }
        let content =
            terminal_content(segment, at, &carried).ok_or_else(|| invalid("terminal too large"))?;
        let own_tag = content_tag(&object::sha256(&content));

        // Any existing terminal object whose content equals ours counts.
        let prefix = terminal_prefix(log, segment);
        for key in self.store.list(&prefix).await? {
            if parse_terminal(log, segment, &key) != Some(own_tag) {
                continue;
            }
            if let Some(bytes) = self.store.get(&key).await?
                && terminal_matches(&bytes, own_tag, &content)
            {
                return Ok(true);
            }
        }
        let encoded =
            encode_terminal(&content, &certificate).ok_or_else(|| invalid("terminal too large"))?;
        let key = terminal_name(log, segment, &encoded.content);
        self.put_confirmed(&key, encoded.bytes, |bytes| terminal_matches(bytes, own_tag, &content))
            .await
    }
}

fn is_terminal(link: &Envelope) -> bool {
    use journal_history::kernel::LinkKind;
    matches!(link.entry.kind, LinkKind::Extend { .. } | LinkKind::End { .. })
}

/// The highest stored certificate in `(from, to]` for `segment`.
fn certificate_in(
    source: Source<'_>,
    segment: StreamId,
    from: Lsn,
    to: Lsn,
) -> Option<(Certificate, Lsn)> {
    let certificate = source.certificate(segment, to)?;
    let size = Lsn(certificate.statement.size);
    (certificate.statement.stream == segment && size > from && size <= to)
        .then_some((certificate, size))
}

/// A records slice that fits: its certificate, its end and its records.
type Fitted = (Certificate, Lsn, Vec<(Lsn, Body)>);

/// Shrinks `(from, to]` to an earlier certificate until its records above
/// the floor fit `MAX_SLICE_BYTES`. A single over-budget position is
/// uploaded alone.
fn fit_records(
    source: Source<'_>,
    segment: StreamId,
    view: &CommittedView,
    from: Lsn,
    mut certificate: Certificate,
    mut to: Lsn,
) -> io::Result<Option<Fitted>> {
    loop {
        let records: Vec<_> = source
            .records(segment, from, to)?
            .into_iter()
            .filter(|(at, _)| *at >= view.floor)
            .collect();
        let size: usize = records.iter().map(|(_, record)| record.len()).sum();
        if size <= MAX_SLICE_BYTES || to.0 == from.0 + 1 {
            return Ok(Some((certificate, to, records)));
        }
        let half = Lsn(from.0 + (to.0 - from.0) / 2);
        match certificate_in(source, segment, from, half) {
            Some((earlier, size)) => {
                certificate = earlier;
                to = size;
            }
            None => return Ok(Some((certificate, to, records))),
        }
    }
}

fn leaves_match(
    bytes: &[u8],
    tag: u128,
    segment: StreamId,
    from: Lsn,
    to: Lsn,
    leaves: &[Leaf],
    links: &[Envelope],
) -> bool {
    decode_leaves(bytes).is_some_and(|(slice, content)| {
        content_tag(&content) == tag
            && slice.segment == segment
            && slice.from == from
            && slice.to == to
            && slice.leaves == leaves
            && slice.links == links
    })
}

/// Each own record (all at or above this keeper's floor) is present with
/// the same bytes and masking class; the object's other records are not this keeper's concern
/// (readers check them against leaves).
fn records_match(
    bytes: &[u8],
    tag: u128,
    segment: StreamId,
    from: Lsn,
    to: Lsn,
    own: &[(Lsn, Body)],
) -> bool {
    decode_records(bytes).is_some_and(|(slice, content)| {
        if content_tag(&content) != tag || slice.segment != segment || slice.from != from || slice.to != to {
            return false;
        }
        let Some(first) = slice.records.first().map(|(at, _)| at.0) else {
            return own.is_empty();
        };
        own.iter().all(|(at, record)| {
            at.0.checked_sub(first)
                .and_then(|offset| slice.records.get(offset as usize))
                .is_some_and(|(theirs, data)| theirs == at && data == record)
        })
    })
}

fn terminal_matches(bytes: &[u8], tag: u128, content: &[u8]) -> bool {
    object::split(b"LKATERM1", bytes).is_some_and(|(theirs, _)| theirs == content)
        && decode_terminal(bytes).is_some_and(|(_, digest)| content_tag(&digest) == tag)
}
