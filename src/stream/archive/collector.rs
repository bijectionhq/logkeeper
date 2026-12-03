//! LK's archive collector (SPEC §4.1, §5.5, §5.8, R5, `H_arch`).
//!
//! It deletes an archive object only once the object is unreachable from
//! every live root of its log, and only after `H_arch`. The live roots
//! (`plan::records_reachable`) are the root attempts and the hint register
//! (walk starts), every segment's leaves and terminal (the signed history,
//! G10), and the log floor (every position RTDB still retains). So:
//!
//! - **Live log** (and a log ended without a disposal grant):
//!   - a `records` slice is unreachable once wholly below the log floor. It
//!     is deleted once a floor above it was observed at least `H_arch` ago
//!     by this keeper (`Horizon`), **and** the slice object itself is older
//!     than [`ARCHIVE_RETENTION_FLOOR`] (`W_max` + 1 d, O7). Trim never
//!     forgets an archived record: a restore replays the archived log of
//!     its history window (SPEC §5.9), and the session's `read` falls
//!     through to it below the keeper floor (CONTRACT §6). The object's age
//!     bounds the records' age from below (it is uploaded after they
//!     commit), so the gate holds across restarts, whatever this process
//!     observed. Records slices are log-wide, so any keeper hosting any
//!     segment of the log collects every trimmed slice, including those of
//!     segments already forgotten;
//!   - a hint register version below the register's value is unreachable
//!     (reads take the greatest version) and is deleted at once.
//!   - Leaves, terminals, root attempts and the register's value stay while
//!     the log lives: the idle cost of a parked log (SPEC §1).
//! - **Disposal** (`End{dispose: true}`, the final deletion grant). Once the
//!   grant is older than `H_arch` (`≥ ARCHIVE_RETENTION_FLOOR`; `Archive::keeper`
//!   clamps it), nothing of the log is reachable, and every
//!   object under `archive/<log>/` is deleted. The grant's age is the
//!   creation time of its archived terminal object, which exists only after
//!   the `End` committed, so the age never overstates it; the grant itself
//!   is this keeper's own committed terminal (I8), and the archived object
//!   must verify as that `End` under the segment's members (AR5).
//!
//! **Order of a disposal**, so a crash at any step is finished by the next
//! pass (R9): every other object, then the root attempts, then the `End`
//! terminal last. A log with no root attempt and no `End` terminal is
//! disposed: the uploader then never writes for it again, even after a
//! restart (`uploader.rs`).
//!
//! **Who runs it.** The in-keeper archive driver (lane A) calls
//! [`Archive::collect`] for each hosted segment after its uploads. Every
//! member of a segment runs it; every delete is idempotent, so duplicates
//! are harmless (R9). Nothing here is periodic per log beyond the keeper's
//! own pass over the segments it hosts (EG14).
//!
//! **What a restart costs.** `Horizon` and the grant time are process
//! memory. A restart only delays: floors are re-observed from the restart,
//! and the grant time is re-read from the store.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant, SystemTime};

use journal_history::{Lsn, StreamId};

use super::names::{
    hint_name, hint_prefix, log_prefix, parse_records, records_prefix, root_prefix, terminal_prefix,
};
use super::plan::{CommittedView, disposal_granted, grant_matured, records_reachable};
use super::{ARCHIVE_RETENTION_FLOOR, Archive, invalid};

/// What [`Archive::collect`] found for a segment's log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Collection {
    /// The log is live, or ended without a disposal grant: trimmed records
    /// and dominated hint versions past the horizon are gone.
    Retained,
    /// The log ended with `End{dispose: true}`; its archive goes once the
    /// grant is older than `H_arch` (and its terminal is archived).
    Disposing,
    /// Every archive object of the log is gone.
    Disposed,
}

/// Floors of one log this process observed, oldest first, strictly rising.
/// The log floor is log-wide (a trim is), so any hosted segment of the log
/// may report it.
#[derive(Clone, Debug, Default)]
pub(super) struct Horizon {
    seen: VecDeque<(Instant, Lsn)>,
}

impl Horizon {
    fn observe(&mut self, now: Instant, floor: Lsn) {
        if self.seen.back().is_none_or(|(_, last)| *last < floor) {
            self.seen.push_back((now, floor));
        }
    }

    /// The highest floor observed at least `horizon` before `now`: every
    /// position below it has been unreachable for `H_arch`. Floors only
    /// rise, so an older observation stays true.
    fn matured(&mut self, now: Instant, horizon: Duration) -> Lsn {
        let Some(cutoff) = now.checked_sub(horizon) else {
            return Lsn(0);
        };
        let mut floor = Lsn(0);
        while let Some(&(at, seen)) = self.seen.front() {
            if at > cutoff {
                break;
            }
            floor = seen;
            // Keep the latest matured observation; drop the ones it covers.
            if self.seen.get(1).is_some_and(|(next, _)| *next <= cutoff) {
                self.seen.pop_front();
            } else {
                break;
            }
        }
        floor
    }
}

