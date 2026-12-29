//! The scheduling hints threads on Windows give the scheduler:
//! - Walk threads ([`hint_walk_thread`]) and wake-path threads ([`ask_wake_slice`]: graphics
//!   ring-0, per-queue workers, completion handlers, and handed-on callback workers) opt out of
//!   Windows EcoQoS execution-speed throttling without raising scheduling priority or touching CPU
//!   affinity, so QEMU's main loop and WHPX vCPUs are never preempted or starved.
//! - The process ([`opt_out_process_throttling`]) opts out of Windows 11's
//!   `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION` and `EXECUTION_SPEED` throttling so focus
//!   changes or partial occlusion never degrade high-resolution VBLANK/scroll/poll timer precision.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::OnceLock;

use crate::first_time;

use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetThreadInformation,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
};
use windows_sys::core::BOOL;

use crate::core::num::ToU64 as _;

/// The state a walk or wake-path thread asks for: execution-speed throttling controlled, and off.
const UNTHROTTLED: THREAD_POWER_THROTTLING_STATE = THREAD_POWER_THROTTLING_STATE {
    Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
    ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    StateMask: 0,
};

/// Windows `PROCESS_POWER_THROTTLING_STATE` (`processthreadsapi.h`).
#[repr(C)]
struct ProcessPowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

type SetProcessInformationFn =
    unsafe extern "system" fn(*mut c_void, i32, *const c_void, u32) -> BOOL;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleA(module_name: *const u8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *mut c_void;
}

/// Gives the calling thread, a walk thread, its scheduling hint (the module docs). The first call
/// logs what Windows took.
pub(crate) fn hint_walk_thread() {
    let size = std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>().to_u64();
    // SAFETY: the running thread's pseudo-handle, and a live state of the size given.
    let ok = unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            std::ptr::from_ref(&UNTHROTTLED).cast(),
            u32::try_from(size).unwrap_or(u32::MAX),
        )
    };
    let line = if ok != 0 {
        "walk threads opt out of Windows's execution-speed throttling".to_owned()
    } else {
        format!(
            "walk threads give the scheduler no hint: SetThreadInformation refused it ({})",
            std::io::Error::last_os_error()
        )
    };
    if first_time!() {
        log::info!("{line}");
    }
}

/// Gives the calling thread, one on the guest's wake path (ring-0, per-queue workers, completion
/// handlers, handed-on callback workers), EcoQoS execution-speed opt-out on Windows without
/// modifying scheduling priority or CPU affinity. Idempotent per thread via a thread-local guard.
pub fn ask_wake_slice() {
    thread_local! {
        static ASKED: Cell<bool> = const { Cell::new(false) };
    }
    if ASKED.with(|asked| asked.replace(true)) {
        return;
    }
    let size = std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>().to_u64();
    // SAFETY: the running thread's pseudo-handle and live `UNTHROTTLED` struct of exact byte size.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: as above.
    let eco_ok = unsafe {
        SetThreadInformation(
            thread,
            ThreadPowerThrottling,
            std::ptr::from_ref(&UNTHROTTLED).cast(),
            u32::try_from(size).unwrap_or(u32::MAX),
        )
    } != 0;
    if first_time!() {
        log::info!(
            "wake-path threads on Windows: EcoQoS opt-out={eco_ok} (scheduling priority unchanged)"
        );
    }
}

