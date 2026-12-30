//! Spread a burst of evicted, idle video exports across short intervals. Only another
//! reference to the exported Vulkan allocation goes here. The original surface, video import
//! lifetime, guest mapping and release answer all follow the usual let-go path. There is no
//! reuse, and no dependency on the worker from a decoder job or a driver callback.
//!
//! One worker per participating device, started before the first cache. Its only job is
//! dropping these references. Never call the driver or enter the exit gate with the queue
//! locked. A reset takes the pending list back and a close also ends the worker. At most one
//! drop is already in progress, as on the let-go workers.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use reims_vgpu_graphics::keep::Keep;
use reims_vgpu_graphics::trip::now_ns;
use reims_vgpu_vulkan::answer::{Most, count_measure};
use reims_vgpu_vulkan::core::platform::resource::SurfaceMemory;
use reims_vgpu_vulkan::core::sync::{Condvar, Mutex};

use super::super::drop_refused;

const BURST: usize = 8;
const WINDOW_NS: u64 = 4_000_000;
const BATCH: usize = 3;
const PERIOD_NS: u64 = 1_000_000;
const AGE_NS: u64 = 200_000_000;
const MAX_ITEMS: usize = 512;
const MAX_BYTES: u64 = 256 << 20;

static HIGH_BYTES: Most = Most::new("export-retire-bytes-most");
static HIGH_ITEMS: Most = Most::new("export-retire-items-most");
static HIGH_AGE: Most = Most::new("export-retire-age-ns-most");

/// Require a run of evictions within one window. Stay active until a quiet window.
#[derive(Default)]
struct Burst {
    first: u64,
    last: u64,
    count: usize,
}

impl Burst {
    fn active(&mut self, now: u64) -> bool {
        let since = if self.count < BURST {
            self.first
        } else {
            self.last
        };
        if self.count == 0 || now.saturating_sub(since) > WINDOW_NS {
            self.first = now;
            self.count = 0;
        }
        self.last = now;
        self.count = (self.count + 1).min(BURST);
        self.count == BURST
    }
}

/// Slack in the driver's latest heap budget and in the device's cache budget, in bytes.
fn allowance(room: Option<u64>, cache: u64) -> u64 {
    match room {
        Some(bytes) if bytes >= 2 << 30 => (bytes / 16).min(MAX_BYTES).min(cache),
        _ => 0,
    }
}

struct Item<T> {
    at: u64,
    bytes: u64,
    value: T,
}

struct Queue<T> {
    pending: VecDeque<Item<T>>,
    /// Includes the item the worker took until its drop has completed.
    held: u64,
    busy: u64,
    credits: usize,
    since: u64,
    /// A budget cut stops pacing already queued work.
    hurry: usize,
    closed: bool,
}

impl<T> Queue<T> {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            held: 0,
            busy: 0,
            credits: BATCH,
            since: 0,
            hurry: 0,
            closed: false,
        }
    }

    fn items(&self) -> usize {
        self.pending.len() + usize::from(self.busy != 0)
    }

    fn offer(&mut self, at: u64, bytes: u64, cap: u64, make: impl FnOnce() -> T) -> bool {
        if self.held > cap {
            self.hurry = self.pending.len();
        }
        if self.closed
            || self.items() >= MAX_ITEMS
            || bytes == 0
            || bytes > cap.saturating_sub(self.held)
        {
            return false;
        }
        self.held += bytes;
        self.pending.push_back(Item {
            at,
            bytes,
            value: make(),
        });
        true
    }

    /// The worker waits from this instant, unless the oldest item is already due.
    fn wait_from(&self, now: u64) -> Option<u64> {
        let oldest = self.pending.front()?;
        (self.hurry == 0
            && self.credits == 0
            && now.saturating_sub(self.since) < PERIOD_NS
            && now.saturating_sub(oldest.at) < AGE_NS)
            .then_some(self.since)
    }

    fn take(&mut self, now: u64) -> Option<Item<T>> {
        if self.wait_from(now).is_some() {
            return None;
        }
        let item = self.pending.pop_front()?;
        if self.credits == 0 {
            self.credits = BATCH;
        }
        self.credits -= 1;
        if self.credits == 0 {
            self.since = now;
        }
        self.hurry = self.hurry.saturating_sub(1);
        self.busy = item.bytes;
        Some(item)
    }

    fn finished(&mut self) {
        self.held -= self.busy;
        self.busy = 0;
    }

    fn drain(&mut self, closing: bool) -> VecDeque<Item<T>> {
        self.closed |= closing;
        self.credits = BATCH;
        self.hurry = 0;
        self.held = self.busy;
        std::mem::take(&mut self.pending)
    }
}

