//! The control thread's sleep on Windows: on [`Wake`], a manual-reset event of the device's own,
//! and on the host's doorbell, an event too (QEMU's `EventNotifier` is a manual-reset event there,
//! which its memory core sets for a doorbell write it matches), waited for together
//! (`WaitForMultipleObjects`). A reset of each that is set, as the sleep ends, takes what woke it,
//! as the pipe's and the eventfd's reads take theirs on Linux and macOS. A signal that comes after
//! the reset sets the event again for the next sleep; one that comes between the look at an event
//! and its reset is taken with it, as two writes an eventfd's one read takes, since the thread
//! looks at what it was woken for only after the sleep has returned. A timed sleep waits on a
//! high-resolution waitable timer of the thread's own as well, armed for the timeout, so a short
//! timeout is not held to the system timer's tick, and cancelled as the sleep ends; where no such
//! timer can be made or armed, the wait's own timeout, in milliseconds, bounds it.

use std::ffi::c_void;
use std::num::NonZeroU64;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::OnceLock;
#[cfg(any(test, feature = "testkit"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Performance::QueryPerformanceFrequency;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
    CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThread, INFINITE, ResetEvent, SetEvent,
    SetThreadInformation, SetWaitableTimer, THREAD_POWER_THROTTLING_CURRENT_VERSION,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, TIMER_ALL_ACCESS,
    ThreadPowerThrottling, WaitForMultipleObjects, WaitForSingleObject,
};

/// Spin-tail window before a high-resolution VBLANK deadline: `0` so the refresh thread uses pure
/// `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` sleeps with zero continuous CPU busy-spinning.
const VBLANK_SPIN_TAIL_NS: u64 = 0;

/// Win32 `DWM_TIMING_INFO` (`dwmapi.h`, `#[repr(C, packed(1))]`, 292 bytes). Only the header,
/// refresh period, and vblank QPC timestamp fields are read.
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct DwmTimingInfo {
    cb_size: u32,
    _rate_refresh: [u32; 2],
    qpc_refresh_period: u64,
    _rate_compose: [u32; 2],
    qpc_vblank: u64,
    _rest: [u8; 256],
}

const _: () = assert!(std::mem::size_of::<DwmTimingInfo>() == 292);

type DwmGetCompositionTimingInfoFn =
    unsafe extern "system" fn(hwnd: *mut c_void, info: *mut DwmTimingInfo) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryA(name: *const u8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *mut c_void;
}

/// Resolves `DwmGetCompositionTimingInfo` from `dwmapi.dll` once per process.
fn dwm_timing_fn() -> Option<DwmGetCompositionTimingInfoFn> {
    static FN: OnceLock<Option<DwmGetCompositionTimingInfoFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: null-terminated ASCII DLL name; handle stays loaded for process lifetime.
        let module = unsafe { LoadLibraryA(c"dwmapi.dll".as_ptr().cast()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: valid module handle and null-terminated ASCII symbol name.
        let sym = unsafe { GetProcAddress(module, c"DwmGetCompositionTimingInfo".as_ptr().cast()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: `DwmGetCompositionTimingInfo` has exact `stdcall`/`system` ABI matching
        // `DwmGetCompositionTimingInfoFn`.
        Some(unsafe { std::mem::transmute::<*mut c_void, DwmGetCompositionTimingInfoFn>(sym) })
    })
}

/// Cached QPC frequency for converting DWM QPC ticks into [`crate::clock::now_ns`] nanoseconds.
fn qpc_frequency() -> Option<NonZeroU64> {
    static FREQ: OnceLock<Option<NonZeroU64>> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut frequency = 0i64;
        // SAFETY: writes one integer; cannot fail on Windows XP or later.
        unsafe { QueryPerformanceFrequency(&mut frequency) };
        u64::try_from(frequency).ok().and_then(NonZeroU64::new)
    })
}

