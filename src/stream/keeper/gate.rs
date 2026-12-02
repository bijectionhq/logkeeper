//! The publication boundary for replies and read plans.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[derive(Clone, Copy)]
#[cfg_attr(
    not(verus_keep_ghost),
    derive(Debug, Default, PartialEq, Eq, PartialOrd, Ord)
)]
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
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub(super) struct Token(pub usize);

#[cfg_attr(not(verus_keep_ghost), derive(Debug))]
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

#[cfg_attr(not(verus_keep_ghost), derive(Debug))]
pub(super) enum Effect {
    Write(Cover),
    Sync(Cover),
    Rename(Cover),
    SyncDirectory(Cover),
    Release(Released),
    Stop,
}

/// The gate is the only constructor of permission to send a reply.
#[cfg_attr(not(verus_keep_ghost), derive(Debug))]
pub(super) struct Released(Vec<(Token, Cover)>);

#[cfg(not(verus_keep_ghost))]
impl Released {
    pub fn tokens(self) -> impl Iterator<Item = Token> {
        self.0.into_iter().map(|(token, _)| token)
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug))]
pub(super) enum Stage {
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

pub(super) struct Gate {
    stage: Stage,
    target: Cover,
    published: Cover,
    held: Vec<(Token, Cover)>,
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(super) struct GateState {
        pub stage: Stage,
        pub target: Cover,
        pub published: Cover,
        pub held: Seq<(Token, Cover)>,
    }

    pub(super) enum GateInput {
        Planned(Cover, Seq<(Token, Cover)>),
        Written(Cover),
        Synced(Cover),
        Renamed(Cover),
        Published(Cover),
        Failed,
    }

    pub(super) enum GateOutput {
        Write(Cover),
        Sync(Cover),
        Rename(Cover),
        SyncDirectory(Cover),
        Release(Seq<(Token, Cover)>),
        Stop,
    }

    impl Gate {
        pub(super) closed spec fn model(self) -> GateState {
            GateState {
                stage: self.stage,
                target: self.target,
                published: self.published,
                held: self.held@,
            }
        }
    }

    impl Event {
        pub(super) closed spec fn model(self) -> GateInput {
            match self {
                Event::Planned { end, held } => GateInput::Planned(end, held@),
                Event::Written(end) => GateInput::Written(end),
                Event::Synced(end) => GateInput::Synced(end),
                Event::Renamed(end) => GateInput::Renamed(end),
                Event::Published(end) => GateInput::Published(end),
                Event::Failed => GateInput::Failed,
            }
        }
    }

    pub(super) closed spec fn output_model(effect: Option<Effect>) -> Option<GateOutput> {
        match effect {
            None => None,
            Some(effect) => Some(match effect {
                Effect::Write(end) => GateOutput::Write(end),
                Effect::Sync(end) => GateOutput::Sync(end),
                Effect::Rename(end) => GateOutput::Rename(end),
                Effect::SyncDirectory(end) => GateOutput::SyncDirectory(end),
                Effect::Release(released) => GateOutput::Release(released.0@),
                Effect::Stop => GateOutput::Stop,
            }),
        }
    }

    pub(super) open spec fn stage_code(stage: Stage) -> u8 {
        match stage {
            Stage::Ready => 0,
            Stage::Writing => 1,
            Stage::Syncing => 2,
            Stage::Renaming => 3,
            Stage::Publishing => 4,
            Stage::Halted => 5,
        }
    }

    pub(super) open spec fn cover_le(left: Cover, right: Cover) -> bool {
        left.sequence < right.sequence
            || left.sequence == right.sequence && left.end <= right.end
    }

    pub(super) open spec fn all_covered(held: Seq<(Token, Cover)>, end: Cover) -> bool
        decreases held.len(),
    {
        if held.len() == 0 { true }
        else { cover_le(held[0].1, end) && all_covered(held.drop_first(), end) }
    }

    pub(super) open spec fn ready_spec(published: Cover) -> GateState {
        GateState { stage: Stage::Ready, target: published, published, held: Seq::empty() }
    }

    pub(super) open spec fn with_stage(s: GateState, stage: Stage) -> GateState {
        GateState { stage, target: s.target, published: s.published, held: s.held }
    }

    pub(super) open spec fn clear_held(s: GateState) -> GateState {
        GateState { stage: s.stage, target: s.target, published: s.published, held: Seq::empty() }
    }

    pub(super) open spec fn stop_spec(s: GateState) -> (GateState, Option<GateOutput>) {
        (with_stage(clear_held(s), Stage::Halted), Some(GateOutput::Stop))
    }

    pub(super) open spec fn release_spec(s: GateState) -> (GateState, Option<GateOutput>) {
        if all_covered(s.held, s.published) {
            let effect = if s.held.len() == 0 { None } else { Some(GateOutput::Release(s.held)) };
            (clear_held(s), effect)
        } else {
            stop_spec(s)
        }
    }

