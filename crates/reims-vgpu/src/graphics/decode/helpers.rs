//! The threads that walk chunks of a command buffer beside the lane thread that walks the rest
//! of it ([`super::split`], "Two threads at once").
//!
//! - **Hands.** A walk hands its helper's chunks over as it starts, all at once
//!   ([`Helpers::hand`]): an idle helper is woken for them, else one is started, up to
//!   [`HELPERS_MOST`] across the device. Chunks no helper has started when the lane's thread first
//!   needs one are taken back ([`Hand::take_back`]) and walked there, as a buffer walked whole is:
//!   so a walk never waits for a helper to come free, and one with none spare is walked as it was.
//!   A dense walk queues its independent chunks together. The first hand owns the rest:
//!   taking it back cancels the whole group. Its helper walks any unclaimed siblings itself
//!   before waiting for the ones taken.
//! - **Chunks.** A helper publishes each chunk as it has walked it, to the chunk's slot
//!   ([`Slots`]); the lane's thread takes them in the buffer's order, waiting for one only where
//!   it is next to commit and not yet walked ([`Slots::wait_for`]), and may ask the helper to start
//!   no chunk from one on ([`Slots::stop_at`]).
//! - **Threads.** Each helper gives itself the walk hints as it starts, as a lane's thread does
//!   ([`super::lane`]), takes the hands in the order they came, and goes once it has had none for
//!   [`KEEP`], 10 s. A helper is no lane's thread: what a lane counts and starts, and every
//!   turn, ticket and commit, is as it was. A helper walks and commits nothing; the lane's
//!   thread commits what it walked, in the buffer's order.
//! - **Entries.** A helper's walk of its chunks is part of the entry of the lane's job that handed
//!   them over, which waits for it, so it runs with no step of the exit gate of its own
//!   ([`crate::entry::run_within`]): one begun once the process's exit began would park the
//!   helper for good, and the job and the exit with it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use reims_vgpu_graphics::keep::KEEP;
use reims_vgpu_vulkan::core::platform::os::Threads;
use reims_vgpu_vulkan::core::sync::{Condvar, Mutex};

/// The most helpers running across the device, also the upper bound on
/// chunks in a wide walk, so even that walk needs at most three helpers.
pub(crate) const HELPERS_MOST: usize = 4;

/// A walk of a buffer's chunks, for a helper.
pub(crate) type Job = Box<dyn FnOnce() + Send>;

/// The device's helpers (the module doc).
pub(crate) struct Helpers {
    state: Mutex<State>,
    /// Maximum threads per dense walk, including the lane. Shared by
    /// queues on this device. Ordinary walks use just one helper.
    parallel: std::sync::OnceLock<usize>,
    work: Condvar,
    /// The platform's threads, whose walk hints each helper gives itself as it starts; none in
    /// the tests that make no platform.
    hints: Option<Arc<dyn Threads>>,
    /// How long a helper with no hand waits for one before it goes.
    idle_for: Duration,
}

/// What [`Helpers`]' lock guards.
#[derive(Default)]
struct State {
    /// The hands no helper has taken yet, in the order they came.
    hands: VecDeque<Queued>,
    /// The helpers running.
    threads: usize,
    /// The helpers waiting for a hand.
    idle: usize,
}

/// A buffer's chunks handed to the helpers: waiting for one, walked by one, or done (walked, or
/// taken back).
pub(crate) struct Hand {
    state: Mutex<HandState>,
    done: Condvar,
}

/// A group occupies consecutive places in the queue. Only the first hand owns siblings.
struct Queued {
    hand: Arc<Hand>,
    siblings: usize,
}

enum HandState {
    Waiting(Job),
    Running,
    Done,
}

impl Helpers {
    /// The device's helpers, none running yet, each giving itself `hints`' walk hints.
    pub(crate) fn new(hints: Option<Arc<dyn Threads>>) -> Arc<Helpers> {
        Helpers::with_idle(hints, KEEP)
    }

    /// [`Self::new`], a helper going after `idle_for` with no hand.
    fn with_idle(hints: Option<Arc<dyn Threads>>, idle_for: Duration) -> Arc<Helpers> {
        Arc::new(Helpers {
            state: Mutex::new(State::default()),
            parallel: std::sync::OnceLock::new(),
            work: Condvar::new(),
            hints,
            idle_for,
        })
    }