/// Converts raw QPC ticks into [`crate::clock::now_ns`] nanoseconds using the boot-fixed QPC
/// frequency.
fn qpc_ticks_to_ns(ticks: u64, frequency: NonZeroU64) -> u64 {
    let nanos = u128::from(ticks).saturating_mul(1_000_000_000) / u128::from(frequency.get());
    u64::try_from(nanos).unwrap_or(u64::MAX)
}

/// Valid physical refresh-period bounds for DWM VBLANK timing (30 Hz..=400 Hz in nanoseconds),
/// rejecting bogus values occasionally returned under RDP or headless virtual display adapters.
const MIN_DWM_PERIOD_NS: u64 = 2_500_000;
const MAX_DWM_PERIOD_NS: u64 = 33_333_334;

/// Validates raw DWM QPC period and vblank ticks into `(period_ns, vblank_ns)`, rejecting zero
/// ticks or out-of-range refresh periods (RDP / headless / disabled composition).
fn validate_dwm_timing(
    period_ticks: u64,
    vblank_ticks: u64,
    frequency: NonZeroU64,
) -> Option<(u64, u64)> {
    if period_ticks == 0 || vblank_ticks == 0 {
        return None;
    }
    let period_ns = qpc_ticks_to_ns(period_ticks, frequency);
    let vblank_ns = qpc_ticks_to_ns(vblank_ticks, frequency);
    (MIN_DWM_PERIOD_NS..=MAX_DWM_PERIOD_NS)
        .contains(&period_ns)
        .then_some((period_ns, vblank_ns))
}

/// Arms a per-thread high-resolution waitable timer for `timeout` and passes its handle to `f`,
/// falling back cleanly to a standard waitable timer (flags `0`) on pre-1803 Windows 10 builds,
/// or yielding `None` if timer creation/arming fails or thread locals are tearing down; the timer
/// is cancelled once `f` returns, so one the wait did not end on does not fire later with no
/// waiter.
fn with_high_res_timer<R>(timeout: std::time::Duration, f: impl FnOnce(Option<HANDLE>) -> R) -> R {
    thread_local! {
        static TIMER: Option<OwnedHandle> = {
            // SAFETY: unnamed high-resolution waitable timer; falls back to flags=0 on pre-1803
            // Windows 10 where `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` is unsupported.
            let mut h = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            if h.is_null() {
                // SAFETY: standard waitable timer supported on all Windows versions.
                h = unsafe {
                    CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), 0, TIMER_ALL_ACCESS)
                };
            }
            (!h.is_null()).then(|| {
                // SAFETY: newly created handle owned solely by this thread-local.
                unsafe { OwnedHandle::from_raw_handle(h) }
            })
        };
    }
    let units = timeout.as_nanos().div_ceil(100).max(1);
    let due_time = i64::try_from(units).ok().and_then(i64::checked_neg);
    let handle = TIMER
        .try_with(|slot| {
            slot.as_ref().zip(due_time).and_then(|(h, due)| {
                let raw = h.as_raw_handle();
                // SAFETY: valid waitable timer handle and live due_time pointer.
                let ok = unsafe { SetWaitableTimer(raw, &due, 0, None, std::ptr::null(), 0) };
                (ok != 0).then_some(raw)
            })
        })
        .ok()
        .flatten();
    let result = f(handle);
    if let Some(raw) = handle {
        // SAFETY: the thread's own timer, which its thread-local keeps open until the thread
        // ends, and this thread is still running; cancelling a timer that already fired is a
        // no-op.
        let _ = unsafe { CancelWaitableTimer(raw) };
    }
    result
}

/// The host's doorbell as the device keeps it: a handle it owns a copy of.
pub(crate) type Doorbell = OwnedHandle;
/// The host's doorbell as the host hands it ([`crate::Device::set_doorbell`]) and as the device
/// would hand a queue's bell to the host ([`crate::Host::route_doorbell`], which no Windows
/// device calls: [`bell`] gives none): an event's handle.
pub type RawDoorbell = RawHandle;