struct Shared {
    queue: Mutex<Queue<Arc<dyn SurfaceMemory>>>,
    wake: Condvar,
}

/// Independent of the recycle pool. No surface can ever be taken from this list for reuse.
#[derive(Default)]
pub(super) struct Retire {
    shared: Option<Arc<Shared>>,
    burst: Burst,
}

impl Retire {
    /// No fallback to inline execution if the OS refuses a thread.
    pub(super) fn start(&mut self) {
        if self.shared.is_some() || !cfg!(windows) || reims_vgpu_vulkan::recorder::on() {
            return;
        }
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::new()),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        if crate::singleton::spawn_unwaited(
            "reims-vgpu.export-retire",
            "the device starts this worker before serving guest requests",
            move || work(&worker),
        )
        .is_ok()
        {
            self.shared = Some(shared);
        }
    }

    /// Offered under the cache lock. Only read counters and cached budgets. A contended lock
    /// or a full queue leaves the original owner to drop the allocation as usual.
    pub(super) fn offer(
        &mut self,
        memory: &Arc<dyn SurfaceMemory>,
        cache: u64,
        room: impl FnOnce() -> Option<u64>,
    ) {
        let Some(shared) = &self.shared else { return };
        let Some(bytes) = memory.in_place_export_size() else {
            return;
        };
        count_measure("export-retire-eligible");
        let now = now_ns();
        if !self.burst.active(now) {
            return;
        }
        let cap = allowance(room(), cache);
        let Some(mut queue) = shared.queue.try_lock() else {
            count_measure("export-retire-contended");
            return;
        };
        let empty = queue.pending.is_empty();
        let accepted = queue.offer(now, bytes, cap, || Arc::clone(memory));
        let wake = (empty && accepted) || queue.hurry != 0;
        let held = queue.held;
        let items = queue.items();
        drop(queue);
        if wake {
            shared.wake.notify_one();
        }
        if accepted {
            HIGH_BYTES.told(held);
            HIGH_ITEMS.told(items as u64);
            count_measure("export-retire-paced");
        } else {
            count_measure("export-retire-no-room");
        }
    }

    /// Let the worker drain immediately under memory pressure or after recovery.
    pub(super) fn trim(&self, bytes: u64) {
        if let Some(shared) = &self.shared {
            let mut queue = shared.queue.lock();
            if queue.held > bytes {
                queue.hurry = queue.pending.len();
                shared.wake.notify_one();
            }
        }
    }

    pub(super) fn clear(&mut self, closing: bool) {
        self.burst = Burst::default();
        if let Some(shared) = &self.shared {
            let pending = shared.queue.lock().drain(closing);
            shared.wake.notify_one();
            drop_refused(0, pending);
        }
    }
}

impl Drop for Retire {
    fn drop(&mut self) {
        self.clear(true);
    }
}

