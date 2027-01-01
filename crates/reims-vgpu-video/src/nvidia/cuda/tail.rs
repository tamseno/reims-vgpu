//! One wake for a CUDA stream's copies on Windows.
//!
//! The first sleep of a poll for an incomplete copy may outlast the copy itself.
//! Ask the stream to wake the waiter when it reaches the copies. The callback
//! takes a refcounted wake slot token. It neither touches CUDA nor owns any of
//! the picture. A context error can suppress the callback. A short timeout, a
//! failed enqueue or an older driver leaves the usual stream query in charge.
//!
//! With the Windows hardware decoder on an RTX 5080, a requested 100 us
//! sleep between stream queries typically took 520 us. The median call
//! that queued both planes of a 1024 by 1024 picture took about 12 us.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use crate::core::runtime::{Bell, MonoTime, Runtime};
use crate::core::sync::Mutex;

use super::{Stream, ffi};

/// The longest the waiter relies on a notification before asking the
/// driver again. The picture's deadline still takes precedence.
#[cfg_attr(not(windows), allow(dead_code))]
const NOTIFY_FOR: Duration = Duration::from_millis(1);

/// Reusable wake slots kept per calling thread. Only one wait runs on a
/// thread at a time, so healthy frames reuse slot 0 with zero allocations
/// and no global lock. Extra slots isolate late callbacks after a timeout
/// and cap memory if a driver omits callbacks after context errors.
const SLOTS: usize = 4;

thread_local! {
    static WAKE_SLOTS: WakeSlots = WakeSlots::new();
}

struct SlotState {
    /// True while an enqueued callback owns one strong reference to the slot.
    in_flight: bool,
    /// True while the waiter for the current generation has neither returned nor timed out.
    waiting: bool,
    /// True once the callback for the current generation has run.
    reached: bool,
    /// Monotonic reuse counter for this slot.
    generation: u64,
}

struct WakeSlot {
    state: Mutex<SlotState>,
    bell: Bell,
}

impl WakeSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SlotState {
                in_flight: false,
                waiting: false,
                reached: false,
                generation: 0,
            }),
            bell: Bell::new(),
        })
    }
}

struct WakeSlots([Arc<WakeSlot>; SLOTS]);

impl WakeSlots {
    fn new() -> Self {
        Self(std::array::from_fn(|_| WakeSlot::new()))
    }

    fn acquire(&self) -> Option<(Arc<WakeSlot>, u64)> {
        for slot in &self.0 {
            let mut state = slot.state.lock();
            if !state.in_flight {
                state.in_flight = true;
                state.waiting = true;
                state.reached = false;
                state.generation = state.generation.wrapping_add(1);
                let generation = state.generation;
                drop(state);
                return Some((Arc::clone(slot), generation));
            }
        }
        None
    }
}

extern "system" fn reached(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: `listen_with_slots` transfers one cloned `Arc<WakeSlot>` to CUDA via `Arc::into_raw`
    // and reclaims it itself only when `enqueue` reports failure (no callback will run). The
    // callback touches only this slot's lock/state/bell — never CUDA APIs or guest memory.
    let slot = unsafe { Arc::from_raw(data.cast_const().cast::<WakeSlot>()) };
    let notify = {
        let mut state = slot.state.lock();
        state.in_flight = false;
        if state.waiting {
            state.reached = true;
            true
        } else {
            false
        }
    };
    if notify {
        slot.bell.ring();
    }
}

fn listen_with_slots(
    slots: &WakeSlots,
    runtime: &dyn Runtime,
    deadline: MonoTime,
    enqueue: impl FnOnce(*mut c_void) -> bool,
) -> bool {
    if runtime.now() >= deadline {
        return false;
    }
    let Some((slot, _generation)) = slots.acquire() else {
        return false;
    };
    let raw = Arc::into_raw(Arc::clone(&slot)).cast::<c_void>().cast_mut();
    if !enqueue(raw) {
        // SAFETY: `enqueue` returned false, so CUDA will not invoke `reached` with `raw`.
        drop(unsafe { Arc::from_raw(raw.cast_const().cast::<WakeSlot>()) });
        let mut state = slot.state.lock();
        state.in_flight = false;
        state.waiting = false;
        state.reached = false;
        return false;
    }
    let woken = slot
        .bell
        .wait_until(runtime, deadline, || {
            slot.state.lock().reached.then_some(())
        })
        .is_some();
    let mut state = slot.state.lock();
    let completed = woken || state.reached;
    state.waiting = false;
    state.reached = false;
    completed
}