    /// Unconfigured devices keep the ordinary two-thread walk.
    pub(crate) fn parallel_chunks(&self) -> usize {
        self.parallel.get().copied().unwrap_or(2)
    }

    /// Fix the width before the first walk, shared by all the device's queues.
    pub(crate) fn set_parallel_chunks(&self, width: usize) {
        assert!((2..=HELPERS_MOST).contains(&width));
        let _ = self.parallel.set(width);
    }

    /// Hands `job` to a helper: one idle is woken for it, else one is started where fewer than
    /// [`HELPERS_MOST`] run; else it waits for the first to come free, unless it is taken back
    /// first. Waits for nothing.
    pub(crate) fn hand(self: &Arc<Self>, job: Job) -> Arc<Hand> {
        self.together(Siblings::default(), |_| job)
    }

    /// Publish the group before waking anyone. The first hand owns the join guard, so a
    /// lane can still withdraw the entire walk until that hand has been claimed.
    pub(crate) fn together(
        self: &Arc<Self>,
        siblings: Siblings,
        primary: impl FnOnce(Siblings) -> Job,
    ) -> Arc<Hand> {
        let others = siblings.hands.clone();
        let hand = Hand::new(primary(siblings));
        let mut state = self.state.lock();
        let count = others.iter().flatten().count();
        state.hands.push_back(Queued {
            hand: Arc::clone(&hand),
            siblings: count,
        });
        state.hands.extend(
            others
                .into_iter()
                .flatten()
                .map(|hand| Queued { hand, siblings: 0 }),
        );
        let ready = (count + 1).min(state.idle);
        let start = state
            .hands
            .len()
            .saturating_sub(state.idle)
            .min(count + 1)
            .min(HELPERS_MOST - state.threads);
        state.threads += start;
        drop(state);
        for _ in 0..ready {
            self.work.notify_one();
        }
        for _ in 0..start {
            let helpers = Arc::clone(self);
            let spawned = crate::singleton::start_waited("reims-vgpu.graphics-helper", move || {
                helpers.serve()
            });
            if spawned.is_err() {
                self.state.lock().threads -= 1;
                log::warn!("no helper thread could be started for a command buffer's chunks");
            }
        }
        hand
    }

    /// A helper: the walk hints, then the hands, in the order they came, until none comes for
    /// `idle_for`.
    fn serve(&self) {
        if let Some(threads) = &self.hints {
            threads.give_walk_hints();
        }
        let mut state = self.state.lock();
        loop {
            if let Some(Queued { hand, siblings }) = state.hands.pop_front() {
                // Claim before unlocking. No sibling can start if the lane won the race
                // for the first hand, even when it has not dropped the withdrawn job yet.
                let Some(job) = hand.claim() else {
                    state.hands.drain(..siblings);
                    continue;
                };
                drop(state);
                hand.run(self, job);
                state = self.state.lock();
                continue;
            }
            state.idle += 1;
            let waited = self.work.wait_for(&mut state, self.idle_for);
            state.idle -= 1;
            if waited.timed_out() && state.hands.is_empty() {
                state.threads -= 1;
                return;
            }
        }
    }

    /// The helpers running (for the tests).
    #[cfg(test)]
    pub(crate) fn threads(&self) -> usize {
        self.state.lock().threads
    }

    /// Holds every helper busy until the answer drops, so a hand made meanwhile waits (for the
    /// tests).
    #[cfg(test)]
    pub(crate) fn hold_all(self: &Arc<Self>) -> HeldAll {
        self.hold(HELPERS_MOST)
    }

    /// Holds n workers, leaving the other slots available (for the tests).
    #[cfg(test)]
    pub(crate) fn hold(self: &Arc<Self>, n: usize) -> HeldAll {
        assert!(n <= HELPERS_MOST);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let hands: Vec<_> = (0..n)
            .map(|_| {
                let gate = Arc::clone(&gate);
                self.hand(Box::new(move || {
                    let mut open = gate.0.lock();
                    while !*open {
                        gate.1.wait(&mut open);
                    }
                }))
            })
            .collect();
        assert!(
            crate::graphics::tests::eventually(|| {
                (hands.iter()).all(|h| matches!(*h.state.lock(), HandState::Running))
            }),
            "every helper took a hand"
        );
        HeldAll { gate, hands }
    }
}