/// The device's own wake: a manual-reset event, not inherited by child processes.
#[derive(Debug)]
pub(crate) struct Wake {
    /// The event a wake sets and the control thread waits for.
    event: OwnedHandle,
    /// Moved on once just before [`Self::sleep`]'s wait and once as it returns, so odd while the
    /// thread is in it, and changed by each sleep ([`Self::parked`]).
    #[cfg(any(test, feature = "testkit"))]
    sleeps: AtomicU64,
}

impl Wake {
    /// A new event, or `None` where the host refuses one.
    pub(crate) fn new() -> Option<Wake> {
        // SAFETY: no security attributes (not inherited) and no name; manual reset, not set.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return None;
        }
        Some(Wake {
            // SAFETY: `CreateEventW` made it, and nothing else owns it.
            event: unsafe { OwnedHandle::from_raw_handle(event) },
            #[cfg(any(test, feature = "testkit"))]
            sleeps: AtomicU64::new(0),
        })
    }

    /// Whether the thread that sleeps on it is in its sleep with no wake pending, on its event or
    /// on `doorbell`: as the Unix side's ([`super::unix`]), looked at without taking either,
    /// since a manual-reset event stays set through a wait of no time.
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) fn parked(&self, doorbell: Option<RawDoorbell>) -> bool {
        let sleep = self.sleeps.load(Ordering::SeqCst);
        if sleep % 2 == 0 {
            return false;
        }
        let (handles, count) = self.handles(doorbell);
        // SAFETY: `count` live handles; a timeout of 0 never blocks.
        let waited = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, 0) };
        waited == windows_sys::Win32::Foundation::WAIT_TIMEOUT
            && self.sleeps.load(Ordering::SeqCst) == sleep
    }

    /// The event, for a test that stands it in for a host's doorbell.
    #[cfg(test)]
    pub(crate) fn raw(&self) -> RawDoorbell {
        self.event.as_raw_handle()
    }

    /// Wakes the control thread. An event already set has a wake pending, so a second set loses
    /// nothing.
    pub(crate) fn wake(&self) {
        // SAFETY: an event the struct owns.
        let _ = unsafe { SetEvent(self.event.as_raw_handle()) };
    }

    /// Sleeps until a wake, or until `doorbell` (the host's event, where it gave one) is set,
    /// then takes what either holds.
    pub(crate) fn sleep(&self, doorbell: Option<RawDoorbell>) {
        self.sleep_for(doorbell, None);
    }

    /// [`Self::sleep`], for `timeout` at most where one is given (using a high-resolution waitable
    /// timer when available, falling back to millisecond quantization): what ended it.
    pub(crate) fn sleep_for(
        &self,
        doorbell: Option<RawDoorbell>,
        timeout: Option<std::time::Duration>,
    ) -> super::Woke {
        let own = self.event.as_raw_handle();
        let wait_with = |timer: Option<HANDLE>| {
            let (all, count, timeout_ms) = match (timer, timeout) {
                (Some(t), Some(_)) => match doorbell {
                    Some(d) => ([own, d, t], 3u32, INFINITE),
                    None => ([own, t, std::ptr::null_mut()], 2u32, INFINITE),
                },
                (None, Some(t)) => {
                    let (handles, count) = self.handles(doorbell);
                    let ms = u32::try_from(t.as_nanos().div_ceil(1_000_000))
                        .map_or(INFINITE - 1, |ms| ms.min(INFINITE - 1));
                    ([handles[0], handles[1], std::ptr::null_mut()], count, ms)
                }
                (_, None) => {
                    let (handles, count) = self.handles(doorbell);
                    (
                        [handles[0], handles[1], std::ptr::null_mut()],
                        count,
                        INFINITE,
                    )
                }
            };
            #[cfg(any(test, feature = "testkit"))]
            self.sleeps.fetch_add(1, Ordering::SeqCst);
            // SAFETY: `count` live handles, waited for until any is set or the time passes.
            let waited = unsafe { WaitForMultipleObjects(count, all.as_ptr(), 0, timeout_ms) };
            // Before the resets: until them, a wake that ended the wait is still pending.
            #[cfg(any(test, feature = "testkit"))]
            self.sleeps.fetch_add(1, Ordering::SeqCst);
            let mut woke = super::Woke::default();
            if waited == WAIT_OBJECT_0 {
                // SAFETY: `all[0]` (`own`) was signaled; take its pending signal.
                let _ = unsafe { ResetEvent(all[0]) };
                woke.wake = true;
                if let Some(d) = doorbell {
                    woke.bells = u64::from(take(d));
                }
            } else if doorbell.is_some() && waited == WAIT_OBJECT_0 + 1 {
                // SAFETY: `all[1]` (`doorbell`) was signaled; take its pending signal.
                let _ = unsafe { ResetEvent(all[1]) };
                woke.bells = 1;
                woke.wake = take(all[0]);
            }
            woke
        };
        match timeout {
            Some(t) if !t.is_zero() => with_high_res_timer(t, wait_with),
            _ => wait_with(None),
        }
    }

    /// The handles a sleep waits for, its own event first, and how many there are.
    fn handles(&self, doorbell: Option<RawDoorbell>) -> ([HANDLE; 2], u32) {
        let own = self.event.as_raw_handle();
        match doorbell {
            Some(doorbell) => ([own, doorbell], 2),
            None => ([own, std::ptr::null_mut()], 1),
        }
    }

    /// Sleeps the calling thread until `target_ns` on [`crate::clock::now_ns`], using the
    /// per-thread `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` waitable timer with zero CPU busy-spin
    /// tail (`VBLANK_SPIN_TAIL_NS == 0`), yielding only if the kernel timer wakes marginally early
    /// relative to QPC.
    pub(crate) fn sleep_until_ns(target_ns: u64) {
        let now = crate::clock::now_ns();
        let remaining = target_ns.saturating_sub(now);
        if remaining == 0 {
            return;
        }
        if remaining > VBLANK_SPIN_TAIL_NS {
            let coarse = std::time::Duration::from_nanos(remaining - VBLANK_SPIN_TAIL_NS);
            with_high_res_timer(coarse, |timer| match timer {
                Some(raw) => {
                    // SAFETY: live waitable timer armed for `coarse` by `with_high_res_timer`.
                    let _ = unsafe { WaitForSingleObject(raw, INFINITE) };
                }
                None => std::thread::sleep(coarse),
            });
        }
        while crate::clock::now_ns() < target_ns {
            std::thread::yield_now();
        }
    }

    /// Opts the calling graphics control or refresh thread out of Windows EcoQoS execution-speed
    /// throttling without modifying scheduling priority or CPU affinity, so QEMU's main loop and
    /// WHPX vCPUs are never preempted or starved.
    pub(crate) fn opt_out_throttling() {
        const UNTHROTTLED: THREAD_POWER_THROTTLING_STATE = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let size =
            u32::try_from(std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>()).unwrap_or(u32::MAX);
        // SAFETY: current thread pseudo-handle and live `UNTHROTTLED` struct of exact byte size.
        let thread = unsafe { GetCurrentThread() };
        // SAFETY: as above.
        let ok = unsafe {
            SetThreadInformation(
                thread,
                ThreadPowerThrottling,
                std::ptr::from_ref(&UNTHROTTLED).cast(),
                size,
            )
        };
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            if ok != 0 {
                log::info!(
                    "graphics control/refresh threads opt out of Windows execution-speed \
                     throttling (scheduling priority unchanged)"
                );
            } else {
                log::info!(
                    "graphics control/refresh threads EcoQoS opt-out refused by Windows ({})",
                    std::io::Error::last_os_error()
                );
            }
        }
    }

    /// Queries Windows DWM's live composition VBLANK cadence: `(refresh_period_ns, qpc_vblank_ns)`
    /// in the same QPC nanosecond clock domain as [`crate::clock::now_ns`], or `None` if DWM
    /// composition timing is unavailable.
    pub(crate) fn dwm_vblank_timing() -> Option<(u64, u64)> {
        let query = dwm_timing_fn()?;
        let freq = qpc_frequency()?;
        let mut info = DwmTimingInfo {
            cb_size: u32::try_from(std::mem::size_of::<DwmTimingInfo>()).ok()?,
            _rate_refresh: [0; 2],
            qpc_refresh_period: 0,
            _rate_compose: [0; 2],
            qpc_vblank: 0,
            _rest: [0; 256],
        };
        // SAFETY: `hwnd = null` queries desktop composition timing; `cb_size` matches struct size.
        let hr = unsafe { query(std::ptr::null_mut(), &mut info) };
        if hr < 0 {
            return None;
        }
        // Copy fields by value from packed struct (avoids unaligned references).
        let period_ticks = info.qpc_refresh_period;
        let vblank_ticks = info.qpc_vblank;
        validate_dwm_timing(period_ticks, vblank_ticks, freq)
    }
}