fn listen(
    runtime: &dyn Runtime,
    deadline: MonoTime,
    enqueue: impl FnOnce(*mut c_void) -> bool,
) -> bool {
    WAKE_SLOTS.with(|slots| listen_with_slots(slots, runtime, deadline, enqueue))
}

impl Stream {
    /// An optional wake ahead of the next stream query. The caller holds
    /// the stream's context current until the query and unmap.
    #[cfg(windows)]
    pub(crate) fn wake_for_copy(&self, runtime: &dyn Runtime, deadline: MonoTime) {
        self.listen_for_tail(runtime, runtime.deadline_in(NOTIFY_FOR).min(deadline));
    }

    fn listen_for_tail(&self, runtime: &dyn Runtime, deadline: MonoTime) -> bool {
        let Some(f) = &self.gpu.cuda().notify else {
            return false;
        };
        listen(runtime, deadline, |token| {
            // SAFETY: the stream is live on its current context. CUDA hands
            // the opaque `Arc<WakeSlot>` pointer back unchanged to `reached`.
            let result = unsafe { (f.cuLaunchHostFunc)(self.raw(), reached, token) };
            result == ffi::CUDA_SUCCESS
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use crate::core::runtime::virtual_time::VirtualRuntime;
    use crate::core::runtime::{StdRuntime, answer};
    use crate::nvidia::cuda::{Gpu, GpuSelector};

    use super::*;

    fn slot_snapshot(slot: &WakeSlot) -> (bool, bool, bool, u64) {
        let state = slot.state.lock();
        (
            state.in_flight,
            state.waiting,
            state.reached,
            state.generation,
        )
    }

    #[test]
    fn a_notification_can_arrive_during_enqueue() {
        let slots = WakeSlots::new();
        assert!(listen_with_slots(
            &slots,
            &StdRuntime,
            MonoTime::END,
            |token| {
                assert!(slots.0[0].state.lock().in_flight);
                reached(token);
                assert!(!slots.0[0].state.lock().in_flight);
                true
            }
        ));
        assert_eq!(slot_snapshot(&slots.0[0]), (false, false, false, 1));
    }

    #[test]
    fn a_late_wake_cannot_take_another_wait() {
        // Accepted enqueue that times out: slot 0 stays in flight, wait 2 picks slot 1,
        // the late wake clears slot 0 without waking wait 2, and wait 3 reuses slot 0.
        let slots = WakeSlots::new();
        let clock = VirtualRuntime::default();
        let saved = Cell::new(std::ptr::null_mut());
        let deadline = clock.deadline_in(NOTIFY_FOR);
        assert!(!listen_with_slots(&slots, &clock, deadline, |token| {
            saved.set(token);
            clock.advance(NOTIFY_FOR);
            true
        }));
        assert_eq!(clock.looks(), 1);
        assert_eq!(slot_snapshot(&slots.0[0]), (true, false, false, 1));
        assert!(listen_with_slots(
            &slots,
            &StdRuntime,
            MonoTime::END,
            |token| {
                assert_ne!(token, saved.get());
                assert_eq!(slot_snapshot(&slots.0[1]).3, 1);
                reached(saved.get());
                assert_eq!(slot_snapshot(&slots.0[0]), (false, false, false, 1));
                assert!(slot_snapshot(&slots.0[1]).0);
                assert!(!slot_snapshot(&slots.0[1]).2);
                reached(token);
                true
            }
        ));
        assert!(listen_with_slots(
            &slots,
            &StdRuntime,
            MonoTime::END,
            |token| {
                assert_eq!(
                    token.cast_const().cast::<WakeSlot>(),
                    Arc::as_ptr(&slots.0[0])
                );
                reached(token);
                true
            }
        ));
        assert_eq!(slot_snapshot(&slots.0[0]), (false, false, false, 2));

        // Rejected enqueue: CUDA never invokes `reached`, so the token is reclaimed immediately,
        // the clock is not consulted, and the next wait reuses slot 0.
        let clock = VirtualRuntime::default();
        let rejected = Cell::new(std::ptr::null_mut());
        let deadline = clock.deadline_in(NOTIFY_FOR);
        assert!(!listen_with_slots(&slots, &clock, deadline, |token| {
            rejected.set(token);
            clock.advance(NOTIFY_FOR);
            false
        }));
        assert_eq!(clock.looks(), 0);
        assert_eq!(slot_snapshot(&slots.0[0]), (false, false, false, 3));
        assert!(listen_with_slots(
            &slots,
            &StdRuntime,
            MonoTime::END,
            |token| {
                assert_eq!(token, rejected.get());
                reached(token);
                true
            }
        ));
        assert_eq!(slot_snapshot(&slots.0[0]), (false, false, false, 4));
    }

    #[test]
    fn reuses_slot_across_generations() {
        let slots = WakeSlots::new();
        for expected_gen in 1u64..=4 {
            assert!(listen_with_slots(
                &slots,
                &StdRuntime,
                MonoTime::END,
                |token| {
                    assert_eq!(
                        token.cast_const().cast::<WakeSlot>(),
                        Arc::as_ptr(&slots.0[0])
                    );
                    reached(token);
                    true
                }
            ));
            assert_eq!(
                slot_snapshot(&slots.0[0]),
                (false, false, false, expected_gen)
            );
        }
    }

    #[test]
    fn concurrent_notify_wakes_waiter() {
        struct RawToken(*mut c_void);
        // SAFETY: transfers ownership of the opaque `Arc<WakeSlot>` callback token to the
        // notifying test thread, preserving pointer provenance for `reached`.
        unsafe impl Send for RawToken {}

        let slots = WakeSlots::new();
        let (send_token, recv_token) = answer::<RawToken>();
        let worker = StdRuntime::thread("cuda-tail-notify", move || {
            if let Ok(token) = recv_token.wait_until(&StdRuntime, MonoTime::END) {
                reached(token.0);
            }
        });
        assert!(worker.is_ok());
        let deadline = StdRuntime.deadline_in(Duration::from_secs(5));
        assert!(listen_with_slots(&slots, &StdRuntime, deadline, |token| {
            send_token.give(RawToken(token));
            true
        }));
        if let Ok(worker) = worker {
            assert!(worker.join().is_ok());
        }
        assert_eq!(slot_snapshot(&slots.0[0]), (false, false, false, 1));
    }

    #[test]
    fn abandoned_slot_survives_pool_drop() {
        let slots = WakeSlots::new();
        let weak = Arc::downgrade(&slots.0[0]);
        let saved = Cell::new(std::ptr::null_mut());
        let clock = VirtualRuntime::default();
        let deadline = clock.deadline_in(NOTIFY_FOR);
        assert!(!listen_with_slots(&slots, &clock, deadline, |token| {
            saved.set(token);
            clock.advance(NOTIFY_FOR);
            true
        }));
        assert_eq!(weak.strong_count(), 2);
        drop(slots);
        assert_eq!(weak.strong_count(), 1);
        reached(saved.get());
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn all_slots_in_flight_falls_back_until_one_completes() {
        let slots = WakeSlots::new();
        let mut tokens = Vec::with_capacity(SLOTS);
        for _ in 0..SLOTS {
            let clock = VirtualRuntime::default();
            let deadline = clock.deadline_in(NOTIFY_FOR);
            assert!(!listen_with_slots(&slots, &clock, deadline, |token| {
                tokens.push(token);
                clock.advance(NOTIFY_FOR);
                true
            }));
        }
        let ordered = Cell::new(false);
        assert!(!listen_with_slots(
            &slots,
            &StdRuntime,
            MonoTime::END,
            |_| {
                ordered.set(true);
                true
            }
        ));
        assert!(!ordered.get());
        reached(tokens[0]);
        assert!(listen_with_slots(
            &slots,
            &StdRuntime,
            MonoTime::END,
            |token| {
                assert_eq!(token, tokens[0]);
                reached(token);
                true
            }
        ));
        for token in tokens.into_iter().skip(1) {
            reached(token);
        }
    }

    #[test]
    fn no_notification_is_ordered_past_the_deadline() {
        let ordered = Cell::new(false);
        assert!(!listen(&StdRuntime, StdRuntime.now(), |_| {
            ordered.set(true);
            false
        }));
        assert!(!ordered.get());
    }

    #[test]
    #[ignore = "needs an NVIDIA GPU with cuLaunchHostFunc"]
    fn cuda_wakes_the_waiter_on_the_same_stream_twice() {
        let gpu = Arc::new(Gpu::open(&GpuSelector::First).expect("an NVIDIA GPU"));
        let stream = Stream::new(&gpu).expect("a CUDA stream");
        let _current = gpu.push().expect("its context");
        for _ in 0..2 {
            let deadline = StdRuntime.deadline_in(Duration::from_secs(5));
            assert!(stream.listen_for_tail(&StdRuntime, deadline));
        }
    }
}