/// The slots of a buffer's chunks a helper walks ([`Helpers::hand`]), one for each chunk of the
/// buffer, each filled at most once, by the helper, and taken at most once, by the lane's thread,
/// in the buffer's order: with the chunk the lane's thread asked the helper to start none from
/// on, and whether the helper's walk ended.
pub(crate) struct Slots<T> {
    state: Mutex<SlotsState<T>>,
    filled: Condvar,
}

struct SlotsState<T> {
    items: Vec<Option<T>>,
    /// The helper starts no chunk from this one on ([`Slots::stop_at`]).
    stop_at: usize,
    /// The helper's walk ended: no slot is filled from now on.
    ended: bool,
}

/// The lane's own walk of a buffer whose other chunks it handed over: as it drops, the helper
/// starts no chunk more and its walk has ended, or never starts. The helper's walk is part of the
/// entry of the lane's job ([`crate::entry::run_within`]), so it ends before that does, also where
/// a commit the platform refuses unwinds through the lane's walk.
pub(crate) struct WalkGuard<'a, T>(pub(crate) &'a Hand, pub(crate) &'a Slots<T>);

impl<T> Drop for WalkGuard<'_, T> {
    fn drop(&mut self) {
        self.1.stop_at(0);
        match self.0.take_back() {
            Some(job) => drop(job),
            None => self.0.wait(),
        }
    }
}

/// The end of a helper's walk of its chunks, which ends it as it drops ([`Slots::ending`]).
pub(crate) struct Ending<T>(Arc<Slots<T>>);

impl<T> Drop for Ending<T> {
    fn drop(&mut self) {
        self.0.state.lock().ended = true;
        self.0.filled.notify_all();
    }
}

impl<T> Slots<T> {
    /// The slots of a buffer of `n` chunks, none filled.
    pub(crate) fn new(n: usize) -> Arc<Slots<T>> {
        Arc::new(Slots {
            state: Mutex::new(SlotsState {
                items: (0..n).map(|_| None).collect(),
                stop_at: n,
                ended: false,
            }),
            filled: Condvar::new(),
        })
    }

    /// The helper's walk, until the answer drops: its end, however the walk ends, lets a wait
    /// for a slot it left empty go ([`Self::wait_for`]).
    pub(crate) fn ending(self: &Arc<Self>) -> Ending<T> {
        Ending(Arc::clone(self))
    }

    /// Fills chunk `at`'s slot with `item`, the helper's walk of it.
    pub(crate) fn fill(&self, at: usize, item: T) {
        self.state.lock().items[at] = Some(item);
        self.filled.notify_all();
    }

    /// Whether the helper may start chunk `at`: the lane's thread asked it to start none from an
    /// earlier one or from it on ([`Self::stop_at`]).
    pub(crate) fn starts(&self, at: usize) -> bool {
        at < self.state.lock().stop_at
    }

    /// Asks the helper to start no chunk from `at` on: those before it it still walks.
    pub(crate) fn stop_at(&self, at: usize) {
        let mut state = self.state.lock();
        state.stop_at = state.stop_at.min(at);
    }

    /// Takes chunk `at`'s walk if the helper has already published it, without waiting.
    pub(crate) fn try_take(&self, at: usize) -> Option<T> {
        self.state.lock().items[at].take()
    }

    /// Chunk `at`'s walk, taken, once the helper filled its slot, waiting with no lock of the
    /// caller's held; and whether it waited. `None` where the helper's walk ended leaving it
    /// empty. `waits` runs once, under the slots' lock, where it starts to wait: before the
    /// helper can fill the slot.
    pub(crate) fn wait_for(&self, at: usize, waits: impl FnOnce()) -> (Option<T>, bool) {
        let mut state = self.state.lock();
        let mut waits = Some(waits);
        loop {
            if let Some(item) = state.items[at].take() {
                return (Some(item), waits.is_none());
            }
            if state.ended {
                return (None, waits.is_none());
            }
            if let Some(waits) = waits.take() {
                waits();
            }
            self.filled.wait(&mut state);
        }
    }
}

