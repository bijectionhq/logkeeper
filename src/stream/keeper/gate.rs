//! The publication boundary for replies and read plans.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(not(verus_keep_ghost))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Cover {
    pub sequence: u64,
    pub end: u64,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (sequence < published_sequence
        || sequence == published_sequence && end <= published_end),
))]
pub(super) fn cover_published(
    sequence: u64,
    end: u64,
    published_sequence: u64,
    published_end: u64,
) -> bool {
    sequence < published_sequence || sequence == published_sequence && end <= published_end
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (halted || failed)))]
pub(super) fn gate_halt(halted: bool, failed: bool) -> bool {
    halted || failed
}

/// The shell gives each work item a token for its output slot.
#[cfg(not(verus_keep_ghost))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Token(pub usize);

#[cfg(not(verus_keep_ghost))]
#[derive(Debug)]
pub(super) enum Event {
    Planned {
        end: Cover,
        held: Vec<(Token, Cover)>,
    },
    Written(Cover),
    Synced(Cover),
    Renamed(Cover),
    Published(Cover),
    Failed,
}

#[cfg(not(verus_keep_ghost))]
#[derive(Debug)]
pub(super) enum Effect {
    Write(Cover),
    Sync(Cover),
    Rename(Cover),
    SyncDirectory(Cover),
    Release(Vec<Released>),
    Stop,
}

/// The gate is the only constructor of permission to send a reply.
#[cfg(not(verus_keep_ghost))]
#[derive(Debug)]
pub(super) struct Released(Token);

#[cfg(not(verus_keep_ghost))]
impl Released {
    pub fn token(self) -> Token {
        self.0
    }
}

#[cfg(not(verus_keep_ghost))]
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Ready,
    Writing,
    Syncing,
    Renaming,
    Publishing,
    Halted,
}

/// A storage completion advances only the in-flight phase. Publishing
/// returns to idle once the directory synchronization is complete.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if target_matches && stage == event && 0 < stage && stage < 4 {
        Some((stage + 1) as u8)
    } else if target_matches && stage == 4 && event == 4 {
        Some(0u8)
    } else { None },
))]
pub(super) fn completion_step(stage: u8, event: u8, target_matches: bool) -> Option<u8> {
    if !target_matches || stage != event || stage == 0 || stage > 4 {
        None
    } else if stage == 4 {
        Some(0)
    } else {
        Some(stage + 1)
    }
}

#[cfg(not(verus_keep_ghost))]
pub(super) struct Gate {
    stage: Stage,
    target: Cover,
    published: Cover,
    held: Vec<(Token, Cover)>,
}

#[cfg(not(verus_keep_ghost))]
impl Gate {
    pub fn recovered(published: Cover) -> Self {
        Self {
            stage: Stage::Ready,
            target: published,
            published,
            held: Vec::new(),
        }
    }

    pub fn published(&self) -> Cover {
        self.published
    }

    /// One physical sync group may be in flight. A completion must match
    /// both its expected phase and target, including the segment sequence.
    pub fn advance(&mut self, event: Event) -> Option<Effect> {
        let halted = self.stage == Stage::Halted;
        if gate_halt(halted, matches!(event, Event::Failed)) {
            return (!halted).then(|| self.stop());
        }
        if let Event::Planned { end, held } = event {
            if self.stage != Stage::Ready
                || end < self.published
                || held.iter().any(|(_, cover)| *cover > end)
            {
                return Some(self.stop());
            }
            self.held = held;
            self.target = end;
            if end == self.published {
                return self.release();
            }
            self.stage = Stage::Writing;
            return Some(Effect::Write(end));
        }
        let (completed, end) = match event {
            Event::Written(end) => (Stage::Writing, end),
            Event::Synced(end) => (Stage::Syncing, end),
            Event::Renamed(end) => (Stage::Renaming, end),
            Event::Published(end) => (Stage::Publishing, end),
            Event::Planned { .. } | Event::Failed => unreachable!("handled above"),
        };
        let effect = match completion_step(self.stage as u8, completed as u8, end == self.target) {
            Some(2) => {
                self.stage = Stage::Syncing;
                Effect::Sync(end)
            }
            Some(3) => {
                self.stage = Stage::Renaming;
                Effect::Rename(end)
            }
            Some(4) => {
                self.stage = Stage::Publishing;
                Effect::SyncDirectory(end)
            }
            Some(0) => {
                self.stage = Stage::Ready;
                self.published = end;
                return self.release();
            }
            _ => self.stop(),
        };
        Some(effect)
    }

