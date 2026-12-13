//! The performance panel, in a corner of the output: the title's frame rate and frame time over
//! the last second (with the rate frame generation presents at, while it runs, in brackets after
//! the title's) and a graph of the last frames' times, the same pair for the slowest hundredth and
//! thousandth of the last minute's frames and for its longest frame, how busy the card is and what
//! a frame copies, the process's and the card's memory (the card's as use / the limit of the kept
//! textures / budget), what of the card's memory each of the layer's pools holds
//! (`crate::hostmem`), and the host pipelines made and being made. F9 (`larp_hle`'s gameinput)
//! goes through its sizes: small (one line painted by [`super::painted`]: the rate, the frame time
//! and the 1 % low), medium (this panel, as text) and off. Shown from the start with
//! `LARP_PERF_OVERLAY` (`mini`, or `1` or `medium`). The settings menu, in the middle, shows
//! beside it.
//!
//! Hidden, a present reads one atomic here (and, at most every 50 ms, F9: [`poll_key`]). Shown, each of the title's frames at the host's present
//! notes its time ([`frame`]), and four times a second the panel is made anew from counts kept
//! elsewhere: atomics, the frame line's per-second figures ([`second`]) and the system's memory
//! queries; no lock of the submission path is taken.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The panel's size: off, small or medium.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Off = 0,
    Small = 1,
    Medium = 2,
}

impl Size {
    pub fn of(n: u32) -> Size {
        match n % 3 {
            1 => Size::Small,
            2 => Size::Medium,
            _ => Size::Off,
        }
    }
}

