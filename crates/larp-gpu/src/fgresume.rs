//! Whether frame generation shows generated frames, present by present, and
//! bringing it back after the map, the pause menu, the phone, loading screens,
//! alt-tab, and cutscenes.
//!
//! [`Watch`]: tracks pause/resume transitions and warns once when generation
//! stays off while the title draws its world (a present with an upscaler
//! dispatch of its own).
//!
//! [`Rearm`]: for the layer's generators (DLSS-G through NGX, FSR, MVFG,
//! DittoSR). A run of presents without a world frame is a pause; world frames
//! that come back without generated frames have the generator context made
//! again, at once and then at waits that double while it stays off, counted
//! anew after each pause. Where the card's memory was short meanwhile, the
//! empty card heaps are given back first ([`crate::heaps::trim_for_watch`]).

use std::time::{Duration, Instant};

/// Presents in a row without generated frames before they are said to have
/// stopped: one long frame or one present between two cuts is not a pause.
const OFF_AFTER: u32 = 10;

/// World frames drawn without generated frames this long: warned.
const WARN_AFTER: Duration = Duration::from_secs(10);

/// `sl::Result::eWarnOutOfVRAM`.
#[allow(dead_code)]
pub(crate) const OUT_OF_VRAM: i32 = 39;

/// Why a present of the title was shown without generated frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub(crate) enum Why {
    /// No upscaler dispatch was submitted for it: the map, the pause menu,
    /// a loading screen, alt-tab, or a skipped cutscene.
    NoWorld,
    /// The title's viewport record is not the camera of its dispatch.
    NoCamera,
    /// Read back at once (a screenshot, a capture).
    ReadBack,
    /// Feature creation or generation failed.
    Failed,
    /// `slDLSSGSetOptions` (on) did not succeed: its result.
    Refused(i32),
    /// `slDLSSGGetState` did not answer: its result.
    NoState(i32),
    /// Generator on and given all of the frame, yet one frame a present.
    OneFrame,
}

impl Why {
    const COUNT: usize = 7;

    fn index(self) -> usize {
        match self {
            Why::NoWorld => 0,
            Why::NoCamera => 1,
            Why::ReadBack => 2,
            Why::Failed => 3,
            Why::Refused(_) => 4,
            Why::NoState(_) => 5,
            Why::OneFrame => 6,
        }
    }

    pub(crate) fn says(self) -> String {
        let memory = |r: i32| if r == OUT_OF_VRAM { " (the card's memory is over budget)" } else { "" };
        match self {
            Why::NoWorld => "map/pause: no world frame".to_owned(),
            Why::NoCamera => "no camera: the title's viewport record does not fit its upscaler dispatch".to_owned(),
            Why::ReadBack => "a frame read back at once".to_owned(),
            Why::Failed => "the generator failed or refused its context for the frame".to_owned(),
            Why::Refused(r) => format!("Streamline did not switch DLSS-G on, result {r}{}", memory(r)),
            Why::NoState(r) => format!("Streamline gave no DLSS-G state, result {r}{}", memory(r)),
            Why::OneFrame => "generator shows one frame a present".to_owned(),
        }
    }
}

/// What a present changed, to be said.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Said {
    Nothing,
    /// Stopped, mostly for this.
    Paused(Why),
    /// Generated frames again after this long and this many presents without.
    Resumed { after: Duration, presents: u64 },
    /// Off this long while the world is drawn, mostly for this.
    StillOff { why: Why, world: Duration },
}

struct Off {
    since: Instant,
    presents: u64,
    /// Presents by [`Why::index`], and the last of each kind.
    by: [u64; Why::COUNT],
    last: [Option<Why>; Why::COUNT],
    world_since: Option<Instant>,
    warned: bool,
}

impl Off {
    fn most(&self) -> Why {
        let at = (0..Why::COUNT).max_by_key(|&i| (self.by[i], i)).unwrap_or(0);
        self.last[at].unwrap_or(Why::OneFrame)
    }
}