/// Opts the process out of Windows 11 timer-resolution throttling
/// (`PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION`) and execution-speed throttling
/// (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`) so focus loss or partial occlusion never quantizes
/// high-resolution VBLANK/scroll/poll timers back to 15.6 ms. Never modifies CPU affinity.
pub(crate) fn opt_out_process_throttling() {
    const PROCESS_POWER_THROTTLING: i32 = 4;
    const CURRENT_VERSION: u32 = 1;
    const EXECUTION_SPEED: u32 = 0x1;
    const IGNORE_TIMER_RESOLUTION: u32 = 0x4;

    static CALL: OnceLock<Option<SetProcessInformationFn>> = OnceLock::new();
    let call = *CALL.get_or_init(|| {
        // SAFETY: null-terminated ASCII DLL name; kernel32 is always loaded.
        let module = unsafe { GetModuleHandleA(c"kernel32.dll".as_ptr().cast()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: live module handle and null-terminated ASCII export name.
        let sym = unsafe { GetProcAddress(module, c"SetProcessInformation".as_ptr().cast()) };
        if sym.is_null() {
            return None;
        }
        // SAFETY: `SetProcessInformation` matches `SetProcessInformationFn` ABI.
        Some(unsafe { std::mem::transmute::<*mut c_void, SetProcessInformationFn>(sym) })
    });
    let Some(set_process_info) = call else {
        return;
    };
    let size =
        u32::try_from(std::mem::size_of::<ProcessPowerThrottlingState>()).unwrap_or(u32::MAX);
    // SAFETY: pseudo-handle for the current process.
    let process = unsafe { GetCurrentProcess() };
    let full = ProcessPowerThrottlingState {
        version: CURRENT_VERSION,
        control_mask: EXECUTION_SPEED | IGNORE_TIMER_RESOLUTION,
        state_mask: 0,
    };
    // SAFETY: valid `ProcessPowerThrottlingState` pointer and byte size.
    let mut timer_ok = unsafe {
        set_process_info(
            process,
            PROCESS_POWER_THROTTLING,
            std::ptr::from_ref(&full).cast(),
            size,
        )
    } != 0;
    let mut eco_ok = timer_ok;
    if !timer_ok {
        // Older Windows 10 builds predate `IGNORE_TIMER_RESOLUTION`; fall back to execution speed.
        let fallback = ProcessPowerThrottlingState {
            version: CURRENT_VERSION,
            control_mask: EXECUTION_SPEED,
            state_mask: 0,
        };
        // SAFETY: as above.
        eco_ok = unsafe {
            set_process_info(
                process,
                PROCESS_POWER_THROTTLING,
                std::ptr::from_ref(&fallback).cast(),
                size,
            )
        } != 0;
        timer_ok = false;
    }
    if first_time!() {
        log::info!(
            "process power throttling opt-out on Windows: ignore_timer_resolution={timer_ok}, \
             execution_speed={eco_ok}"
        );
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Threading::{GetThreadInformation, GetThreadPriority};

    use super::*;

    /// The calling thread's throttling state, as Windows reads it back.
    fn state() -> THREAD_POWER_THROTTLING_STATE {
        let mut state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        let size = std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>().to_u64();
        // SAFETY: the running thread's pseudo-handle, and a live state of the size given.
        let ok = unsafe {
            GetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                std::ptr::from_mut(&mut state).cast(),
                u32::try_from(size).unwrap(),
            )
        };
        assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
        state
    }

    /// A walk thread opts out of execution-speed throttling, where a fresh thread had set no
    /// state of its own
    #[test]
    fn a_walk_thread_opts_out_of_throttling() {
        let [before, control, state] = std::thread::scope(|s| {
            s.spawn(|| {
                let before = state();
                hint_walk_thread();
                let after = state();
                [before.ControlMask, after.ControlMask, after.StateMask]
            })
            .join()
            .unwrap()
        });
        assert_eq!(before, 0, "a fresh thread's control mask");
        assert_eq!(control, THREAD_POWER_THROTTLING_EXECUTION_SPEED);
        assert_eq!(state, 0);
    }

    /// A wake-path thread opts out of EcoQoS throttling while leaving its scheduling priority
    /// unchanged, and stays idempotent across repeat calls.
    #[test]
    fn a_wake_thread_opts_out_of_throttling_and_keeps_priority() {
        let (control, state_mask, before_prio, after_prio) = std::thread::scope(|s| {
            s.spawn(|| {
                // SAFETY: current thread pseudo-handle.
                let before_prio = unsafe { GetThreadPriority(GetCurrentThread()) };
                ask_wake_slice();
                ask_wake_slice();
                let after = state();
                // SAFETY: current thread pseudo-handle.
                let after_prio = unsafe { GetThreadPriority(GetCurrentThread()) };
                (after.ControlMask, after.StateMask, before_prio, after_prio)
            })
            .join()
            .unwrap()
        });
        assert_eq!(control, THREAD_POWER_THROTTLING_EXECUTION_SPEED);
        assert_eq!(state_mask, 0);
        assert_eq!(after_prio, before_prio);
    }

    /// Process-level timer/EcoQoS throttling opt-out runs cleanly on Windows.
    #[test]
    fn process_throttling_opt_out_succeeds() {
        opt_out_process_throttling();
    }
}
