//! High-refresh-rate sub-pixel smooth scrolling for discrete mouse wheels on Windows, with
//! zero-drift DWM-phase-locked QPC pacing and finite-time viscous+Coulomb deceleration.
//!
//! Upstream `RgfxScrollGlide.hpp` quantizes discrete wheel notches to whole/half-line steps inside
//! the guest kext, which feels stepped on high-refresh displays, while `RgfxCoast` leads its first
//! momentum step by a fixed 60 Hz frame (`kRgfxCoastLeadNs = 16.67 ms`, a 2.67× velocity lurch at
//! 160 Hz) and trails down to `60 pt/s` (sub-1pt `0,0,1` 53 Hz judder on high-Hz panels).
//!
//! Instead, this module drives discrete mouse wheel notches (with no modifier keys held and not in
//! a locked-mouse game) through a DWM-phase-locked stream of gestures on one
//! monotonic clock (`SDL_GetTicksNS()`):
//! - **First notch** (`ScrollPhase::Began`): emitted immediately for zero first-notch latency.
//! - **Continuous glide & deceleration** (`ScrollPhase::Changed`): paced strictly on an absolute
//!   QPC grid anchored to the display's exact physical refresh period
//!   (`DwmGetCompositionTimingInfo`, adapting dynamically across 60–360 Hz displays), using
//!   viscous + Coulomb friction scaled to the display's refresh period so motion glides smoothly
//!   at native refresh rate and settles to exact zero in finite time without gesture-restart
//!   thrashing, velocity jumps, or sub-1pt tail stutter. Every `Changed` step is quantized to
//!   whole guest points (1/256 fixed multiples of 256) so zero-point Ring 0 traffic is never sent.
//! - **New target**: a further notch after a large cursor move ends the old gesture and starts
//!   another with the next step. Only the phase changes. The integrator and pacer keep running.
//! - **Clean stop** (`ScrollPhase::Ended`, `coast: false`): closes the gesture cleanly once
//!   settled (or `ScrollPhase::Cancelled` on key/button/focus cancel) and disarms the pacer (0%
//!   idle CPU, 0 Ring 0 IRQs/sec).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use reims_vgpu_vulkan::core::sync::{Condvar, Mutex};
use reims_vgpu_vulkan::core::work::spawn_named;
use reims_vgpu_vulkan::os::OsThreads;

use crate::config::ScrollPhase;

/// Default scroll distance per single mouse wheel notch, in macOS points.
const DEFAULT_STEP_POINTS: f64 = 52.0;

/// Viscous exponential ease time constant, in seconds. Gives crisp initial response while keeping
/// rapid multi-notch flicks fluid and controllable across any refresh rate (60–360 Hz).
const TAU_SECONDS: f64 = 0.088;

/// Constant Coulomb friction component expressed in points per physical refresh frame.
/// Scaled dynamically by `1 / period_s` so exponential ease reaches exact zero in finite time
/// without a long sub-1pt tail.
const COULOMB_POINTS_PER_FRAME: f64 = 0.35;

/// Minimum whole-point step emitted per active frame before snapping cleanly to rest, preventing
/// sub-1pt `0, 1, 0, 1` frame-drop judder during the deceleration tail.
const MIN_TAIL_STEP_POINTS: f64 = 0.75;

/// Remaining distance threshold (in points) below which an axis snaps cleanly to rest.
const SETTLE_POINTS: f64 = 0.25;

/// Gap between notches (in ns) within which consecutive notches ramp up velocity smoothly.
const BURST_GAP_NS: u64 = 220_000_000;

/// Maximum consecutive notch burst counter for velocity ramp.
const BURST_MAX: u32 = 10;

/// Ergonomic cap on queued remaining scroll distance per axis (in macOS points). Prevents
/// sustained high-rate wheel spinning (e.g., 25 Hz continuous notches) from building runaway
/// backlog velocity (~3,500+ pt/s) that thrashes virtualized collection views while keeping
/// single notches crisp and rapid flicks fluid at native display refresh rate.
const MAX_REMAINING_POINTS: f64 = 480.0;

/// Maximum dt clamped per tick, in seconds, preventing jumps after host stalls.
const MAX_DT_SECONDS: f64 = 0.05;

/// Minimum dt clamped per tick, in seconds.
const MIN_DT_SECONDS: f64 = 0.0005;

/// One smooth-scroll event ready to send to `PointerMotion::scrolled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SmoothEmit {
    /// Delta in 1/256 points (whole-point multiples during `Changed` so every guest dispatch moves
    /// visibly with zero wasted Ring 0 traffic).
    pub(crate) delta: (i32, i32),
    /// macOS scroll gesture phase.
    pub(crate) phase: ScrollPhase,
    /// Always `false` for host-paced finite-time easing (kept for `GuestScroll` wire parity).
    pub(crate) coast: bool,
    /// When `true`, caller calls `motion.end_glide()` before dispatching so any prior guest glide
    /// or coast stops cleanly without fighting the new gesture.
    pub(crate) end_prior_coast: bool,
}

/// Whether host-side smooth scrolling is enabled (`REIMS_VGPU_SMOOTH_SCROLL`, default ON; set to
/// `0`/`false`/`off`/`no` to disable and forward raw wheel events directly).
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| enabled_from(std::env::var("REIMS_VGPU_SMOOTH_SCROLL").ok().as_deref()))
}