impl Archive {
    /// Collects the log of one hosted segment, from this keeper's committed
    /// view of it. Idempotent; a failure only keeps bytes longer.
    pub async fn collect(&self, view: &CommittedView) -> io::Result<Collection> {
        self.me()?;
        let log = view.genesis.log_id();
        if disposal_granted(view.terminal.as_ref()) {
            return self.dispose(log, view).await;
        }
        let floor = {
            let now = Instant::now();
            let mut state = self.state.lock();
            let horizon = state.horizons.entry(log).or_default();
            horizon.observe(now, view.floor);
            horizon.matured(now, self.config.horizon)
        };
        self.collect_records(log, floor).await?;
        self.collect_hint_versions(log).await?;
        Ok(Collection::Retained)
    }

    /// Whether this keeper saw `log`'s archive fully disposed. A keeper may
    /// drop its own copy of the `End{dispose: true}` segment after this.
    pub fn disposed(&self, log: StreamId) -> bool {
        self.state.lock().disposed.contains(&log)
    }

    /// Deletes every records slice of `log` that lies wholly below `floor`
    /// and is older than [`ARCHIVE_RETENTION_FLOOR`]. One listing in
    /// position order, stopped at the floor. A slice still too young holds
    /// the collected mark at its start, so a later pass revisits it.
    async fn collect_records(&self, log: StreamId, floor: Lsn) -> io::Result<()> {
        let done = self.state.lock().collected.get(&log).copied().unwrap_or(Lsn(0));
        if floor <= done {
            return Ok(());
        }
        let now = SystemTime::now();
        let mut reached = floor;
        for key in self.store.list(&records_prefix(log)).await? {
            let Some(name) = parse_records(log, &key) else {
                continue;
            };
            if name.from >= floor {
                break;
            }
            if records_reachable(name.to, floor) {
                continue;
            }
            match self.store.created(&key).await? {
                // Gone already (another member collected it).
                None => {}
                Some(created) if grant_matured(created, now, ARCHIVE_RETENTION_FLOOR) => {
                    self.store.delete(&key).await?;
                }
                Some(_) => reached = reached.min(name.from),
            }
        }
        let mut state = self.state.lock();
        let entry = state.collected.entry(log).or_insert(Lsn(0));
        *entry = (*entry).max(reached);
        Ok(())
    }

    /// Deletes the hint register's versions below its value, as this process
    /// last read it. Versions above it are left for a later pass: they may
    /// be newer writes.
    async fn collect_hint_versions(&self, log: StreamId) -> io::Result<()> {
        let current = {
            let state = self.state.lock();
            let Some(value) = state.hints.get(&log) else {
                return Ok(());
            };
            if state.hints_collected.get(&log) == Some(&(value.base, value.segment)) {
                return Ok(());
            }
            (value.base, value.segment)
        };
        let name = hint_name(log, current.0, current.1);
        for key in self.store.list(&hint_prefix(log)).await? {
            if key >= name {
                break;
            }
            self.store.delete(&key).await?;
        }
        self.state.lock().hints_collected.insert(log, current);
        Ok(())
    }

    /// The disposal of an ended log (SPEC §5.8 step 7).
    async fn dispose(&self, log: StreamId, view: &CommittedView) -> io::Result<Collection> {
        if self.disposed(log) {
            return Ok(Collection::Disposed);
        }
        let segment = view
            .genesis
            .stream_id()
            .map_err(|_| invalid("unencodable genesis"))?;
        let granted_at = self.state.lock().grants.get(&log).copied();
        let granted_at = match granted_at {
            Some(at) => at,
            None => {
                let end = view.end();
                let found = self
                    .find_terminal(log, &view.genesis)
                    .await?
                    .filter(|(_, terminal)| terminal.disposes() && Some(terminal.at()) == end);
                let Some((key, _)) = found else {
                    // Roots go before the terminal: neither left means a
                    // disposal finished. Otherwise the uploader has yet to
                    // archive the terminal.
                    if self.root_attempts(log).await?.is_empty() {
                        self.mark_disposed(log);
                        return Ok(Collection::Disposed);
                    }
                    return Ok(Collection::Disposing);
                };
                let Some(at) = self.store.created(&key).await? else {
                    return Ok(Collection::Disposing);
                };
                self.state.lock().grants.insert(log, at);
                at
            }
        };
        if !grant_matured(granted_at, SystemTime::now(), self.config.horizon) {
            return Ok(Collection::Disposing);
        }
        let roots = root_prefix(log);
        let terminals = terminal_prefix(log, segment);
        for key in self.store.list(&log_prefix(log)).await? {
            if key.starts_with(&roots) || key.starts_with(&terminals) {
                continue;
            }
            self.store.delete(&key).await?;
        }
        for key in self.store.list(&roots).await? {
            self.store.delete(&key).await?;
        }
        for key in self.store.list(&terminals).await? {
            self.store.delete(&key).await?;
        }
        self.mark_disposed(log);
        Ok(Collection::Disposed)
    }

    pub(super) fn mark_disposed(&self, log: StreamId) {
        let mut state = self.state.lock();
        state.disposed.insert(log);
        state.grants.remove(&log);
        state.hints.remove(&log);
        state.hints_collected.remove(&log);
        state.horizons.remove(&log);
        state.collected.remove(&log);
        state.log_cuts.remove(&log);
    }
}