/// A command queue's bell: none on Windows, where the host has no kernel `ioeventfd` to route a
/// queue's doorbell into one, so the queues' doorbells run the device's write as on macOS.
pub(crate) fn bell() -> Option<Doorbell> {
    None
}

/// Resets `event` where it is set: takes the signal that woke the sleep. Whether it was set.
fn take(event: HANDLE) -> bool {
    // SAFETY: a live event; a timeout of 0 never blocks.
    if unsafe { WaitForSingleObject(event, 0) } == WAIT_OBJECT_0 {
        // SAFETY: as above.
        let _ = unsafe { ResetEvent(event) };
        return true;
    }
    false
}

/// A doorbell that is not open, for the tests: a null handle, which no duplicate is made of
/// (unlike -1, the process's own pseudo-handle).
#[cfg(test)]
pub(crate) fn not_open() -> RawDoorbell {
    std::ptr::null_mut()
}

/// The handle `doorbell` holds, to hand to a sleep.
pub(crate) fn raw(doorbell: &Doorbell) -> RawDoorbell {
    doorbell.as_raw_handle()
}

/// A copy of the host's handle `handle`, not inherited by child processes, which the device owns;
/// `None` where `handle` is not open.
pub(crate) fn duplicate(handle: RawDoorbell) -> Option<Doorbell> {
    let mut copy: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates whatever `handle` names within this process, or fails.
    let copied = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if copied == 0 || copy.is_null() {
        return None;
    }
    // SAFETY: the duplicate is new, and nothing else owns it.
    Some(unsafe { OwnedHandle::from_raw_handle(copy) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sub-millisecond timed sleeps complete with no wake or doorbell signal.
    #[test]
    fn sub_ms_sleep_for_times_out_cleanly() {
        let wake = Wake::new().unwrap();
        let woke = wake.sleep_for(None, Some(std::time::Duration::from_micros(500)));
        assert_eq!(woke, super::super::Woke::default());
    }

    /// Own wakes and doorbell signals interrupt a timed sleep with exact attribution.
    #[test]
    fn timed_sleep_distinguishes_wake_and_doorbell() {
        let wake = Wake::new().unwrap();
        let bell = Wake::new().unwrap();

        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                wake.sleep_for(Some(bell.raw()), Some(std::time::Duration::from_secs(5)))
            });
            let parked = (0..2000).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                wake.parked(Some(bell.raw()))
            });
            assert!(parked, "sleeper parked with doorbell and timer");
            wake.wake();
            let woke = handle.join().unwrap();
            assert_eq!((woke.wake, woke.bells), (true, 0));
        });

        std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                wake.sleep_for(Some(bell.raw()), Some(std::time::Duration::from_secs(5)))
            });
            let parked = (0..2000).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                wake.parked(Some(bell.raw()))
            });
            assert!(parked, "sleeper parked with doorbell and timer");
            bell.wake();
            let woke = handle.join().unwrap();
            assert_eq!((woke.wake, woke.bells), (false, 1));
        });
    }

    /// `sleep_until_ns` reaches its target QPC deadline accurately without multi-ms timer slack.
    #[test]
    fn sleep_until_ns_reaches_target_precisely() {
        let start = crate::clock::now_ns();
        let target = start.saturating_add(2_000_000);
        Wake::sleep_until_ns(target);
        let ended = crate::clock::now_ns();
        assert!(
            ended >= target,
            "woke early: ended={ended} < target={target}"
        );
        assert!(
            ended.saturating_sub(target) < 5_000_000,
            "overshoot too large: {} us",
            ended.saturating_sub(target) / 1_000
        );
    }

    /// `opt_out_throttling` clears execution-speed throttling on a fresh thread.
    #[test]
    fn opt_out_throttling_clears_execution_speed_throttling() {
        use windows_sys::Win32::System::Threading::GetThreadInformation;
        let [control, state] = std::thread::scope(|s| {
            s.spawn(|| {
                Wake::opt_out_throttling();
                let mut info = THREAD_POWER_THROTTLING_STATE {
                    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
                    ControlMask: 0,
                    StateMask: 0,
                };
                let size =
                    u32::try_from(std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>()).unwrap();
                // SAFETY: current thread handle and live output struct.
                let ok = unsafe {
                    GetThreadInformation(
                        GetCurrentThread(),
                        ThreadPowerThrottling,
                        std::ptr::from_mut(&mut info).cast(),
                        size,
                    )
                };
                assert_ne!(ok, 0);
                [info.ControlMask, info.StateMask]
            })
            .join()
            .unwrap()
        });
        assert_eq!(control, THREAD_POWER_THROTTLING_EXECUTION_SPEED);
        assert_eq!(state, 0);
    }

    /// `dwm_vblank_timing` returns valid QPC nanosecond timing when DWM desktop composition runs,
    /// and `validate_dwm_timing` cleanly rejects zero/RDP/headless out-of-range refresh periods.
    #[test]
    fn dwm_vblank_timing_is_sane_when_available() {
        let freq = NonZeroU64::new(10_000_000).unwrap();
        // 60 / 120 / 144 / 160 / 240 Hz all validate cleanly.
        for period_ticks in [166_667u64, 83_333, 69_444, 62_502, 41_667] {
            let (p_ns, vb_ns) =
                validate_dwm_timing(period_ticks, 1_000_000_000, freq).expect("valid refresh");
            assert!((MIN_DWM_PERIOD_NS..=MAX_DWM_PERIOD_NS).contains(&p_ns));
            assert!(vb_ns > 0);
        }
        // Zero ticks, bogus sub-2.5ms (>400 Hz), and bogus >33.3ms (<30 Hz) are rejected.
        assert_eq!(validate_dwm_timing(0, 1_000, freq), None);
        assert_eq!(validate_dwm_timing(62_500, 0, freq), None);
        assert_eq!(validate_dwm_timing(1, 1_000, freq), None);
        assert_eq!(validate_dwm_timing(1_000_000, 1_000, freq), None);

        if let Some((period_ns, vblank_ns)) = Wake::dwm_vblank_timing() {
            assert!(
                (MIN_DWM_PERIOD_NS..=MAX_DWM_PERIOD_NS).contains(&period_ns),
                "unexpected DWM refresh period: {period_ns} ns"
            );
            assert!(vblank_ns > 0, "expected non-zero DWM vblank QPC timestamp");
        }
    }
}