/// Pure parser for `REIMS_VGPU_SMOOTH_SCROLL`: defaults to `true`, disabled on
/// `0`/`false`/`off`/`no` (case-insensitive).
fn enabled_from(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        let v = v.trim();
        v == "0"
            || v.eq_ignore_ascii_case("false")
            || v.eq_ignore_ascii_case("off")
            || v.eq_ignore_ascii_case("no")
    })
}

/// Points per single wheel notch (`REIMS_VGPU_SMOOTH_SCROLL_STEP`, default [`DEFAULT_STEP_POINTS`]).
fn step_points() -> f64 {
    static STEP: OnceLock<f64> = OnceLock::new();
    *STEP.get_or_init(|| {
        std::env::var("REIMS_VGPU_SMOOTH_SCROLL_STEP")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|&v| v.is_finite() && (8.0..=240.0).contains(&v))
            .unwrap_or(DEFAULT_STEP_POINTS)
    })
}

/// Target pacer period in nanoseconds (clamped to 60..=360 Hz): honors explicit
/// `REIMS_VGPU_WINDOW_REFRESH_RATE`, else the primary display's live refresh rate (refining to
/// DWM's exact fractional period whenever DWM matches within `+/- 1%`), falling back cleanly to
/// DWM or 60 Hz under RDP / headless mode.
pub(crate) fn target_period_ns() -> u64 {
    let env_hz = std::env::var("REIMS_VGPU_WINDOW_REFRESH_RATE")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|&v| v.is_finite() && v >= 30.0);
    let screen_hz = crate::screens::host_screens()
        .into_iter()
        .next()
        .map(|s| s.refresh_hz)
        .filter(|&v| v.is_finite() && v >= 30.0);
    #[cfg(target_os = "windows")]
    let dwm_period_ns = super::super::windows::dwm_vblank_timing().map(|t| t.period_ns);
    #[cfg(not(target_os = "windows"))]
    let dwm_period_ns: Option<u64> = None;
    select_target_period_ns(env_hz, screen_hz, dwm_period_ns)
}

/// Pure refresh-period selector covering mixed-Hz multi-monitor setups, RDP, and headless hosts.
fn select_target_period_ns(
    env_hz: Option<f64>,
    screen_hz: Option<f64>,
    dwm_period_ns: Option<u64>,
) -> u64 {
    let configured_ns = env_hz.or(screen_hz).map(|hz| {
        let clamped = hz.clamp(60.0, 360.0);
        (1_000_000_000.0 / clamped).round() as u64
    });
    match (configured_ns, dwm_period_ns) {
        (Some(cfg_ns), Some(dwm_ns)) if dwm_ns.abs_diff(cfg_ns).saturating_mul(100) <= cfg_ns => {
            dwm_ns.clamp(2_777_778, 16_666_667)
        }
        (Some(cfg_ns), _) => cfg_ns.clamp(2_777_778, 16_666_667),
        (None, Some(dwm_ns)) => dwm_ns.clamp(2_777_778, 16_666_667),
        (None, None) => 16_666_667, // 60 Hz universal headless/RDP fallback
    }
}

/// The display only offers a configured rate up to its own. Use the screen this
/// window is on, even when another monitor supplies DWM's primary clock.
fn gesture_period_ns(requested_mhz: Option<u32>, screen: std::time::Duration) -> u64 {
    let panel = u64::try_from(screen.as_nanos()).unwrap_or(u64::MAX);
    let requested = requested_mhz.filter(|&mhz| mhz > 0).map_or(0, |mhz| {
        (1_000_000_000_000 + u64::from(mhz) / 2) / u64::from(mhz)
    });
    panel.max(requested).clamp(2_777_778, 16_666_667)
}

/// One axis of smooth-scroll state (in macOS points).
#[derive(Debug, Default)]
struct Axis {
    /// Distance still to scroll, in points (positive = up or left).
    remaining: f64,
    /// Sub-point remainder (in points) carried across ticks so integer-point emission never loses
    /// scroll distance.
    frac_pts: f64,
    /// Timestamp (ns) of the last wheel notch on this axis.
    last_notch_ns: u64,
    /// Consecutive same-direction rapid notches for velocity ramp.
    burst: u32,
    /// Sign of the last notch (+1 or -1).
    last_sign: i8,
}

impl Axis {
    /// Adds `lines` (in wheel lines, signed) at `now_ns`. Reversing direction cancels any
    /// remaining opposing scroll immediately so responsiveness stays crisp.
    fn add(&mut self, lines: f64, now_ns: u64, base_points: f64) {
        if !lines.is_finite() || lines == 0.0 {
            return;
        }
        let sign: i8 = if lines > 0.0 { 1 } else { -1 };
        if self.last_sign != 0 && self.last_sign != sign {
            self.remaining = 0.0;
            self.frac_pts = 0.0;
            self.burst = 0;
        }
        let gap_ns = now_ns.saturating_sub(self.last_notch_ns);
        if self.last_sign == sign && self.last_notch_ns != 0 && gap_ns < BURST_GAP_NS {
            self.burst = (self.burst + 1).min(BURST_MAX);
        } else {
            self.burst = 0;
        }
        self.last_notch_ns = now_ns;
        self.last_sign = sign;

        // Smooth velocity ramp: 1.0x for single ticks, ergonomically capped at 1.85x on fast
        // continuous flicks so sustained 25 Hz spinning never thrashes virtualized app views.
        let speed_boost = if self.burst == 0 {
            1.0
        } else {
            let gap_ms = (gap_ns as f64 / 1_000_000.0).clamp(10.0, 220.0);
            let pace = (120.0 / gap_ms).clamp(1.0, 1.75);
            let ramp = 1.0 + (f64::from(self.burst) / f64::from(BURST_MAX)) * (pace - 1.0) * 1.15;
            ramp.min(1.85)
        };
        self.remaining = (self.remaining + lines * base_points * speed_boost)
            .clamp(-MAX_REMAINING_POINTS, MAX_REMAINING_POINTS);
    }