/// Presses of F9 so far (the size is this modulo 3, [`Size::of`]), with the environment's start
/// size; [`UNREAD`] until the environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let start = match std::env::var("LARP_PERF_OVERLAY").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" => Size::Off,
        "mini" | "small" => Size::Small,
        _ => Size::Medium,
    };
    let _ = TOGGLES.compare_exchange(UNREAD, start as u32, Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// The panel's size now.
pub fn size() -> Size {
    Size::of(toggles())
}

/// Whether F9 is held, as last seen.
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// F9 seen held or not (by the title's input or by [`poll_key`]): a press shows the next size.
pub fn key(held: bool) {
    if HELD.swap(held, Ordering::AcqRel) != held && held {
        toggle();
    }
}

/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`]: the title does not
/// poll its input at every moment (at the start, while it loads), and a press then was lost. (A
/// press is held for longer than that, and the queries are system calls: not made at each present.)
fn poll_key() {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now - last < POLL_EVERY_MS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid() && GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid == std::process::id()
    };
    if ours {
        // SAFETY: as above.
        key(unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0);
        // SAFETY: as above.
        crate::capture::snapshot_key(unsafe { GetAsyncKeyState(0x7B) } as u16 & 0x8000 != 0);
    }
}

/// The time between two readings of F9 by [`poll_key`].
const POLL_EVERY_MS: u64 = 50;

/// The next size: small, medium, off, and small again.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a panel being made as it is hidden
    // is not shown after.
    let _sampler = sampler::lock();
    let now = Size::of(TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1));
    if now == Size::Off {
        super::hide_corner();
    }
    super::painted::sized(now);
}

/// Shows the panel at `size` from now on (the settings menu): as F9 would after enough presses.
pub fn set_size(size: Size) {
    let t = toggles();
    let _sampler = sampler::lock();
    let ahead = (size as u32 + 3 - t % 3) % 3;
    if ahead == 0 {
        return;
    }
    TOGGLES.store(t + ahead, Ordering::Release);
    if size == Size::Off {
        super::hide_corner();
    }
    super::painted::sized(size);
}

/// Sessions of the panel so far: one more each time it shows after being off, so that its history
/// starts anew then but not from size to size.
fn session(t: u32) -> u32 {
    // Each round of three presses is one session; the start size counts as the first round's.
    t / 3
}

/// Pure frame-generation readout for the overlay: frames shown for each of the
/// title's (`0`: off), backend name, whether it is AMD's (one added to each),
/// and whether a proxy swap chain (`xefg` / `slfg`) presents the generated
/// frames itself (our `Present()` calls then count only the title's).
pub(super) fn generation_from(
    xefg_presents: bool,
    xefg_shown: u32,
    slfg_live: bool,
    slfg_shown: u32,
    dlssfg: Option<(crate::dlssfg::Generator, u32)>,
) -> (u32, &'static str, bool, bool) {
    if xefg_presents {
        return if xefg_shown > 1 { (xefg_shown, "XeSS", false, true) } else { (0, "", false, true) };
    }
    if slfg_live {
        return if slfg_shown > 1 { (slfg_shown, "DLSS", false, true) } else { (0, "", false, true) };
    }
    match dlssfg {
        Some((g, each)) => (
            each + 1,
            g.name(),
            matches!(g, crate::dlssfg::Generator::Fsr | crate::dlssfg::Generator::Ditto),
            false,
        ),
        None => (0, "", false, false),
    }
}

/// Frame generation now: frames shown for each of the title's (0: off), its name, whether it is
/// AMD's (one added to each), and whether a proxy swap chain (`xefg` / `slfg`) presents the
/// generated frames (our presents then count only the title's).
pub(crate) fn generation() -> (u32, &'static str, bool, bool) {
    generation_from(
        crate::xefg::presents(),
        crate::xefg::shown_per_frame(),
        crate::slfg::live(),
        crate::slfg::shown_per_frame(),
        crate::dlssfg::running().map(|g| (g, crate::dlssfg::generated_each())),
    )
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), and the megabytes of title memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

pub(crate) use sampler::frame;

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame. Both F9
/// panels use the mean duration of the slowest fraction of title frames.
/// Sums use `f64` so long sessions never drift.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let one = count.div_ceil(100);
    let tenth = count.div_ceil(1000);
    let descending = |a: &f32, b: &f32| b.total_cmp(a);
    samples.select_nth_unstable_by(one - 1, descending);
    let tail = &mut samples[..one];
    tail.sort_unstable_by(descending);
    let sum1: f64 = tail.iter().map(|&v| f64::from(v)).sum();
    let sum01: f64 = tail[..tenth].iter().map(|&v| f64::from(v)).sum();
    Some([(sum1 / one as f64) as f32, (sum01 / tenth as f64) as f32, tail[0]])
}

/// Lock-free title frame-time ring (16 KiB BSS, zero locks/allocs on present).
/// Updated on every [`frame`] call even while F9 is `Off` or `Small`.
const RING: usize = 4096;
static FRAME_MS: [AtomicU32; RING] = [const { AtomicU32::new(0) }; RING];
static HEAD: AtomicU64 = AtomicU64::new(0);
static LAST_NS: AtomicU64 = AtomicU64::new(0);

const TARGET_30_MS: f64 = 34.48;
const TARGET_60_MS: f64 = 17.24;
const RING_WINDOW_MS: f64 = 60_000.0;
const RING_RATE_MS: f64 = 1_000.0;

/// Records one title frame's elapsed time (ms) into the lock-free ring.
fn record_ring() {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now_ns = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 + 1;
    let prev = LAST_NS.swap(now_ns, Ordering::AcqRel);
    if prev == 0 || now_ns <= prev {
        return;
    }
    let ms = (now_ns - prev) as f64 / 1_000_000.0;
    if !(ms.is_finite() && ms > 0.0) {
        return;
    }
    let slot = HEAD.load(Ordering::Relaxed);
    FRAME_MS[(slot as usize) & (RING - 1)].store((ms as f32).to_bits(), Ordering::Relaxed);
    HEAD.store(slot + 1, Ordering::Release);
}

/// Reads the newest up to `RING` valid frame times (ms), newest first.
pub(super) fn read_ring_newest_first() -> Vec<f32> {
    let head = HEAD.load(Ordering::Acquire);
    let n = (head as usize).min(RING);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let idx = head.wrapping_sub(1 + i as u64) as usize & (RING - 1);
        let bits = FRAME_MS[idx].load(Ordering::Relaxed);
        if bits == 0 {
            continue;
        }
        let ms = f32::from_bits(bits);
        if ms.is_finite() && ms > 0.0 {
            out.push(ms);
        }
    }
    out
}

/// Summary computed from up to 60 s (`<= 4096` frames) of the lock-free ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RingStats {
    pub(crate) count: usize,
    pub(crate) window_ms: f64,
    pub(crate) fps_1s: Option<f64>,
    pub(crate) frame_ms_1s: Option<f64>,
    pub(crate) lows: Option<[f32; 3]>,
    pub(crate) held_30_pct: Option<f64>,
    pub(crate) held_60_pct: Option<f64>,
    pub(crate) hitches: usize,
}

/// Pure telemetry aggregator scanning `newest_first` frame times (ms) up to 60 s
/// (`<= RING` samples).
pub(crate) fn compute_ring_stats(newest_first: impl IntoIterator<Item = f32>) -> RingStats {
    let mut samples = Vec::new();
    let mut window_ms = 0.0f64;
    let mut n_1s = 0usize;
    let mut sum_1s = 0.0f64;
    let mut held_30_ms = 0.0f64;
    let mut held_60_ms = 0.0f64;

    for ms in newest_first.into_iter().take(RING) {
        if !(ms.is_finite() && ms > 0.0) {
            continue;
        }
        if !samples.is_empty() && window_ms >= RING_WINDOW_MS {
            break;
        }
        let ms64 = f64::from(ms);
        if sum_1s < RING_RATE_MS {
            n_1s += 1;
            sum_1s += ms64;
        }
        window_ms += ms64;
        if ms64 <= TARGET_30_MS {
            held_30_ms += ms64;
        }
        if ms64 <= TARGET_60_MS {
            held_60_ms += ms64;
        }
        samples.push(ms);
    }

    let count = samples.len();
    let (fps_1s, frame_ms_1s) = if n_1s > 0 && sum_1s > 0.0 {
        (Some(n_1s as f64 * 1000.0 / sum_1s), Some(sum_1s / n_1s as f64))
    } else {
        (None, None)
    };
    let lows = frame_lows(samples.iter().copied());
    let (held_30_pct, held_60_pct) = if count >= 10 && window_ms > 0.0 {
        (
            Some((held_30_ms / window_ms * 100.0).clamp(0.0, 100.0)),
            Some((held_60_ms / window_ms * 100.0).clamp(0.0, 100.0)),
        )
    } else {
        (None, None)
    };
    let hitches = if count > 0 {
        let mut sorted = samples;
        sorted.sort_unstable_by(f32::total_cmp);
        let median = f64::from(sorted[sorted.len() / 2]);
        let threshold = (1.5 * median).max(25.0);
        sorted.iter().filter(|&&ms| f64::from(ms) > threshold).count()
    } else {
        0
    };

    RingStats {
        count,
        window_ms,
        fps_1s,
        frame_ms_1s,
        lows,
        held_30_pct,
        held_60_pct,
        hitches,
    }
}

/// Snapshot of the last up to 60 s (`<= 4096` frames) from the lock-free ring.
pub(crate) fn ring_stats() -> RingStats {
    compute_ring_stats(read_ring_newest_first())
}

/// Explicit honest FG status line under the Medium panel header, omitted when `each <= 1`.
pub(super) fn fg_status_line(each: u32, backend: &str, title_fps: Option<f64>) -> Option<String> {
    if each <= 1 {
        return None;
    }
    let real = title_fps.map_or_else(|| "-".to_owned(), |fps| format!("{fps:.0}"));
    Some(format!("Real {real} · Shown {each}x ({backend}, framesPresented)"))
}

#[cfg(test)]
mod ring_tests {
    use super::*;

    #[test]
    fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
        for n in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
            let mut times: Vec<_> = (0..n).map(|i| (i * 37 % 53 + 5) as f32).collect();
            let got = frame_lows(times.iter().copied());
            if n < 100 {
                assert_eq!(got, None);
                continue;
            }
            times.sort_by(|a, b| b.total_cmp(a));
            let mean = |k: usize| (times[..k].iter().map(|&v| f64::from(v)).sum::<f64>() / k as f64) as f32;
            assert_eq!(got, Some([mean(n.div_ceil(100)), mean(n.div_ceil(1000)), times[0]]));
        }
    }

    #[test]
    fn target_held_requires_ten_frames_and_is_time_weighted() {
        let small = compute_ring_stats(vec![16.0; 9]);
        assert_eq!(small.held_30_pct, None);
        assert_eq!(small.held_60_pct, None);

        // 9 frames at 10.0 ms (90 ms total, <= 17.24 and <= 34.48) + 1 frame at 110.0 ms (> 34.48)
        // Total window = 200.0 ms -> time-weighted held = 90 / 200 = 45.0% (NOT 90% frame-count!).
        let mut samples = vec![10.0f32; 9];
        samples.push(110.0);
        let stats = compute_ring_stats(samples);
        assert!((stats.held_30_pct.unwrap() - 45.0).abs() < 1e-6);
        assert!((stats.held_60_pct.unwrap() - 45.0).abs() < 1e-6);
        // Median is 10.0 ms -> threshold = max(15.0, 25.0) = 25.0 -> 1 hitch (110.0 ms).
        assert_eq!(stats.hitches, 1);

        // 10 frames at 20.0 ms -> <= 34.48 (100% 30 fps) and > 17.24 (0% 60 fps), 0 hitches.
        let stats30 = compute_ring_stats(vec![20.0; 10]);
        assert!((stats30.held_30_pct.unwrap() - 100.0).abs() < 1e-6);
        assert!((stats30.held_60_pct.unwrap() - 0.0).abs() < 1e-6);
        assert_eq!(stats30.hitches, 0);
    }

    #[test]
    fn ring_stats_caps_at_sixty_seconds_and_ring_size() {
        // 5000 frames of 10 ms = 50 s, but capped at RING (4096) frames = 40.96 s.
        let capped_ring = compute_ring_stats(vec![10.0; 5000]);
        assert_eq!(capped_ring.count, RING);

        // 1000 frames of 100 ms = 100 s, capped at 60 s (600 frames).
        let capped_time = compute_ring_stats(vec![100.0; 1000]);
        assert_eq!(capped_time.count, 600);
        assert!((capped_time.window_ms - 60_000.0).abs() < 1e-3);
    }

    #[test]
    fn hitch_threshold_uses_max_of_1_5x_median_and_25ms() {
        // Median = 10 ms -> threshold = 25 ms (so 20 ms is NOT a hitch, 26 ms IS a hitch).
        let mut s1 = vec![10.0f32; 18];
        s1.push(20.0);
        s1.push(26.0);
        assert_eq!(compute_ring_stats(s1).hitches, 1);

        // Median = 30 ms -> threshold = 45 ms (so 40 ms is NOT a hitch, 46 ms IS a hitch).
        let mut s2 = vec![30.0f32; 18];
        s2.push(40.0);
        s2.push(46.0);
        assert_eq!(compute_ring_stats(s2).hitches, 1);
    }

    #[test]
    fn fg_status_line_omits_when_not_generating() {
        assert_eq!(fg_status_line(0, "", Some(60.0)), None);
        assert_eq!(fg_status_line(1, "XeSS", Some(60.0)), None);
        assert_eq!(
            fg_status_line(2, "XeSS", Some(60.0)).as_deref(),
            Some("Real 60 · Shown 2x (XeSS, framesPresented)")
        );
    }
}

mod sampler {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use super::super::{Band, Panel, Row, Span, Tone};
    use crate::hostmem::{Place, Pool};
    use super::{BUSY, COPIED, Ordering, PRESENTS, Size, TOGGLES, session, toggles};

    /// The panel's width in characters with English labels: its values are
    /// laid against it, and [`Panel::fit`] widens the panel when a
    /// translated label needs more. The graph has a bar for each three
    /// pixels of the width before scaling ([`graph`] frames).
    const COLUMNS: u16 = 30;
    /// The frames the graph has bars for at a panel `columns` wide.
    fn graph(columns: u16) -> usize {
        usize::from(columns) * 4
    }
    /// How often the panel is made anew.
    const REFRESH: Duration = Duration::from_millis(250);
    /// The frames the rate and the time are of: the last second's.
    const RATE_OVER_MS: f32 = 1000.0;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;

    /// What the panel is made from, kept while it shows.
    pub(super) struct Sampler {
        /// The [`session`] it was started in: shown again, it starts anew.
        session: u32,
        last: Instant,
        /// The last frames' times, milliseconds, oldest first.
        times: VecDeque<f32>,
        refreshed: Option<Instant>,
        /// The presents' count at the last refreshes, oldest first.
        presents: VecDeque<(Instant, u64)>,
        /// The widest the panel was made while it shows: it does not
        /// narrow again as a row comes and goes or a figure loses a digit,
        /// which would move every value at the refresh.
        columns: u16,
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path).
    pub(crate) fn frame() {
        super::record_ring();
        super::poll_key();
        let size = Size::of(toggles());
        if size == Size::Off {
            return;
        }
        if size == Size::Small {
            // (The small panel is painted: its record is `painted`'s.)
            super::super::painted::frame(PRESENTS.load(Ordering::Relaxed));
            return;
        }
        let mut held = lock();
        let t = TOGGLES.load(Ordering::Acquire);
        if Size::of(t) != Size::Medium {
            return;
        }
        let now = Instant::now();
        if held.as_ref().is_none_or(|s| s.session != session(t)) {
            let max_bars = graph(COLUMNS);
            let mut recent = super::read_ring_newest_first();
            recent.truncate(max_bars);
            recent.reverse();
            let mut times = VecDeque::with_capacity(max_bars + 1);
            times.extend(recent);
            *held = Some(Sampler {
                session: session(t),
                last: now,
                times,
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
                columns: COLUMNS,
            });
        }
        let s = held.as_mut().expect("made above");
        if s.refreshed.is_some() {
            let ms = now.duration_since(s.last).as_secs_f32() * 1000.0;
            s.times.push_back(ms);
            while s.times.len() > graph(s.columns) {
                s.times.pop_front();
            }
        }
        s.last = now;
        if s.refreshed.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        s.refreshed = Some(now);
        s.presents.push_back((now, PRESENTS.load(Ordering::Relaxed)));
        if s.presents.len() > PRESENT_SAMPLES {
            s.presents.pop_front();
        }
        let panel = s.panel().fit(s.columns);
        s.columns = panel.columns;
        super::super::show_in_corner(panel);
    }

    fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: text.into(),
            tone,
        }
    }

    /// A span that ends at the panel's right edge.
    fn right(text: impl Into<String>, tone: Tone) -> Span {
        let text = text.into();
        span(COLUMNS.saturating_sub(larp_core::i18n::display_width(&text) as u16), text, tone)
    }

    /// A row of a label at the left and its value at the right.
    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        Row {
            band: Band::Plain,
            spans: vec![span(0, label, Tone::Dim), right(value, tone)],
        }
    }

    /// A frame time as the rate it makes and itself, in the columns every
    /// such row shares: "<rate> fps  <time> ms", the time with a decimal
    /// under 100 ms.
    fn rate_and_time(ms: f32) -> String {
        let time = if ms < 99.95 { format!("{ms:.1}") } else { format!("{ms:.0}") };
        format!("{:>3.0} fps {time:>6} ms", 1000.0 / ms.max(0.001))
    }

    fn gb(bytes: u64) -> f64 {
        bytes as f64 / f64::from(1u32 << 30)
    }

    /// A size as the pools' rows give it: GB with a decimal from 1 GB on,
    /// else MB.
    fn size(bytes: u64) -> String {
        if bytes >= 1 << 30 { format!("{:.1} GB", gb(bytes)) } else { format!("{} MB", bytes >> 20) }
    }

    /// A pool's colour, distinct from the others' on the panel's dark
    /// ground.
    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [86, 156, 255],
            Pool::Textures => [255, 146, 72],
            Pool::Copies => [96, 206, 124],
            Pool::FedHeap => [236, 206, 76],
            Pool::Geometry => [184, 124, 255],
            Pool::RayTracing => [255, 98, 124],
            Pool::Bind => [80, 214, 214],
            Pool::FrameGen => [244, 124, 206],
            Pool::Sharpen => [140, 232, 176],
            Pool::Upload => [168, 196, 92],
            Pool::ReadBack => [204, 164, 126],
            Pool::Diagnostics => [164, 164, 196],
            Pool::AliasPool => [226, 232, 120],
        }
    }

    /// The rate frame generation presents at, in the head.
    const GENERATED: [u8; 3] = [132, 204, 148];

    /// The free space of the layer's heaps, what is under [`ROW_LEAST`]
    /// together, and the card's memory no pool names.
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [84, 92, 110];

    /// A pool with less than this on the card has no row of its own.
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory by the layer's pools, under the `VRAM` row: a bar
    /// of the pools and the free space of the layer's heaps stacked,
    /// largest first, and the memory no pool names after them, on a scale
    /// whose whole width is the larger of `budget` and `used` (or of what
    /// the pools hold), with a mark at the budget; then, largest first, a
    /// row for each of these of [`ROW_LEAST`] or more, its name in its
    /// colour and its size, with a bar of its share of the same scale
    /// under it; the smaller ones, whatever they are, in one row.
    fn memory(rows: &mut Vec<Row>, budget: u64, used: u64) {
        let a = crate::hostmem::now();
        let mut parts: Vec<(&str, u64, [u8; 3])> =
            a.largest(Place::Card).into_iter().map(|(p, bytes)| (p.name(), bytes, colour(p))).collect();
        if a.free[Place::Card as usize] > 0 {
            parts.push((larp_core::i18n::text("perf.heaps_free"), a.free[Place::Card as usize], FREE));
        }
        parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1);
        let share = |bytes: u64| (u128::from(bytes) * u128::from(u16::MAX) / u128::from(scale)) as u16;
        let meter = |parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter { parts, mark, thick },
            spans: Vec::new(),
        };
        let stacked = parts.iter().map(|&(_, bytes, c)| (share(bytes), c)).chain([(share(unnamed), UNNAMED)]).collect();
        rows.push(meter(stacked, Some(share(budget)), 4));
        if unnamed > 0 {
            let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
            parts.insert(at, (larp_core::i18n::text("perf.unnamed_vram"), unnamed, UNNAMED));
        }
        let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
        parts.retain(|p| p.1 >= ROW_LEAST);
        if small > 0 {
            parts.push((larp_core::i18n::text("perf.smaller_pools"), small, OTHER));
        }
        for (name, bytes, c) in parts {
            // The remainder's name in the panel's dim tone: its colour is
            // dimmer, as its bar's place is.
            let tone = if c == UNNAMED { Tone::Dim } else { Tone::Rgb(c) };
            let spans = vec![span(0, name, tone), right(size(bytes), Tone::Text)];
            rows.push(Row { band: Band::Plain, spans });
            rows.push(meter(vec![(share(bytes), c)], None, 2));
        }
    }

    impl Sampler {
        fn panel(&self) -> Panel {
            // The title's frames: the last second's rate, large, and its
            // frame time; after the rate, in brackets, what the swap chain
            // was given while frame generation runs.
            let stats = super::ring_stats();
            let (mut n, mut sum) = (0u32, 0.0f32);
            for &ms in self.times.iter().rev() {
                if sum >= RATE_OVER_MS {
                    break;
                }
                (n, sum) = (n + 1, sum + ms);
            }
            let title_fps = if n > 0 && sum > 0.0 {
                Some(f64::from(n) * 1000.0 / f64::from(sum))
            } else {
                stats.fps_1s
            };
            let title_ms = if n > 0 && sum > 0.0 {
                Some(f64::from(sum) / f64::from(n))
            } else {
                stats.frame_ms_1s
            };
            let (each, backend, _, proxy_presents) = super::generation();
            let shown = if proxy_presents {
                // (XeSS-FG / Streamline present generated frames inside their swap chain: title rate times actual shown.)
                (each > 1).then(|| title_fps.map(|fps| fps * f64::from(each))).flatten()
            } else {
                match (self.presents.front(), self.presents.back()) {
                    (Some(&(t0, c0)), Some(&(t1, c1))) if each > 0 && t1 > t0 => {
                        Some((c1 - c0) as f64 / t1.duration_since(t0).as_secs_f64())
                    }
                    _ => None,
                }
            };
            let longest = self.times.iter().copied().fold(0.0f32, f32::max);
            let mut head = Vec::new();
            if let (Some(fps), Some(ms)) = (title_fps, title_ms) {
                let rate = format!("{fps:.0}");
                let mut after = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                if let Some(shown) = shown {
                    let shown = format!("({shown:.0})");
                    let width = shown.chars().count() as u16;
                    head.push(span(after, shown, Tone::Rgb(GENERATED)));
                    after += width + 1;
                }
                head.push(span(after, "fps", Tone::Dim));
                head.push(right(format!("{ms:.1} ms"), Tone::Value));
            } else {
                head.push(span(0, "-", Tone::Dim));
                head.push(span(3, "fps", Tone::Dim));
            }
            let mut rows = vec![Row { band: Band::Head, spans: head }];
            if let Some(fg_line) = super::fg_status_line(each, backend, title_fps) {
                rows.push(Row {
                    band: Band::Plain,
                    spans: vec![span(0, fg_line, Tone::Rgb(GENERATED))],
                });
            }
            // The frames' times, a bar each, the top of the graph the
            // longest (at least 33.3 ms, a frame at 30 fps); one more than
            // half again as long as the median is a hitch.
            let mut sorted: Vec<f32> = self.times.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let top = longest.max(1000.0 / 30.0);
            let bars = self
                .times
                .iter()
                .map(|&ms| {
                    let tone = if ms > 1.5 * median { Tone::Fixed } else { Tone::Value };
                    ((ms / top * 255.0).clamp(0.0, 255.0) as u8, tone)
                })
                .collect();
            rows.push(Row {
                band: Band::Bars(bars),
                spans: Vec::new(),
            });
            // The last minute's frames from the lock-free ring: the slowest
            // hundredth and thousandth, longest, time-weighted target held,
            // hitches, and non-consuming dropped-draw integrity counter.
            if let Some([one, tenth, longest]) = stats.lows {
                rows.push(line(larp_core::i18n::text("perf.1pct_low"), rate_and_time(one), Tone::Value));
                rows.push(line(larp_core::i18n::text("perf.01pct_low"), rate_and_time(tenth), Tone::Value));
                rows.push(line(larp_core::i18n::text("perf.longest"), rate_and_time(longest), Tone::Dim));
            } else {
                for key in ["perf.1pct_low", "perf.01pct_low", "perf.longest"] {
                    rows.push(line(larp_core::i18n::text(key), "-", Tone::Dim));
                }
            }
            if let (Some(p30), Some(p60)) = (stats.held_30_pct, stats.held_60_pct) {
                rows.push(line(
                    larp_core::i18n::text("perf.target_held"),
                    format!("30 fps {p30:.0}% · 60 fps {p60:.0}%"),
                    Tone::Value,
                ));
            } else {
                rows.push(line(larp_core::i18n::text("perf.target_held"), "-", Tone::Dim));
            }
            rows.push(line(
                larp_core::i18n::text("perf.hitches"),
                format!("{}", stats.hitches),
                if stats.hitches > 0 { Tone::Fixed } else { Tone::Dim },
            ));
            let dropped = crate::draw::dropped_now();
            rows.push(line(
                larp_core::i18n::text("perf.dropped"),
                format!("{dropped}"),
                if dropped > 0 { Tone::Fixed } else { Tone::Dim },
            ));
            // The card's last second, from the frame line.
            let [busy, copied] =
                [&BUSY, &COPIED].map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            if !copied.is_nan() {
                let busy = if busy.is_nan() {
                    "-".to_owned()
                } else {
                    format!("{busy:.0}%")
                };
                rows.push(line(
                    "GPU",
                    format!("{busy}  {copied:.0} MB/frame"),
                    Tone::Value,
                ));
            }
            // Memory: the process's committed private memory, labelled
            // Commit, not RAM: it counts pages committed whether in the PC's
            // physical memory or not, so it reads above the resident figure
            // (`crate::host::private_bytes`: one counter, no walk of the
            // working set on the present thread); the card's own memory in
            // use, the target the layer aims to stay under
            // (`crate::cardmem`) and the budget, then that memory by the
            // layer's pools ([`memory`]); and the PC's memory shared with
            // the card once it is used.
            rows.push(line("Commit", format!("{:.1} GB", gb(crate::host::private_bytes())), Tone::Value));
            if let Some(g) = crate::host::host().and_then(|h| h.video_memory_groups()) {
                let over = |group: [u64; 4]| if group[1] > group[0] { Tone::Fixed } else { Tone::Value };
                let figures = crate::cardmem::figures();
                let target = figures.map_or(g[0][0], |f| f.target());
                rows.push(line("VRAM", format!("{:.1} / {:.1} / {:.1} GB", gb(g[0][1]), gb(target), gb(g[0][0])), over(g[0])));
                if figures.is_some_and(|f| g[0][1] > f.target()) {
                    rows.push(Row {
                        band: Band::Plain,
                        spans: vec![span(0, larp_core::i18n::text("perf.vram_over_target"), Tone::Fixed)],
                    });
                }
                memory(&mut rows, g[0][0], g[0][1]);
                if g[1][1] >= 1 << 29 {
                    rows.push(line(
                        larp_core::i18n::text("perf.shared"),
                        format!("{:.1} / {:.1} GB", gb(g[1][1]), gb(g[1][0])),
                        over(g[1]),
                    ));
                }
            }
            // Host pipelines made and loaded so far; and, while any is being
            // made, those being made now and those queued behind them (the
            // queue's count holds both).
            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            rows.push(line(larp_core::i18n::text("perf.pipelines"), format!("{}", made + loaded), Tone::Value));
            if waiting > 0 {
                let queued = waiting.saturating_sub(making);
                rows.push(line(
                    larp_core::i18n::text("perf.compiling"),
                    larp_core::i18n::format("perf.compiling_detail", &[&making, &queued]),
                    Tone::Fixed,
                ));
            }
            Panel { columns: COLUMNS, rows }
        }
    }
}