/// Presents seen since frame generation was last seen generating.
#[derive(Default)]
pub(crate) struct Watch {
    off: Option<Off>,
    /// Said paused (the run reached [`OFF_AFTER`]).
    paused: bool,
}

impl Watch {
    pub(crate) const fn new() -> Self {
        Watch { off: None, paused: false }
    }

    /// A present at `now`: `None` if it was shown with generated frames,
    /// else why not; `world` where the title drew its world for it.
    pub(crate) fn see(&mut self, now: Instant, why: Option<Why>, world: bool) -> Said {
        let Some(why) = why else {
            let off = self.off.take();
            let was = std::mem::take(&mut self.paused);
            return match off {
                Some(off) if was => Said::Resumed { after: now.saturating_duration_since(off.since), presents: off.presents },
                _ => Said::Nothing,
            };
        };
        let off = self.off.get_or_insert(Off {
            since: now,
            presents: 0,
            by: [0; Why::COUNT],
            last: [None; Why::COUNT],
            world_since: None,
            warned: false,
        });
        off.presents += 1;
        off.by[why.index()] += 1;
        off.last[why.index()] = Some(why);
        if world {
            off.world_since.get_or_insert(now);
        } else {
            off.world_since = None;
            off.warned = false;
        }
        if !self.paused && off.presents >= u64::from(OFF_AFTER) {
            self.paused = true;
            return Said::Paused(off.most());
        }
        if let Some(at) = off.world_since
            && self.paused
            && !off.warned
            && now.saturating_duration_since(at) >= WARN_AFTER
        {
            off.warned = true;
            return Said::StillOff { why: off.most(), world: now.saturating_duration_since(at) };
        }
        Said::Nothing
    }

    /// Presents without generated frames since the last that had them, by
    /// kind: for the warning.
    pub(crate) fn counts(&self) -> [u64; Why::COUNT] {
        self.off.as_ref().map_or([0; Why::COUNT], |off| off.by)
    }
}

/// World presents in a row without generated frames (after a pause, a
/// re-arm or the start) before the generator is re-armed.
const REARM_AFTER: u32 = 90;

/// The least time between two re-arms while frame generation stays off:
/// this after the first, doubled after each, at most [`REARM_WAIT_MOST`].
const REARM_WAIT: Duration = Duration::from_secs(2);
const REARM_WAIT_MOST: Duration = Duration::from_secs(60);

/// Re-arms in a row with no generated frame and no pause between, past
/// which the layer's own generators give up for the run (what fails every
/// time fails again).
pub(crate) const REARM_GIVE_UP: u32 = 6;

/// What a present asks of the generator's owner.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Step {
    Nothing,
    /// Make the generator context again: the `tries`th time since the last
    /// pause or generated frame; `memory` where the card's memory was short
    /// since the last re-arm.
    Rearm { tries: u32, memory: bool },
    /// Generated frames again, after a pause or a re-arm: off this long, for
    /// this many presents, re-armed this many times meanwhile.
    Resumed { after: Duration, presents: u64, rearms: u32 },
}

/// One generator's way back after a pause ([module](self)).
pub(crate) struct Rearm {
    /// The first present without generated frames since the last with them,
    /// and the presents since.
    off_since: Option<Instant>,
    presents: u64,
    /// No-world presents in a row, and whether a run of them reached
    /// [`OFF_AFTER`] (a pause) since the last generated frame.
    no_world: u32,
    paused: bool,
    /// World presents without generated frames since the world came back or
    /// the last re-arm.
    stuck: u32,
    /// Re-arms since the last pause or generated frame (the wait's doubling),
    /// and since the last generated frame (said in the line).
    tries: u32,
    rearms: u32,
    last_rearm: Option<Instant>,
    memory: bool,
}

impl Default for Rearm {
    fn default() -> Self {
        Self::new()
    }
}

impl Rearm {
    pub(crate) const fn new() -> Self {
        Rearm {
            off_since: None,
            presents: 0,
            no_world: 0,
            paused: false,
            stuck: 0,
            tries: 0,
            rearms: 0,
            last_rearm: None,
            memory: false,
        }
    }