fn work(shared: &Shared) {
    let pace = Keep::new(Duration::from_nanos(PERIOD_NS));
    loop {
        let mut queue = shared.queue.lock();
        while queue.pending.is_empty() && !queue.closed {
            shared.wake.wait(&mut queue);
        }
        if queue.closed {
            return;
        }
        if let Some(since) = queue.wait_from(pace.now()) {
            pace.wait(&shared.wake, &mut queue, since);
            continue;
        }
        drop(queue);
        crate::entry::run(|| {
            // Reset or close may have taken the work back before we entered the gate.
            let item = shared.queue.lock().take(pace.now());
            if let Some(item) = item {
                let age = pace.now().saturating_sub(item.at);
                if Arc::strong_count(&item.value) == 1 {
                    count_measure("export-retire-last-owner");
                }
                drop_refused(0, item.value);
                shared.queue.lock().finished();
                HIGH_AGE.told(age);
                count_measure("export-retire-released");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_run_of_evictions_starts_pacing() {
        let mut burst = Burst::default();
        for at in 0..BURST - 1 {
            assert!(!burst.active(at as u64));
        }
        assert!(burst.active(WINDOW_NS));
        assert!(burst.active(WINDOW_NS * 2));
        assert!(!burst.active(WINDOW_NS * 3 + 1));
        for at in 4..50 {
            assert!(!burst.active(at * WINDOW_NS));
        }
    }

    #[test]
    fn unknown_low_and_tight_budgets_never_overcommit() {
        assert_eq!(allowance(None, u64::MAX), 0);
        assert_eq!(allowance(Some(1 << 30), u64::MAX), 0);
        assert_eq!(allowance(Some(2 << 30), u64::MAX), 128 << 20);
        assert_eq!(allowance(Some(u64::MAX), 123), 123);
        assert_eq!(allowance(Some(u64::MAX), u64::MAX), MAX_BYTES);
        let mut q = Queue::new();
        assert!(!q.offer(0, u64::MAX, MAX_BYTES, || 0));
        assert!(!q.offer(0, 0, MAX_BYTES, || 0));
        assert!(q.offer(0, MAX_BYTES, MAX_BYTES, || 1));
        assert_eq!(q.take(0).map(|item| item.value), Some(1));
        assert!(!q.offer(1, 1, MAX_BYTES, || 2));
        q.finished();
        assert!(q.offer(2, 1, MAX_BYTES, || 3));
    }

    #[test]
    fn bounded_even_during_a_drop_and_reset() {
        let mut q = Queue::new();
        for i in 0..MAX_ITEMS {
            assert!(q.offer(0, 1, MAX_BYTES, || i));
        }
        assert_eq!(q.take(0).map(|item| item.value), Some(0));
        assert!(!q.offer(0, 1, MAX_BYTES, || 0));
        assert_eq!(q.drain(false).len(), MAX_ITEMS - 1);
        assert_eq!(q.held, 1);
        assert!(q.offer(0, 2, MAX_BYTES, || 7));
        q.finished();
        assert_eq!(q.held, 2);
        assert_eq!(q.drain(true).len(), 1);
        assert_eq!(q.held, 0);
        assert!(!q.offer(0, 1, MAX_BYTES, || 0));
    }

    #[test]
    fn refusal_keeps_no_extra_reference_and_reset_returns_the_one_accepted() {
        let memory = Arc::new(());
        let mut q = Queue::new();
        assert!(!q.offer(0, 1, 0, || Arc::clone(&memory)));
        assert_eq!(Arc::strong_count(&memory), 1);
        assert!(q.offer(1, 1, MAX_BYTES, || Arc::clone(&memory)));
        assert_eq!(Arc::strong_count(&memory), 2);
        let pending = q.drain(false);
        assert_eq!(Arc::strong_count(&memory), 2);
        drop(pending);
        assert_eq!(Arc::strong_count(&memory), 1);
    }

    #[test]
    fn paced_in_order_until_pressure_or_age_cancels_the_wait() {
        for pressure in [false, true] {
            let mut q = Queue::new();
            for i in 0..BATCH * 2 + 1 {
                assert!(q.offer(0, 1, MAX_BYTES, || i));
            }
            for i in 0..BATCH {
                assert_eq!(q.take(0).map(|item| item.value), Some(i));
                q.finished();
            }
            assert!(q.take(PERIOD_NS - 1).is_none());
            for i in BATCH..BATCH * 2 {
                assert_eq!(q.take(AGE_NS - 1).map(|item| item.value), Some(i));
                q.finished();
            }
            assert!(q.take(AGE_NS - 1).is_none());
            if pressure {
                assert!(!q.offer(AGE_NS - 1, 1, 0, || 0));
            }
            let now = AGE_NS - u64::from(pressure);
            assert_eq!(q.take(now).map(|item| item.value), Some(2 * BATCH));
            q.finished();
            assert_eq!(q.held, 0);
        }
    }
}