/// Every helper held busy ([`Helpers::hold_all`]), until it drops.
#[cfg(test)]
pub(crate) struct HeldAll {
    gate: Arc<(Mutex<bool>, Condvar)>,
    hands: Vec<Arc<Hand>>,
}

#[cfg(test)]
impl Drop for HeldAll {
    fn drop(&mut self) {
        *self.gate.0.lock() = true;
        self.gate.1.notify_all();
        for hand in &self.hands {
            hand.wait();
        }
    }
}

/// A worker owns this hand until the job and everything it owns has dropped.
/// If the job unwinds, its worker also leaves the pool.
struct Running<'a> {
    hand: &'a Hand,
    pool: &'a Helpers,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.pool.state.lock().threads -= 1;
        }
        *self.hand.state.lock() = HandState::Done;
        self.hand.done.notify_all();
    }
}

/// Kept until every leaf is joined, even during a primary helper's unwind.
#[derive(Default)]
pub(crate) struct Siblings {
    pub(crate) hands: [Option<Arc<Hand>>; HELPERS_MOST - 2],
}

impl Siblings {
    /// Run every pending leaf before waiting for a claimed one.
    pub(crate) fn join(mut self) {
        for hand in &mut self.hands {
            if let Some(job) = hand.as_ref().and_then(|h| h.take_back()) {
                *hand = None;
                job();
            }
        }
        for hand in &mut self.hands {
            if let Some(claimed) = hand.take() {
                claimed.wait();
            }
        }
    }
}

impl Drop for Siblings {
    fn drop(&mut self) {
        // An early return or unwind must not let a leaf outlive the entry.
        // No more work is needed. Cancel all pending leaves before joining.
        for hand in self.hands.iter().flatten() {
            drop(hand.take_back());
        }
        for hand in self.hands.iter().flatten() {
            hand.wait();
        }
    }
}