    /// The wait after the `tries`th re-arm before the next.
    fn wait(tries: u32) -> Duration {
        REARM_WAIT.saturating_mul(1 << tries.saturating_sub(1).min(8)).min(REARM_WAIT_MOST)
    }

    /// A present at `now`. `world`: the title drew its world for it.
    /// `generated`: `Some(true)` shown with generated frames, `Some(false)`
    /// the generator was asked and gave none, `None` not its to answer (a
    /// frame read back at once, no camera, nothing asked). `memory`: the
    /// card's memory was short (near or over its budget).
    pub(crate) fn see(&mut self, now: Instant, world: bool, generated: Option<bool>, memory: bool) -> Step {
        if generated == Some(true) {
            let since = self.off_since.take();
            let paused = std::mem::take(&mut self.paused);
            let rearms = std::mem::take(&mut self.rearms);
            let presents = std::mem::take(&mut self.presents);
            *self = Rearm::new();
            return match since {
                Some(since) if paused || rearms > 0 => {
                    Step::Resumed { after: now.saturating_duration_since(since), presents, rearms }
                }
                _ => Step::Nothing,
            };
        }
        self.off_since.get_or_insert(now);
        self.presents += 1;
        self.memory |= memory;
        if !world {
            self.no_world = self.no_world.saturating_add(1);
            if self.no_world >= OFF_AFTER {
                // A pause: what comes after it starts anew.
                self.paused = true;
                self.stuck = 0;
                self.tries = 0;
                self.last_rearm = None;
            }
            return Step::Nothing;
        }
        self.no_world = 0;
        if generated != Some(false) {
            return Step::Nothing;
        }
        self.stuck += 1;
        if self.stuck < REARM_AFTER {
            return Step::Nothing;
        }
        if self.last_rearm.is_some_and(|at| now.saturating_duration_since(at) < Self::wait(self.tries)) {
            return Step::Nothing;
        }
        self.stuck = 0;
        self.tries += 1;
        self.rearms += 1;
        self.last_rearm = Some(now);
        Step::Rearm { tries: self.tries, memory: std::mem::take(&mut self.memory) }
    }
}