    /// Advances the axis by `dt_s` seconds for a display refreshing every `period_s` seconds and
    /// returns the delta in 1/256 points (whole-point aligned so every dispatched event moves
    /// visibly in `RgfxPointerDevice::scrollPoints`).
    ///
    /// Uses viscous exponential decay plus refresh-scaled Coulomb friction and enforces a `>= 1 pt`
    /// whole-point floor (snapping cleanly to rest once `raw_step < 0.75 pt` and remaining distance
    /// is exhausted) so every active frame moves smoothly with zero `0, 1, 0, 1` dropped-frame tail
    /// judder.
    fn step(&mut self, dt_s: f64, period_s: f64, _ensure_whole_point: bool) -> i32 {
        if self.remaining == 0.0 {
            return 0;
        }
        let alpha = 1.0 - (-dt_s / TAU_SECONDS).exp();
        let friction = (COULOMB_POINTS_PER_FRAME * (dt_s / period_s)).min(self.remaining.abs());
        let raw_step = self.remaining * alpha + self.remaining.signum() * friction;
        let mut delta_pts = if raw_step.abs() >= self.remaining.abs() {
            let all = self.remaining;
            self.remaining = 0.0;
            all
        } else if raw_step.abs() < MIN_TAIL_STEP_POINTS {
            if self.remaining.abs() <= 1.5 {
                let all = self.remaining;
                self.remaining = 0.0;
                all
            } else {
                let step = self.remaining.signum();
                self.remaining -= step;
                step
            }
        } else {
            let mut step = raw_step;
            if step.abs() < 1.0 && self.remaining.abs() >= 1.0 {
                step = step.signum();
            }
            self.remaining -= step;
            step
        };
        if self.remaining.abs() < SETTLE_POINTS {
            delta_pts += self.remaining;
            self.remaining = 0.0;
        }
        let exact_pts = delta_pts + self.frac_pts;
        let whole_pts = if self.remaining == 0.0 {
            self.frac_pts = 0.0;
            exact_pts.round()
        } else {
            let mut whole = exact_pts.trunc();
            if whole == 0.0 && exact_pts != 0.0 {
                whole = exact_pts.signum();
            }
            self.frac_pts = exact_pts - whole;
            whole
        };
        let fixed_256 = whole_pts * 256.0;
        fixed_256.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
    }

    fn is_active(&self) -> bool {
        self.remaining != 0.0
    }

    fn cancel(&mut self) {
        self.remaining = 0.0;
        self.frac_pts = 0.0;
        self.last_notch_ns = 0;
        self.burst = 0;
        self.last_sign = 0;
    }
}

/// AppKit latches a phased gesture to the view under the cursor at Began.
/// A stream of wheel detents can outlive a move to another pane. Track the
/// guest cursor at real detents only, so moving during a glide cannot start
/// a gesture. The integrator and the display clock continue unchanged.
#[derive(Debug, Default)]
pub(crate) struct WheelTarget {
    origin: Option<(u16, u16)>,
    pending: bool,
}

impl WheelTarget {
    pub(crate) fn notch(&mut self, active: bool, cursor: Option<(u16, u16)>, mode: (u16, u16)) {
        if !active {
            self.origin = cursor;
            self.pending = false;
            return;
        }
        let Some(now) = cursor else { return };
        let start = *self.origin.get_or_insert(now);
        // A small wobble during a flick must not interrupt scrolling. Scale
        // with the guest's short edge to allow the same motion on HiDPI.
        let distance = (mode.0.min(mode.1) / 12).max(32);
        if start.0.abs_diff(now.0).max(start.1.abs_diff(now.1)) >= distance {
            self.origin = Some(now);
            self.pending = true;
        }
    }

    /// Split only at a non-empty moving step. A cancellation or the final
    /// step closes the original gesture and must not open a new one.
    pub(crate) fn split(&mut self, step: &SmoothEmit) -> bool {
        if step.phase != ScrollPhase::Changed {
            self.pending = false;
            return false;
        }
        step.delta != (0, 0) && std::mem::take(&mut self.pending)
    }
}

/// Per-window two-axis smooth-scroll state, living on the UI thread inside [`super::input::Input`].
#[derive(Debug)]
pub(crate) struct SmoothScroll {
    up: Axis,
    left: Axis,
    /// Whether a `ScrollPhase::Began` gesture is currently open in the guest.
    gesture_open: bool,
    /// Monotonic timestamp (`SDL_GetTicksNS()`) of the last emitted step.
    last_tick_ns: u64,
    /// Display refresh period in nanoseconds used for pacing and refresh-scaled deceleration.
    period_ns: u64,
}

impl Default for SmoothScroll {
    fn default() -> Self {
        Self {
            up: Axis::default(),
            left: Axis::default(),
            gesture_open: false,
            last_tick_ns: 0,
            period_ns: 6_250_000,
        }
    }
}