    pub(super) open spec fn planned_spec(
        s: GateState, end: Cover, held: Seq<(Token, Cover)>,
    ) -> (GateState, Option<GateOutput>) {
        if s.stage != Stage::Ready || !cover_le(s.published, end) || !all_covered(held, end) {
            stop_spec(s)
        } else {
            let next = GateState { stage: s.stage, target: end, published: s.published, held };
            if end == s.published {
                release_spec(next)
            } else {
                (with_stage(next, Stage::Writing), Some(GateOutput::Write(end)))
            }
        }
    }

    pub(super) open spec fn completion_spec(
        s: GateState, completed: Stage, end: Cover,
    ) -> (GateState, Option<GateOutput>) {
        if end != s.target || s.stage != completed {
            stop_spec(s)
        } else {
            match completed {
                Stage::Writing =>
                    (with_stage(s, Stage::Syncing), Some(GateOutput::Sync(end))),
                Stage::Syncing =>
                    (with_stage(s, Stage::Renaming), Some(GateOutput::Rename(end))),
                Stage::Renaming =>
                    (with_stage(s, Stage::Publishing), Some(GateOutput::SyncDirectory(end))),
                Stage::Publishing =>
                    release_spec(GateState { stage: Stage::Ready, target: s.target, published: end, held: s.held }),
                Stage::Ready => stop_spec(s),
                Stage::Halted => stop_spec(s),
            }
        }
    }

    pub(super) open spec fn advance_spec(s: GateState, event: GateInput) -> (GateState, Option<GateOutput>) {
        if s.stage == Stage::Halted {
            (s, None)
        } else {
            match event {
                GateInput::Planned(end, held) => planned_spec(s, end, held),
                GateInput::Written(end) => completion_spec(s, Stage::Writing, end),
                GateInput::Synced(end) => completion_spec(s, Stage::Syncing, end),
                GateInput::Renamed(end) => completion_spec(s, Stage::Renaming, end),
                GateInput::Published(end) => completion_spec(s, Stage::Publishing, end),
                GateInput::Failed => stop_spec(s),
            }
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == stage_code(stage)))]
fn stage_number(stage: Stage) -> u8 {
    match stage {
        Stage::Ready => 0,
        Stage::Writing => 1,
        Stage::Syncing => 2,
        Stage::Renaming => 3,
        Stage::Publishing => 4,
        Stage::Halted => 5,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left == right)))]
fn same_cover(left: Cover, right: Cover) -> bool {
    left.sequence == right.sequence && left.end == right.end
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == all_covered(held@, end)))]
fn covers(held: &Vec<(Token, Cover)>, end: Cover) -> bool {
    let mut index = 0;
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(held@.skip(0) =~= held@);
    }
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            index <= held@.len(),
            all_covered(held@, end) == all_covered(held@.skip(index as int), end),
        decreases held@.len() - index,
    ))]
    while index < held.len() {
        let cover = held[index].1;
        let fits = cover_published(cover.sequence, cover.end, end.sequence, end.end);
        #[cfg(verus_keep_ghost)]
        proof! {
            let suffix = held@.skip(index as int);
            assert(suffix[0] == held@[index as int]);
            assert(suffix.drop_first() =~= held@.skip(index as int + 1));
            reveal_with_fuel(all_covered, 2);
            assert(all_covered(suffix, end)
                == (fits && all_covered(held@.skip(index as int + 1), end)));
        }
        if !fits {
            return false;
        }
        index += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(held@.skip(index as int).len() == 0);
    }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out.model() == ready_spec(published)))]
fn recovered_gate(published: Cover) -> Gate {
    Gate {
        stage: Stage::Ready,
        target: published,
        published,
        held: Vec::new(),
    }
}

impl Gate {
    #[cfg(not(verus_keep_ghost))]
    pub fn recovered(published: Cover) -> Self {
        recovered_gate(published)
    }

    #[cfg(not(verus_keep_ghost))]
    pub fn published(&self) -> Cover {
        self.published
    }

    #[cfg(not(verus_keep_ghost))]
    pub fn advance_in_place(&mut self, event: Event) -> Option<Effect> {
        let prior = std::mem::replace(self, Self::recovered(self.published));
        let (next, effect) = prior.advance(event);
        *self = next;
        effect
    }