/// The line said when a generator shows generated frames again after a
/// pause or a re-arm.
pub(crate) fn say_resumed(generator: &str, after: Duration, presents: u64, rearms: u32) {
    tracing::info!(
        generator,
        rearms,
        "{generator} frame generation: resumed after {:.1} s ({presents} presents without generated frames)",
        after.as_secs_f64()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_millis(40);

    fn run(watch: &mut Watch, at: &mut Instant, n: u32, why: Option<Why>, world: bool) -> Vec<Said> {
        (0..n)
            .map(|_| {
                *at += FRAME;
                watch.see(*at, why, world)
            })
            .filter(|s| *s != Said::Nothing)
            .collect()
    }

    #[test]
    fn a_pause_is_said_once_and_the_return_once() {
        let (mut w, mut t) = (Watch::default(), Instant::now());
        assert!(run(&mut w, &mut t, 50, None, true).is_empty());
        assert_eq!(run(&mut w, &mut t, 500, Some(Why::NoWorld), false), vec![Said::Paused(Why::NoWorld)]);
        let back = run(&mut w, &mut t, 5, None, true);
        assert!(matches!(back[..], [Said::Resumed { presents: 500, .. }]), "{back:?}");
    }

    #[test]
    fn a_few_presents_without_are_not_a_pause() {
        let (mut w, mut t) = (Watch::default(), Instant::now());
        for _ in 0..20 {
            assert!(run(&mut w, &mut t, OFF_AFTER - 1, Some(Why::NoWorld), false).is_empty());
            assert!(run(&mut w, &mut t, 1, None, true).is_empty());
        }
    }

    #[test]
    fn world_drawn_without_generated_frames_is_warned_once() {
        let (mut w, mut t) = (Watch::default(), Instant::now());
        run(&mut w, &mut t, 100, Some(Why::NoWorld), false);
        // Back in the world, yet one frame a present: warned after ten seconds of it.
        let said = run(&mut w, &mut t, 500, Some(Why::OneFrame), true);
        assert!(matches!(said[..], [Said::StillOff { why: Why::OneFrame, .. }]), "{said:?}");
        assert_eq!(w.counts()[Why::OneFrame.index()], 500);
        // The map again, then the world again: a new warning may come.
        run(&mut w, &mut t, 10, Some(Why::NoWorld), false);
        let again = run(&mut w, &mut t, 300, Some(Why::NoState(OUT_OF_VRAM)), true);
        assert!(matches!(again[..], [Said::StillOff { why: Why::OneFrame, .. }]), "{again:?}");
    }

    #[test]
    fn the_map_is_not_warned() {
        let (mut w, mut t) = (Watch::default(), Instant::now());
        let said = run(&mut w, &mut t, 2000, Some(Why::NoWorld), false);
        assert_eq!(said, vec![Said::Paused(Why::NoWorld)]);
    }

    #[test]
    fn reasons_name_their_cause() {
        assert_eq!(Why::NoWorld.says(), "map/pause: no world frame");
        assert!(Why::Refused(OUT_OF_VRAM).says().contains("memory"));
        assert!(!Why::NoState(1).says().contains("memory"));
    }

    /// Presents of a world frame without generated frames, a map's or pause's
    /// presents, and world frames with them, through a [`Rearm`].
    fn feed(r: &mut Rearm, at: &mut Instant, n: u32, world: bool, generated: Option<bool>, memory: bool) -> Vec<Step> {
        (0..n)
            .map(|_| {
                *at += FRAME;
                r.see(*at, world, generated, memory)
            })
            .filter(|s| *s != Step::Nothing)
            .collect()
    }

    #[test]
    fn a_pause_and_the_return_are_resumed_once() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        assert!(feed(&mut r, &mut t, 100, true, Some(true), false).is_empty());
        // The map: nothing asked of the generator while it shows.
        assert!(feed(&mut r, &mut t, 300, false, Some(false), false).is_empty());
        let back = feed(&mut r, &mut t, 10, true, Some(true), false);
        assert!(matches!(back[..], [Step::Resumed { presents: 300, rearms: 0, .. }]), "{back:?}");
        assert!(feed(&mut r, &mut t, 100, true, Some(true), false).is_empty());
    }

    #[test]
    fn a_return_without_generated_frames_is_rearmed_and_then_resumed() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        feed(&mut r, &mut t, 50, true, Some(true), false);
        feed(&mut r, &mut t, 200, false, None, false);
        let stuck = feed(&mut r, &mut t, REARM_AFTER, true, Some(false), false);
        assert_eq!(stuck, vec![Step::Rearm { tries: 1, memory: false }]);
        let back = feed(&mut r, &mut t, 1, true, Some(true), false);
        assert!(matches!(back[..], [Step::Resumed { rearms: 1, .. }]), "{back:?}");
    }

    #[test]
    fn repeated_map_toggles_each_come_back() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        feed(&mut r, &mut t, 50, true, Some(true), false);
        for _ in 0..5 {
            assert!(feed(&mut r, &mut t, 60, false, None, false).is_empty());
            // Back in the world, the generator slow to start once: re-armed
            // at once after each map, not held to the last map's wait.
            let said = feed(&mut r, &mut t, REARM_AFTER + 5, true, Some(false), false);
            assert_eq!(said, vec![Step::Rearm { tries: 1, memory: false }]);
            let back = feed(&mut r, &mut t, 3, true, Some(true), false);
            assert!(matches!(back[..], [Step::Resumed { rearms: 1, .. }]), "{back:?}");
        }
        // A flick shorter than a pause (one present between cuts) says nothing.
        for _ in 0..20 {
            assert!(feed(&mut r, &mut t, OFF_AFTER - 1, false, None, false).is_empty());
            assert!(feed(&mut r, &mut t, 2, true, Some(true), false).is_empty());
        }
    }

    #[test]
    fn a_long_pause_comes_back() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        feed(&mut r, &mut t, 50, true, Some(true), false);
        // Minutes in the pause menu (25 presents a second, five minutes).
        assert!(feed(&mut r, &mut t, 25 * 300, false, None, false).is_empty());
        let back = feed(&mut r, &mut t, 1, true, Some(true), false);
        match back[..] {
            [Step::Resumed { after, presents, rearms: 0 }] => {
                assert!(after >= Duration::from_secs(290), "{after:?}");
                assert_eq!(presents, 25 * 300);
            }
            _ => panic!("{back:?}"),
        }
    }

    #[test]
    fn rearms_wait_longer_while_it_stays_off_and_anew_after_a_pause() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        feed(&mut r, &mut t, 20, false, None, false);
        let first = feed(&mut r, &mut t, REARM_AFTER, true, Some(false), false);
        assert_eq!(first, vec![Step::Rearm { tries: 1, memory: false }]);
        // 3.6 s at 40 ms: past the 2 s after the first, not the 4 s after the second.
        let more = feed(&mut r, &mut t, REARM_AFTER, true, Some(false), false);
        assert_eq!(more, vec![Step::Rearm { tries: 2, memory: false }]);
        assert!(feed(&mut r, &mut t, REARM_AFTER, true, Some(false), false).is_empty());
        // Hours off never re-arm more often than once a minute.
        let hour = feed(&mut r, &mut t, 25 * 3600, true, Some(false), false);
        assert!(hour.len() <= 70, "{}", hour.len());
        // A pause: the next return is re-armed at once again.
        feed(&mut r, &mut t, OFF_AFTER, false, None, false);
        let again = feed(&mut r, &mut t, REARM_AFTER, true, Some(false), false);
        assert_eq!(again, vec![Step::Rearm { tries: 1, memory: false }]);
    }

    #[test]
    fn backoff_reaches_give_up_after_six_consecutive_rearms() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        let mut seen = Vec::new();
        for _ in 0..10 {
            let step = feed(&mut r, &mut t, 2000, true, Some(false), false);
            for s in step {
                if let Step::Rearm { tries, .. } = s {
                    seen.push(tries);
                    if tries > REARM_GIVE_UP {
                        break;
                    }
                }
            }
            if seen.last().copied().unwrap_or(0) > REARM_GIVE_UP {
                break;
            }
        }
        assert_eq!(seen, (1..=REARM_GIVE_UP + 1).collect::<Vec<_>>());
        assert_eq!(Rearm::wait(1), Duration::from_secs(2));
        assert_eq!(Rearm::wait(2), Duration::from_secs(4));
        assert_eq!(Rearm::wait(3), Duration::from_secs(8));
        assert_eq!(Rearm::wait(4), Duration::from_secs(16));
        assert_eq!(Rearm::wait(5), Duration::from_secs(32));
        assert_eq!(Rearm::wait(6), Duration::from_secs(60));
    }

    #[test]
    fn out_of_memory_then_resume() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        feed(&mut r, &mut t, 50, true, Some(true), false);
        feed(&mut r, &mut t, 100, false, None, false);
        // Back with VRAM pressure: one frame a present.
        let said = feed(&mut r, &mut t, REARM_AFTER, true, Some(false), true);
        assert_eq!(said, vec![Step::Rearm { tries: 1, memory: true }]);
        // The warning taken with that re-arm; the next has none of its own.
        let next = feed(&mut r, &mut t, REARM_AFTER * 2, true, Some(false), false);
        assert_eq!(next, vec![Step::Rearm { tries: 2, memory: false }]);
        let back = feed(&mut r, &mut t, 1, true, Some(true), false);
        assert!(matches!(back[..], [Step::Resumed { rearms: 2, .. }]), "{back:?}");
    }

    #[test]
    fn presents_not_the_generators_to_answer_are_not_stuck() {
        let (mut r, mut t) = (Rearm::new(), Instant::now());
        // Read back at once, no camera: world frames, nothing asked.
        assert!(feed(&mut r, &mut t, 1000, true, None, true).is_empty());
        // The first generated frame since the start: no line.
        assert!(feed(&mut r, &mut t, 1, true, Some(true), false).is_empty());
    }
}