impl SmoothScroll {
    /// Adds a discrete wheel event (`lines_up`, `lines_left`, in device direction) at monotonic
    /// timestamp `now_ns` (`SDL_GetTicksNS()`).
    ///
    /// - When no gesture is open (`!was_open`), emits immediately (`ScrollPhase::Began` if further
    ///   frames remain, or `ScrollPhase::None` for a single-step settle so no unclosed `Began` is
    ///   ever left in the guest) for zero first-notch latency.
    /// - When a gesture is ALREADY open and paced on the display's DWM grid (`was_open`),
    ///   accumulates distance without overwriting `last_tick_ns`, returning `None` unless a full
    ///   refresh period has already elapsed — so mid-frame notches never suppress the next
    ///   DWM-locked pacer tick.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn push(
        &mut self,
        lines: (f64, f64),
        now_ns: u64,
        refresh: std::time::Duration,
    ) -> Option<SmoothEmit> {
        let period_ns = if !self.gesture_open {
            gesture_period_ns(crate::env::settings().refresh_mhz, refresh)
        } else {
            self.period_ns
        };
        self.push_with_period(lines, now_ns, period_ns)
    }

    /// Core implementation of [`Self::push`] taking an explicit display `period_ns` (applied when
    /// opening a new gesture) so unit tests run deterministically on headless CI runners regardless
    /// of host monitor refresh rate.
    fn push_with_period(
        &mut self,
        lines: (f64, f64),
        now_ns: u64,
        period_ns: u64,
    ) -> Option<SmoothEmit> {
        if !self.gesture_open {
            self.period_ns = period_ns;
        }
        let was_open = self.gesture_open;
        let base = step_points();
        self.up.add(lines.0, now_ns, base);
        self.left.add(lines.1, now_ns, base);

        if was_open && now_ns.saturating_sub(self.last_tick_ns) < self.period_ns {
            return None;
        }

        let period_s = (self.period_ns as f64 / 1e9).clamp(0.0025, 0.0167);
        let dt_s = if was_open && now_ns > self.last_tick_ns {
            ((now_ns - self.last_tick_ns) as f64 / 1e9).clamp(period_s * 0.5, MAX_DT_SECONDS)
        } else {
            period_s
        };
        self.last_tick_ns = now_ns;
        let delta = (
            self.up.step(dt_s, period_s, !was_open),
            self.left.step(dt_s, period_s, !was_open),
        );
        let still_active = self.up.is_active() || self.left.is_active();
        self.gesture_open = still_active;

        let phase = match (was_open, still_active) {
            (false, true) => ScrollPhase::Began,
            (false, false) => ScrollPhase::None,
            (true, true) => ScrollPhase::Changed,
            (true, false) => ScrollPhase::Ended,
        };
        Some(SmoothEmit {
            delta,
            phase,
            coast: false,
            end_prior_coast: !was_open,
        })
    }

    /// Advances an active smooth-scroll animation on a pacer tick at monotonic `now_ns`
    /// (`SDL_GetTicksNS()`).
    ///
    /// Enforces a half-period minimum spacing guard (matching `initial_deadline_qpc`'s minimum
    /// 5/8-period first-tick lead so tick #1 is never dropped while spurious sub-half-period
    /// wakes are ignored) and closes the gesture cleanly with `ScrollPhase::Ended` once settled.
    pub(crate) fn tick(&mut self, now_ns: u64) -> Option<SmoothEmit> {
        if !self.gesture_open {
            return None;
        }
        // Accept the DWM-anchored first tick (scheduled >= 5/8 period after push) and normal
        // timer jitter while rejecting spurious early wakes.
        let min_gap_ns = (self.period_ns / 2).max(1_500_000);
        if now_ns <= self.last_tick_ns || now_ns - self.last_tick_ns < min_gap_ns {
            return None;
        }

        let period_s = (self.period_ns as f64 / 1e9).clamp(0.0025, 0.0167);
        let dt_s =
            ((now_ns - self.last_tick_ns) as f64 / 1e9).clamp(MIN_DT_SECONDS, MAX_DT_SECONDS);
        self.last_tick_ns = now_ns;
        let delta = (
            self.up.step(dt_s, period_s, false),
            self.left.step(dt_s, period_s, false),
        );
        let still_active = self.up.is_active() || self.left.is_active();
        if !still_active {
            self.gesture_open = false;
            self.last_tick_ns = 0;
            return Some(SmoothEmit {
                delta,
                phase: ScrollPhase::Ended,
                coast: false,
                end_prior_coast: false,
            });
        }
        (delta != (0, 0)).then_some(SmoothEmit {
            delta,
            phase: ScrollPhase::Changed,
            coast: false,
            end_prior_coast: false,
        })
    }

    /// Whether an active smooth-scroll gesture requires host pacer ticks.
    pub(crate) fn is_active(&self) -> bool {
        self.gesture_open
    }

    /// Immediately stops any in-flight smooth scroll gesture. Returns a `ScrollPhase::Cancelled`
    /// event when a gesture was open in the guest so the caller can cleanly close it.
    pub(crate) fn cancel(&mut self) -> Option<SmoothEmit> {
        self.up.cancel();
        self.left.cancel();
        self.last_tick_ns = 0;
        if std::mem::replace(&mut self.gesture_open, false) {
            Some(SmoothEmit {
                delta: (0, 0),
                phase: ScrollPhase::Cancelled,
                coast: false,
                end_prior_coast: true,
            })
        } else {
            None
        }
    }
}