    fn release(&mut self) -> Option<Effect> {
        if self.held.iter().any(|(_, cover)| {
            !cover_published(
                cover.sequence,
                cover.end,
                self.published.sequence,
                self.published.end,
            )
        }) {
            return Some(self.stop());
        }
        let released = std::mem::take(&mut self.held)
            .into_iter()
            .map(|(token, _)| Released(token))
            .collect::<Vec<_>>();
        (!released.is_empty()).then_some(Effect::Release(released))
    }

    fn stop(&mut self) -> Effect {
        self.held.clear();
        self.stage = Stage::Halted;
        Effect::Stop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: Cover = Cover {
        sequence: 3,
        end: 100,
    };
    const END: Cover = Cover {
        sequence: 4,
        end: 92,
    };

    fn planned() -> Event {
        Event::Planned {
            end: END,
            held: vec![(Token(0), OLD), (Token(1), END)],
        }
    }

    #[test]
    fn releases_in_order_after_the_directory_sync() {
        let mut gate = Gate::recovered(OLD);
        assert!(matches!(gate.advance(planned()), Some(Effect::Write(END))));
        assert!(matches!(
            gate.advance(Event::Written(END)),
            Some(Effect::Sync(END))
        ));
        assert!(matches!(
            gate.advance(Event::Synced(END)),
            Some(Effect::Rename(END))
        ));
        assert!(matches!(
            gate.advance(Event::Renamed(END)),
            Some(Effect::SyncDirectory(END))
        ));
        assert_eq!(gate.published(), OLD);
        let Some(Effect::Release(released)) = gate.advance(Event::Published(END)) else {
            panic!("the published round did not release its replies");
        };
        assert_eq!(
            released
                .into_iter()
                .map(Released::token)
                .collect::<Vec<_>>(),
            [Token(0), Token(1)]
        );
        assert_eq!(gate.published(), END);
    }

    #[test]
    fn read_only_round_uses_the_recovered_frontier() {
        let mut gate = Gate::recovered(OLD);
        let release = gate.advance(Event::Planned {
            end: OLD,
            held: vec![(Token(0), OLD)],
        });
        assert!(matches!(release, Some(Effect::Release(tokens)) if tokens.len() == 1));
    }

    #[test]
    fn control_nd1() {
        let mut gate = Gate::recovered(OLD);
        assert!(matches!(gate.advance(planned()), Some(Effect::Write(END))));
        assert!(!cover_published(
            END.sequence,
            END.end,
            OLD.sequence,
            OLD.end
        ));
    }

    #[test]
    fn control_nd2() {
        let mut gate = Gate::recovered(OLD);
        gate.advance(planned());
        gate.advance(Event::Written(END));
        assert!(matches!(
            gate.advance(Event::Published(END)),
            Some(Effect::Stop)
        ));
        assert_eq!(gate.published(), OLD);
    }

    #[test]
    fn control_nd4() {
        let mut gate = Gate::recovered(OLD);
        gate.advance(planned());
        gate.advance(Event::Written(END));
        assert!(matches!(gate.advance(Event::Failed), Some(Effect::Stop)));
        assert!(gate.advance(Event::Synced(END)).is_none());
        assert!(gate.advance(Event::Published(END)).is_none());
        assert!(gate.advance(planned()).is_none());
    }

    #[test]
    fn control_nd13() {
        let mut gate = Gate::recovered(OLD);
        gate.advance(planned());
        gate.advance(Event::Written(END));
        gate.advance(Event::Synced(END));
        gate.advance(Event::Renamed(END));
        let later = Cover {
            end: END.end + 1,
            ..END
        };
        assert!(matches!(
            gate.advance(Event::Published(later)),
            Some(Effect::Stop)
        ));
        assert!(gate.advance(Event::Published(END)).is_none());
        assert_eq!(gate.published(), OLD);
    }
}

#[cfg(test)]
mod compile_controls {
    use std::{fs, io, process::Command};

    #[test]
    fn control_nd18() -> io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let source = scratch.path().join("bypass.rs");
        let gate = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file!());
        let text = format!(
            "#[path = {gate:?}] mod gate;\nfn main() {{ let _ = gate::Released(gate::Token(0)); }}\n"
        );
        fs::write(&source, text)?;
        let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let result = Command::new(compiler)
            .args(["--edition=2024", "--emit=metadata"])
            .arg(&source)
            .current_dir(scratch.path())
            .output()?;
        assert!(!result.status.success());
        let diagnostic = String::from_utf8_lossy(&result.stderr);
        assert!(diagnostic.contains("error[E0603]"), "{diagnostic}");
        Ok(())
    }
}