impl Hand {
    /// Runs the job, where it was not taken back.
    pub(crate) fn new(job: Job) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HandState::Waiting(job)),
            done: Condvar::new(),
        })
    }

    fn claim(&self) -> Option<Job> {
        let mut state = self.state.lock();
        match std::mem::replace(&mut *state, HandState::Running) {
            HandState::Waiting(job) => Some(job),
            other => {
                *state = other;
                None
            }
        }
    }

    fn run(&self, pool: &Helpers, job: Job) {
        let _running = Running { hand: self, pool };
        #[cfg(test)]
        self.done.notify_all();
        job();
    }

    /// The job, where no helper has started it: it is the caller's from now on, and no helper
    /// runs it. `None` where one has.
    pub(crate) fn take_back(&self) -> Option<Job> {
        let mut state = self.state.lock();
        match std::mem::replace(&mut *state, HandState::Done) {
            HandState::Waiting(job) => Some(job),
            other => {
                *state = other;
                None
            }
        }
    }

    /// Waits until a helper has started the job, or it was taken back (for the tests).
    #[cfg(test)]
    pub(crate) fn wait_started(&self) {
        let mut state = self.state.lock();
        while matches!(*state, HandState::Waiting(_)) {
            self.done.wait(&mut state);
        }
    }

    /// Waits, with no lock of the caller's held, until a helper's run of the job has ended; at
    /// once where it was taken back.
    pub(crate) fn wait(&self) {
        let began = reims_vgpu_vulkan::core::long_waits::begin();
        let mut state = self.state.lock();
        while matches!(*state, HandState::Running) {
            self.done.wait(&mut state);
        }
        drop(state);
        began.end("helper-run");
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A helper whose job unwinds ends its hand, for a wait of it to go on, and leaves its place
    /// to another.
    #[test]
    fn taking_back_the_first_hand_withdraws_its_whole_group() {
        let helpers = Helpers::new(None);
        let held = helpers.hold_all();
        let ran = Arc::new(AtomicUsize::new(0));
        let mut siblings = Siblings::default();
        for next in &mut siblings.hands {
            let ran = Arc::clone(&ran);
            *next = Some(Hand::new(Box::new(move || {
                ran.fetch_add(1, Ordering::Relaxed);
            })));
        }
        let first = helpers.together(siblings, |others| Box::new(move || others.join()));
        let withdrawn = first.take_back().expect("all helpers occupied");
        drop(held);
        // Keep the withdrawn job alive until every helper has passed its queue entry.
        let again = helpers.hold_all();
        assert_eq!(ran.load(Ordering::Relaxed), 0);
        drop(withdrawn);
        drop(again);
    }

    #[test]
    fn siblings_can_run_before_the_first_hand_releases_its_own_work() {
        let helpers = Helpers::new(None);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut siblings = Siblings::default();
        for next in &mut siblings.hands {
            let tx = tx.clone();
            *next = Some(Hand::new(Box::new(move || {
                let _ = tx.send(());
            })));
        }
        let (sent, events) = std::sync::mpsc::channel();
        let first = helpers.together(siblings, |others| {
            Box::new(move || {
                for _ in 0..HELPERS_MOST - 2 {
                    if rx.recv_timeout(Duration::from_secs(5)).is_err() {
                        return;
                    }
                }
                others.join();
                let _ = sent.send(());
            })
        });
        events.recv_timeout(Duration::from_secs(10)).unwrap();
        first.wait();
    }

    #[test]
    fn an_unwinding_helper_finishes_its_hand_and_releases_its_place() {
        let helpers = Helpers::new(None);
        let _held = helpers.hold(HELPERS_MOST - 1);
        let failed = helpers.hand(Box::new(|| {
            std::panic::resume_unwind(Box::new("worker unwinds"));
        }));
        assert!(crate::graphics::tests::eventually(|| matches!(
            *failed.state.lock(),
            HandState::Done
        )));
        assert_eq!(helpers.threads(), HELPERS_MOST - 1);
        let (signal, next) = std::sync::mpsc::channel();
        let again = helpers.hand(Box::new(move || {
            let _ = signal.send(());
        }));
        assert!(next.recv_timeout(Duration::from_secs(5)).is_ok());
        again.wait();
    }

    #[test]
    fn unwinding_through_a_taken_back_leaf_cancels_the_other_one() {
        let helpers = Helpers::new(None);
        let _held = helpers.hold_all();
        let first = helpers.hand(Box::new(|| {
            std::panic::resume_unwind(Box::new("inline leaf unwinds"));
        }));
        let second = helpers.hand(Box::new(|| {}));
        let watch = Arc::clone(&second);
        let siblings = Siblings {
            hands: [Some(first), Some(second)],
        };
        let run = std::thread::Builder::new()
            .spawn(move || siblings.join())
            .unwrap();
        assert!(run.join().is_err());
        assert!(matches!(*watch.state.lock(), HandState::Done));
    }

    #[test]
    fn a_queued_sibling_runs_before_waiting_for_a_claimed_one() {
        let helpers = Helpers::new(None);
        let _held = helpers.hold(HELPERS_MOST - 1);
        let (signal, pending) = std::sync::mpsc::channel();
        let before_timeout = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&before_timeout);
        let first = helpers.hand(Box::new(move || {
            if pending.recv_timeout(Duration::from_secs(2)).is_ok() {
                observed.store(1, Ordering::SeqCst);
            }
        }));
        assert!(crate::graphics::tests::eventually(|| matches!(
            *first.state.lock(),
            HandState::Running
        )));
        // The pool is now full. Waiting for first before taking back
        // second would leave it blocked until the timeout.
        let second = helpers.hand(Box::new(move || {
            let _ = signal.send(());
        }));
        Siblings {
            hands: [Some(first), Some(second)],
        }
        .join();
        assert_eq!(before_timeout.load(Ordering::SeqCst), 1);
    }

    /// A hand runs on a helper, once, and its wait returns after it ran; one taken back before a
    /// helper took it never runs there.
    #[test]
    fn a_hand_runs_once_on_a_helper_or_is_taken_back() {
        let helpers = Helpers::with_idle(None, Duration::from_millis(50));
        let ran = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&ran);
        let hand = helpers.hand(Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        hand.wait();
        assert!(crate::graphics::tests::eventually(|| ran
            .load(Ordering::SeqCst)
            == 1));
        hand.wait();
        assert!(hand.take_back().is_none(), "run: nothing to take back");

        // Every helper busy: a later hand waits, and is taken back.
        let held = helpers.hold_all();
        let counted = Arc::clone(&ran);
        let late = helpers.hand(Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        let job = late.take_back().expect("no helper was free");
        late.wait();
        drop(held);
        assert_eq!(
            ran.load(Ordering::SeqCst),
            1,
            "the hand taken back never ran"
        );
        job();
        assert_eq!(ran.load(Ordering::SeqCst), 2);
        assert!(
            crate::graphics::tests::eventually(|| helpers.threads() == 0),
            "idle helpers go"
        );
    }

    /// A lane that unwinds out of its walk asks the helper to start no chunk more, and its unwind
    /// waits for the one the helper is at.
    #[test]
    fn an_unwinding_lane_stops_and_joins_a_claimed_walk() {
        let helpers = Helpers::new(None);
        let slots = Slots::<()>::new(1);
        let gate = Arc::clone(&slots);
        let hand = helpers.hand(Box::new(move || {
            if crate::graphics::tests::eventually(|| !gate.starts(0)) {
                gate.fill(0, ());
            }
        }));
        hand.wait_started();
        let watch = Arc::clone(&hand);
        let observed = Arc::clone(&slots);
        let lane = std::thread::Builder::new()
            .spawn(move || {
                let _walking = WalkGuard(&hand, &slots);
                std::panic::resume_unwind(Box::new("a part's commit unwinds"));
            })
            .unwrap();
        assert!(lane.join().is_err());
        assert!(matches!(*watch.state.lock(), HandState::Done));
        assert!(observed.state.lock().items[0].is_some());
    }

    /// A lane that unwinds out of its walk before a helper started its chunks takes them back.
    #[test]
    fn an_unwinding_lane_cancels_an_unclaimed_walk() {
        let helpers = Helpers::new(None);
        let _held = helpers.hold_all();
        let slots = Slots::<()>::new(1);
        let hand = helpers.hand(Box::new(|| {}));
        let watch = Arc::clone(&hand);
        let lane = std::thread::Builder::new()
            .spawn(move || {
                let _walking = WalkGuard(&hand, &slots);
                std::panic::resume_unwind(Box::new("before a helper starts"));
            })
            .unwrap();
        assert!(lane.join().is_err());
        assert!(matches!(*watch.state.lock(), HandState::Done));
    }

    /// A chunk's slot is taken once it is filled, whichever comes first, waiting only where it is
    /// empty; one the helper's walk ended leaving empty answers none; and the helper starts no
    /// chunk from the first one it was asked to stop at on.
    #[test]
    fn a_chunk_s_slot_is_taken_once_filled_or_answers_none_once_the_walk_ended() {
        let slots = Slots::<u32>::new(4);
        slots.fill(0, 10);
        let waits = AtomicUsize::new(0);
        let count = || {
            waits.fetch_add(1, Ordering::SeqCst);
        };
        assert_eq!(
            slots.wait_for(0, count),
            (Some(10), false),
            "filled first: no wait"
        );
        assert_eq!(waits.load(Ordering::SeqCst), 0, "filled first: no wait");
        assert!(slots.starts(3));
        slots.stop_at(3);
        slots.stop_at(4);
        assert!(
            slots.starts(2) && !slots.starts(3),
            "the earliest stop holds"
        );
        let filler = Arc::clone(&slots);
        let waits_at = |n: usize| {
            let waits = &waits;
            move || crate::graphics::tests::eventually(|| waits.load(Ordering::SeqCst) == n)
        };
        let (first, second) = (waits_at(1), waits_at(2));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let ending = filler.ending();
                assert!(first(), "the take of slot 1 waits");
                filler.fill(1, 11);
                assert!(second(), "the take of slot 2 waits");
                drop(ending);
            });
            assert_eq!(slots.wait_for(1, count), (Some(11), true), "its fill");
            assert_eq!(
                slots.wait_for(2, count),
                (None, true),
                "the walk ended leaving it empty"
            );
        });
        assert_eq!(slots.wait_for(1, count), (None, false), "taken once");
        assert_eq!(waits.load(Ordering::SeqCst), 2, "once a wait");
    }
}