/// High-resolution zero-drift QPC-grid pacer that wakes the UI thread via a dedicated scroll-tick
/// event ONLY while a smooth-scroll gesture is active.
#[cfg(target_os = "windows")]
#[cfg_attr(test, allow(dead_code))]
mod pacer {
    use super::*;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateWaitableTimerExW, INFINITE, SetWaitableTimer, WaitForSingleObject,
    };

    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static PERIOD_NS: AtomicU64 = AtomicU64::new(6_250_200);
    static LOCK: Mutex<()> = Mutex::new(());
    static WAKE_THREAD: Condvar = Condvar::new();
    static STARTED: OnceLock<()> = OnceLock::new();

    /// Ensures the pacer thread is running and armed for `period_ns`.
    pub(crate) fn arm(period_ns: u64) {
        PERIOD_NS.store(period_ns.clamp(2_777_778, 16_666_667), Ordering::Relaxed);
        STARTED.get_or_init(|| {
            spawn_named(&OsThreads::new(), "reims-vgpu.scroll-pacer", 0, run);
        });
        if !ACTIVE.swap(true, Ordering::AcqRel) {
            let _guard = LOCK.lock();
            WAKE_THREAD.notify_one();
        }
    }

    /// Parks the pacer thread with zero CPU usage when no active smooth scroll is running.
    pub(crate) fn disarm() {
        ACTIVE.store(false, Ordering::Release);
    }

    /// Computes the next absolute QPC deadline anchored to DWM's physical VBlank phase when DWM
    /// composition timing is available and matches `target_period_ns` within `+/- 1%` (so mixed-Hz
    /// multi-monitor windows never lock onto another monitor's rate), else uses pure monotonic QPC
    /// at `target_period_ns` (RDP / headless / mixed-Hz safe).
    fn initial_deadline_qpc(
        now_qpc: i64,
        qpc_freq: i64,
        target_period_ns: u64,
    ) -> (i64, i64, bool) {
        select_deadline_qpc(
            now_qpc,
            qpc_freq,
            target_period_ns,
            super::super::super::windows::dwm_vblank_timing(),
        )
    }

    /// Pure QPC deadline selector testable across mixed-Hz monitors, RDP, and headless modes.
    pub(super) fn select_deadline_qpc(
        now_qpc: i64,
        qpc_freq: i64,
        target_period_ns: u64,
        dwm: Option<super::super::super::windows::DwmTiming>,
    ) -> (i64, i64, bool) {
        if let Some(timing) = dwm
            && timing.qpc_refresh_period > 0
            && timing.qpc_vblank > 0
            && timing
                .period_ns
                .abs_diff(target_period_ns)
                .saturating_mul(100)
                <= target_period_ns
        {
            let period = timing.qpc_refresh_period;
            // Lead physical VBlank by ~25% of one refresh (~1.56 ms at 160 Hz) so the event lands
            // before macOS composites the next VBLANK frame.
            let lead = period / 4;
            let anchor = timing.qpc_vblank.saturating_sub(lead);
            let diff = now_qpc.saturating_sub(anchor);
            let steps = if diff >= 0 { diff / period + 1 } else { 0 };
            let next = anchor.saturating_add(steps.saturating_mul(period));
            // Keep first wake at least 5/8 of a period away (safely above SmoothScroll::tick's
            // 1/2-period guard) so tick #1 always locks cleanly onto DWM phase without being
            // dropped.
            let min_lead = period.saturating_mul(5) / 8;
            let deadline = if next.saturating_sub(now_qpc) < min_lead {
                next.saturating_add(period)
            } else {
                next
            };
            if deadline > now_qpc {
                return (deadline, period, true);
            }
        }
        let period = ((u128::from(target_period_ns) * u128::from(qpc_freq.max(1) as u64))
            / 1_000_000_000u128)
            .max(1) as i64;
        (now_qpc.saturating_add(period), period, false)
    }

    fn run() {
        super::super::super::windows::boost_interactive_thread("reims-vgpu.scroll-pacer");
        let qpc_freq = super::super::super::windows::qpc_frequency();
        // SAFETY: creating a private unnamed high-resolution waitable timer owned by this thread.
        let timer: HANDLE = unsafe {
            let hi = CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            );
            if !hi.is_null() {
                hi
            } else {
                CreateWaitableTimerExW(null(), null(), 0, TIMER_ALL_ACCESS)
            }
        };

        let mut next_qpc: i64 = 0;
        let mut period_qpc: i64 = 0;
        let mut logged = false;

        loop {
            if !ACTIVE.load(Ordering::Acquire) {
                let mut guard = LOCK.lock();
                while !ACTIVE.load(Ordering::Acquire) {
                    WAKE_THREAD.wait(&mut guard);
                }
                next_qpc = 0;
            }
            let now_qpc = super::super::super::windows::qpc_now();
            if next_qpc == 0 {
                let fallback_ns = PERIOD_NS.load(Ordering::Relaxed);
                let (deadline, period, dwm_locked) =
                    initial_deadline_qpc(now_qpc, qpc_freq, fallback_ns);
                next_qpc = deadline;
                period_qpc = period.max(1);
                if !logged {
                    logged = true;
                    let hz = qpc_freq as f64 / period_qpc as f64;
                    let ns = (u128::from(period_qpc as u64) * 1_000_000_000u128)
                        / u128::from(qpc_freq.max(1) as u64);
                    log::info!(
                        "smooth_scroll: high-res pacer armed (period {ns} ns / {hz:.2} Hz, \
                         dwm_phase_locked={dwm_locked}, finite-time DWM ease enabled)"
                    );
                }
            }

            let rem_qpc = next_qpc.saturating_sub(now_qpc);
            if rem_qpc > 0 {
                let rem_ns = ((u128::from(rem_qpc as u64) * 1_000_000_000u128)
                    / u128::from(qpc_freq.max(1) as u64)) as u64;
                if rem_ns > 0 {
                    if !timer.is_null() {
                        let due_100ns = -((rem_ns.div_ceil(100)).max(1) as i64);
                        // SAFETY: `timer` is a live waitable timer handle created above.
                        let ok = unsafe {
                            SetWaitableTimer(timer, &raw const due_100ns, 0, None, null_mut(), 0)
                        };
                        if ok != 0 {
                            // SAFETY: waiting on our own timer handle.
                            unsafe { WaitForSingleObject(timer, INFINITE) };
                        } else {
                            std::thread::sleep(std::time::Duration::from_nanos(rem_ns));
                        }
                    } else {
                        std::thread::sleep(std::time::Duration::from_nanos(rem_ns));
                    }
                }
                while ACTIVE.load(Ordering::Acquire)
                    && super::super::super::windows::qpc_now() < next_qpc
                {
                    std::thread::yield_now();
                }
            }

            // Advance on the exact absolute QPC grid (zero cumulative drift); re-anchor only if
            // delayed by more than 2 full refresh periods.
            let after_qpc = super::super::super::windows::qpc_now();
            next_qpc = next_qpc.saturating_add(period_qpc);
            if after_qpc.saturating_sub(next_qpc) > period_qpc.saturating_mul(2) {
                next_qpc = after_qpc.saturating_add(period_qpc);
            }

            if ACTIVE.load(Ordering::Acquire) {
                super::super::ui::wake_scroll_tick();
            }
        }
        #[allow(unreachable_code)]
        if !timer.is_null() {
            // SAFETY: unreachable cleanup.
            unsafe { CloseHandle(timer) };
        }
    }
}