    /// One physical sync group may be in flight. A completion must match
    /// both its expected phase and target, including the segment sequence.
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        (out.0.model(), output_model(out.1)) == advance_spec(self.model(), event.model()),
    ))]
    pub(super) fn advance(self, event: Event) -> (Self, Option<Effect>) {
        let halted = matches!(self.stage, Stage::Halted);
        if gate_halt(halted, matches!(event, Event::Failed)) {
            return if halted { (self, None) } else { self.stop() };
        }
        match event {
            Event::Planned { end, held } => self.plan(end, held),
            Event::Written(end) => self.complete(Stage::Writing, end),
            Event::Synced(end) => self.complete(Stage::Syncing, end),
            Event::Renamed(end) => self.complete(Stage::Renaming, end),
            Event::Published(end) => self.complete(Stage::Publishing, end),
            Event::Failed => self.stop(),
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        (out.0.model(), output_model(out.1)) == planned_spec(self.model(), end, held@),
    ))]
    fn plan(mut self, end: Cover, held: Vec<(Token, Cover)>) -> (Self, Option<Effect>) {
        if !matches!(self.stage, Stage::Ready)
            || !cover_published(
                self.published.sequence,
                self.published.end,
                end.sequence,
                end.end,
            )
            || !covers(&held, end)
        {
            return self.stop();
        }
        self.held = held;
        self.target = end;
        if same_cover(end, self.published) {
            return self.release();
        }
        self.stage = Stage::Writing;
        (self, Some(Effect::Write(end)))
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        (out.0.model(), output_model(out.1)) == completion_spec(self.model(), completed, end),
    ))]
    fn complete(mut self, completed: Stage, end: Cover) -> (Self, Option<Effect>) {
        let actual = stage_number(self.stage);
        let expected = stage_number(completed);
        let effect = match completion_step(actual, expected, same_cover(end, self.target)) {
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
            _ => return self.stop(),
        };
        (self, Some(effect))
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        (out.0.model(), output_model(out.1)) == release_spec(self.model()),
    ))]
    fn release(mut self) -> (Self, Option<Effect>) {
        if !covers(&self.held, self.published) {
            return self.stop();
        }
        let held = self.held;
        self.held = Vec::new();
        let effect = if held.len() == 0 {
            None
        } else {
            Some(Effect::Release(Released(held)))
        };
        (self, effect)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        (out.0.model(), output_model(out.1)) == stop_spec(self.model()),
    ))]
    fn stop(mut self) -> (Self, Option<Effect>) {
        self.held = Vec::new();
        self.stage = Stage::Halted;
        (self, Some(Effect::Stop))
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
        assert!(matches!(
            gate.advance_in_place(planned()),
            Some(Effect::Write(END))
        ));
        assert!(matches!(
            gate.advance_in_place(Event::Written(END)),
            Some(Effect::Sync(END))
        ));
        assert!(matches!(
            gate.advance_in_place(Event::Synced(END)),
            Some(Effect::Rename(END))
        ));
        assert!(matches!(
            gate.advance_in_place(Event::Renamed(END)),
            Some(Effect::SyncDirectory(END))
        ));
        assert_eq!(gate.published(), OLD);
        let Some(Effect::Release(released)) = gate.advance_in_place(Event::Published(END)) else {
            panic!("the published round did not release its replies");
        };
        assert_eq!(released.tokens().collect::<Vec<_>>(), [Token(0), Token(1)]);
        assert_eq!(gate.published(), END);
    }

    #[test]
    fn read_only_round_uses_the_recovered_frontier() {
        let mut gate = Gate::recovered(OLD);
        let release = gate.advance_in_place(Event::Planned {
            end: OLD,
            held: vec![(Token(0), OLD)],
        });
        assert!(matches!(release, Some(Effect::Release(tokens)) if tokens.0.len() == 1));
    }

    #[test]
    fn control_nd1() {
        let mut gate = Gate::recovered(OLD);
        assert!(matches!(
            gate.advance_in_place(planned()),
            Some(Effect::Write(END))
        ));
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
        gate.advance_in_place(planned());
        gate.advance_in_place(Event::Written(END));
        assert!(matches!(
            gate.advance_in_place(Event::Published(END)),
            Some(Effect::Stop)
        ));
        assert_eq!(gate.published(), OLD);
    }

    #[test]
    fn control_nd4() {
        let mut gate = Gate::recovered(OLD);
        gate.advance_in_place(planned());
        gate.advance_in_place(Event::Written(END));
        assert!(matches!(
            gate.advance_in_place(Event::Failed),
            Some(Effect::Stop)
        ));
        assert!(gate.advance_in_place(Event::Synced(END)).is_none());
        assert!(gate.advance_in_place(Event::Published(END)).is_none());
        assert!(gate.advance_in_place(planned()).is_none());
    }

    #[test]
    fn control_nd13() {
        let mut gate = Gate::recovered(OLD);
        gate.advance_in_place(planned());
        gate.advance_in_place(Event::Written(END));
        gate.advance_in_place(Event::Synced(END));
        gate.advance_in_place(Event::Renamed(END));
        let later = Cover {
            end: END.end + 1,
            ..END
        };
        assert!(matches!(
            gate.advance_in_place(Event::Published(later)),
            Some(Effect::Stop)
        ));
        assert!(gate.advance_in_place(Event::Published(END)).is_none());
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
            "#[path = {gate:?}] mod gate;\nfn main() {{ let _ = gate::Released(vec![(gate::Token(0), gate::Cover::default())]); }}\n"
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