#[cfg(target_os = "windows")]
impl SmoothScroll {
    /// Drive the timer and the gesture's step guard with the same period.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn arm_pacer(&self) {
        pacer::arm(self.period_ns);
    }
}

/// Disarms the high-res pacer on Windows.
#[cfg(target_os = "windows")]
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn disarm_pacer() {
    pacer::disarm();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_wheel_target_splits_once_and_preserves_the_next_step() {
        let mut target = WheelTarget::default();
        let mode = (3840, 2160);
        let mut scroll = SmoothScroll::default();
        let period = 6_250_000;
        let now = 1_000_000_000;
        target.notch(false, Some((800, 600)), mode);
        let first = scroll.push_with_period((1.0, 0.0), now, period).unwrap();
        assert!(!target.split(&first));
        target.notch(true, Some((830, 625)), mode);
        target.notch(true, None, mode);
        assert!(!target.split(&scroll.tick(now + period).unwrap()));
        target.notch(true, Some((2050, 690)), mode);
        let step = scroll.tick(now + 2 * period).unwrap();
        assert!(target.split(&step));
        assert!(!target.split(&step));
        target.notch(true, Some((2050, 480)), mode);
        assert!(!target.split(&scroll.cancel().unwrap()));
        assert!(!target.split(&step));
        target.notch(false, None, mode);
        target.notch(true, Some((800, 500)), mode);
        assert!(!target.split(&step));
    }

    #[test]
    fn smooth_scroll_glides_at_native_hz_and_settles_cleanly_without_coast_jump() {
        const PERIOD_160HZ: u64 = 6_250_000;
        let mut s = SmoothScroll::default();
        let mut now = 1_000_000_000u64;
        let first = s
            .push_with_period((1.0, 0.0), now, PERIOD_160HZ)
            .expect("initial notch emits Began immediately");
        assert_eq!(first.phase, ScrollPhase::Began);
        assert!(!first.coast);
        assert!(first.end_prior_coast);
        assert!(first.delta.0 >= 256, "first step must be >= 1 whole point");
        assert_eq!(first.delta.0 % 256, 0, "steps are whole-point aligned");
        assert!(s.is_active());

        // Spurious wake < half a period later (e.g. WM_MOUSEMOVE) must NOT fire a scroll tick.
        assert_eq!(s.tick(now + 1_000_000), None);
        assert_eq!(s.tick(now + 2_500_000), None);

        // First DWM-aligned wake at 5/8 period (~3.9 ms at 160 Hz) MUST fire (never dropped!).
        let mut total_256 = i64::from(first.delta.0);
        let mut changed_count = 0u32;
        let mut ended_emit = None;
        now += 4_000_000;
        let first_tick = s
            .tick(now)
            .expect("first DWM-locked tick at 5/8 period must not be dropped");
        assert_eq!(first_tick.phase, ScrollPhase::Changed);
        assert!(!first_tick.coast);
        assert!(first_tick.delta.0 >= 256);
        assert_eq!(first_tick.delta.0 % 256, 0);
        total_256 += i64::from(first_tick.delta.0);
        changed_count += 1;

        let mut skipped_active_ticks = 0u32;
        for _ in 0..80 {
            now += PERIOD_160HZ; // 160 Hz
            match s.tick(now) {
                Some(emit) => {
                    assert!(
                        !emit.coast,
                        "host-paced finite ease never triggers 16.67ms RgfxCoast jump"
                    );
                    assert_eq!(emit.delta.0 % 256, 0, "emitted step is whole-point aligned");
                    total_256 += i64::from(emit.delta.0);
                    match emit.phase {
                        ScrollPhase::Changed => {
                            assert!(
                                emit.delta.0 >= 256,
                                "active Changed must carry >= 1 whole point"
                            );
                            changed_count += 1;
                        }
                        ScrollPhase::Ended => {
                            ended_emit = Some(emit);
                            break;
                        }
                        other => panic!("unexpected phase {other:?}"),
                    }
                }
                None => {
                    skipped_active_ticks += 1;
                }
            }
        }
        assert_eq!(
            skipped_active_ticks, 0,
            "active deceleration tail must never skip frames with 0-point ticks"
        );
        assert!(
            changed_count >= 14,
            "expected smooth multi-frame 160 Hz glide: {changed_count}"
        );
        let ended = ended_emit.expect("single notch must settle cleanly in finite time");
        assert_eq!(ended.phase, ScrollPhase::Ended);
        assert!(!s.is_active(), "host pacer must disarm once settled");
        // Total scrolled distance preserves the 1-notch target (~52 pt = 13,312 units) within 2 pt.
        let total_pts = total_256 as f64 / 256.0;
        assert!(
            (total_pts - DEFAULT_STEP_POINTS).abs() <= 2.0,
            "total distance {total_pts:.2} pt should match {DEFAULT_STEP_POINTS} pt"
        );

        // Also verify deterministic 60 Hz glide & settle (headless/standard panel cadence).
        const PERIOD_60HZ: u64 = 16_666_667;
        let mut s60 = SmoothScroll::default();
        let mut t60 = 2_000_000_000u64;
        let first60 = s60
            .push_with_period((1.0, 0.0), t60, PERIOD_60HZ)
            .expect("60 Hz notch emits Began immediately");
        assert_eq!(first60.phase, ScrollPhase::Began);
        let mut total60 = i64::from(first60.delta.0);
        let mut ended60 = false;
        for _ in 0..40 {
            t60 += PERIOD_60HZ;
            let emit = s60
                .tick(t60)
                .expect("60 Hz tick emits every frame until settled");
            assert_eq!(emit.delta.0 % 256, 0);
            total60 += i64::from(emit.delta.0);
            if emit.phase == ScrollPhase::Ended {
                ended60 = true;
                break;
            }
        }
        assert!(ended60 && !s60.is_active());
        assert!(((total60 as f64 / 256.0) - DEFAULT_STEP_POINTS).abs() <= 2.0);
    }

    #[test]
    fn smooth_scroll_medium_cadence_notches_stay_one_unbroken_gesture() {
        const PERIOD_160HZ: u64 = 6_250_000;
        let mut s = SmoothScroll::default();
        let mut now = 1_000_000_000u64;
        let first = s
            .push_with_period((1.0, 0.0), now, PERIOD_160HZ)
            .expect("notch 1 emits Began");
        assert_eq!(first.phase, ScrollPhase::Began);

        // Simulate medium-speed browsing (notches every 80 ms — previously thrashed at 50 ms).
        let mut next_notch = now + 80_000_000;
        let mut notches_sent = 1u32;
        for _ in 0..45 {
            now += PERIOD_160HZ;
            if notches_sent < 4 && now >= next_notch {
                if let Some(emit) = s.push_with_period((1.0, 0.0), now, PERIOD_160HZ) {
                    assert_eq!(
                        emit.phase,
                        ScrollPhase::Changed,
                        "medium-speed notch must NOT restart gesture"
                    );
                }
                notches_sent += 1;
                next_notch += 80_000_000;
            }
            if let Some(emit) = s.tick(now) {
                assert_eq!(
                    emit.phase,
                    ScrollPhase::Changed,
                    "gesture must remain unbroken across 80 ms notch spacing"
                );
            }
        }
        assert!(
            s.is_active(),
            "gesture stays continuously active while scrolling"
        );
    }

    #[test]
    fn smooth_scroll_mid_frame_push_does_not_suppress_next_160hz_tick() {
        const PERIOD_160HZ: u64 = 6_250_000;
        let mut s = SmoothScroll::default();
        let t0 = 1_000_000_000u64;
        let first = s
            .push_with_period((1.0, 0.0), t0, PERIOD_160HZ)
            .expect("first notch emits Began");
        assert_eq!(first.phase, ScrollPhase::Began);

        // Second notch lands mid-frame (+3.5 ms into a 6.25 ms frame): must accumulate cleanly
        // without emitting an unaligned step or overwriting last_tick_ns.
        assert_eq!(
            s.push_with_period((1.0, 0.0), t0 + 3_500_000, PERIOD_160HZ),
            None
        );

        // The scheduled 160 Hz DWM tick at +6.25 ms MUST still fire squarely on the grid!
        let on_grid = s
            .tick(t0 + PERIOD_160HZ)
            .expect("mid-frame push must not suppress the next 160 Hz tick");
        assert_eq!(on_grid.phase, ScrollPhase::Changed);
        assert!(
            on_grid.delta.0 > first.delta.0,
            "accumulated second notch boosts next tick"
        );

        // Another notch arriving +2 ms after tick 1 also leaves tick 2 at +12.50 ms intact.
        assert_eq!(
            s.push_with_period((1.0, 0.0), t0 + 8_250_000, PERIOD_160HZ),
            None
        );
        let tick2 = s
            .tick(t0 + PERIOD_160HZ * 2)
            .expect("subsequent mid-frame push must not suppress tick 2");
        assert_eq!(tick2.phase, ScrollPhase::Changed);
    }

    #[test]
    fn smooth_scroll_reversing_direction_and_cancel_behave_cleanly() {
        const PERIOD_160HZ: u64 = 6_250_000;
        let mut s = SmoothScroll::default();
        let t0 = 1_000_000_000u64;
        let up = s
            .push_with_period((1.0, 0.0), t0, PERIOD_160HZ)
            .expect("first notch emits Began");
        assert!(up.delta.0 > 0);
        assert_eq!(up.phase, ScrollPhase::Began);

        // Reversal after >= 1 period emits immediately in the opposite direction.
        let down = s
            .push_with_period((-1.0, 0.0), t0 + PERIOD_160HZ * 2, PERIOD_160HZ)
            .expect("push after full period emits immediately");
        assert!(down.delta.0 < 0);
        assert_eq!(down.phase, ScrollPhase::Changed);

        let cancelled = s.cancel();
        assert_eq!(
            cancelled,
            Some(SmoothEmit {
                delta: (0, 0),
                phase: ScrollPhase::Cancelled,
                coast: false,
                end_prior_coast: true,
            })
        );
        assert!(!s.is_active());
        assert_eq!(s.cancel(), None);

        // Tiny single-step impulse that settles immediately never leaves an unclosed Began.
        let tiny = s
            .push_with_period((0.001, 0.0), t0 + 50_000_000, PERIOD_160HZ)
            .expect("tiny push emits single event");
        assert_eq!(tiny.phase, ScrollPhase::None);
        assert!(!s.is_active());
    }

    #[test]
    fn a_wheel_uses_the_rate_offered_to_its_guest_on_this_screen() {
        use std::time::Duration;
        let panel = Duration::from_nanos(6_944_444);
        assert_eq!(gesture_period_ns(Some(160_000), panel), 6_944_444);
        assert_eq!(gesture_period_ns(Some(120_000), panel), 8_333_333);
        assert_eq!(gesture_period_ns(None, panel), 6_944_444);
        assert_eq!(
            gesture_period_ns(Some(160_000), Duration::from_nanos(6_250_200)),
            6_250_200
        );
        assert_eq!(
            gesture_period_ns(Some(160_000), Duration::from_nanos(4_166_667)),
            6_250_000
        );
    }

    #[test]
    fn smooth_scroll_kill_switch_and_mixed_hz_or_headless_fallbacks() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("1")));
        assert!(enabled_from(Some("true")));
        for off in ["0", " 0 ", "false", "FALSE", "off", "OFF", "no", "NO"] {
            assert!(
                !enabled_from(Some(off)),
                "expected {off:?} to disable smooth scroll"
            );
        }

        // Headless / RDP (no env, no screen, no DWM) falls back safely to 60 Hz.
        assert_eq!(select_target_period_ns(None, None, None), 16_666_667);
        // Mixed-Hz multi-monitor: 160 Hz requested while primary DWM is 60 Hz keeps 160 Hz.
        assert_eq!(
            select_target_period_ns(Some(160.0), Some(60.0), Some(16_666_667)),
            6_250_000
        );
        // Matching DWM within +/-1% adopts exact fractional period (159.9949 Hz).
        assert_eq!(
            select_target_period_ns(Some(160.0), Some(160.0), Some(6_250_200)),
            6_250_200
        );

        #[cfg(target_os = "windows")]
        {
            use super::super::super::windows::DwmTiming;
            let freq = 10_000_000i64;
            let now = 50_000_000i64;
            // Matching 160 Hz DWM locks phase cleanly.
            let dwm_160 = DwmTiming {
                period_ns: 6_250_200,
                qpc_vblank: now - 10_000,
                qpc_refresh_period: 62_502,
                qpc_freq: freq,
            };
            let (dl, p, locked) = pacer::select_deadline_qpc(now, freq, 6_250_000, Some(dwm_160));
            assert!(locked);
            assert_eq!(p, 62_502);
            assert!(dl > now);

            // Mixed-Hz: 60 Hz primary DWM vs 240 Hz target skips DWM phase lock and paces 240 Hz.
            let dwm_60 = DwmTiming {
                period_ns: 16_666_667,
                qpc_vblank: now - 10_000,
                qpc_refresh_period: 166_667,
                qpc_freq: freq,
            };
            let (dl2, p2, locked2) = pacer::select_deadline_qpc(now, freq, 4_166_667, Some(dwm_60));
            assert!(!locked2);
            assert_eq!(p2, 41_666);
            assert_eq!(dl2, now + p2);

            // RDP / headless (dwm = None, qpc_freq = 0 guard) never divides by zero.
            let (dl3, p3, locked3) = pacer::select_deadline_qpc(now, 0, 16_666_667, None);
            assert!(!locked3);
            assert!(p3 >= 1);
            assert!(dl3 > now);
        }
    }
}
