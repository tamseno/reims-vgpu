//! Large surfaces' images made ahead, off the thread that carries the guest's ring
//! ([`ImagesAhead`]).
//!
//! The platform's runtime keeps memory made ahead for an image of up to its unit ([`PIECE`],
//! 16 MiB), and makes a longer one's on the thread that asks. A shape's image is asked for on the
//! ring-0 lane that names its surface, and a command buffer over the surface waits for that lane,
//! so a slow make holds back the frame, and the app takes another surface for its next one
//! meanwhile, whose image is one more make. **Measured** 2026-12-26 on an Intel UHD 630 under
//! Windows with nothing else running, a macOS 26.7.2 guest starting an app full screen at
//! 3840x2160 18 times: of 61 such makes 8 took 20 ms or more, the longest 36.0 ms, with none of it
//! on a CPU, and one start took 8 surfaces where the others took 3.
//!
//! So an ask of an image over [`AHEAD_OVER`] that finds none ready makes its own, as before, and
//! has [`AHEAD`] more of its kind made after it on a thread of these images' own, unless images
//! of another kind are kept or being made: a large window being resized asks for a new size at each
//! step, and one alone of these has images made ahead that none takes until they go. An app's layer
//! takes three surfaces, so the two after its first find theirs made. An ask that finds one
//! ready has none made: a layer of three costs three makes, as without this, and one that takes
//! more has the next two made after its fourth. An ask that comes while its kind's make runs waits
//! for that make alone (`spares`), and an ask of another kind for none.
//!
//! - **The kind** is all the image is made with: its whole descriptor, and the device's recoveries,
//!   as an image of a lost device's is made again without its bytes.
//! - **What the guest sees** does not change: the image is the platform's own, at no resource index,
//!   address or id of the guest's, cleared at its make as one made at the ask is.
//! - **Memory.** Those kept and being made are of one kind, so they are never more than [`AHEAD`],
//!   whatever is asked for. One no ask took goes [`KEPT_NS`] after its make, so none is held at
//!   rest. None is made where they would be over an eighth of
//!   the caches' budget, or while the process records.
//! - **A reset, a save or the device's end** waits for the one make running, at most.

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use reims_vgpu_vulkan::core::platform::device::GpuDevice as _;
use reims_vgpu_vulkan::core::platform::values::TextureDesc;
use reims_vgpu_vulkan::core::platform::{Handle as _, Platform};

use super::super::age_timer::{AgeStop, AgeTimer};
use super::spares::{SpareCodes, Spares};
use super::{Now, PIECE, ShapeMaker};

/// The images made ahead after an ask that found none: with it, the three surfaces of an app's
/// layer.
const AHEAD: usize = 2;

/// Maximum concurrent recurring large surface kinds pre-warmed simultaneously (e.g., full-screen
/// desktop + active app window + browser viewport), staying within `spares::MOST_SPARES` (8).
const MAX_KINDS: usize = 3;

/// Number of recently requested kinds remembered to distinguish recurring multi-window sizes from
/// one-shot window-resize steps.
const RECENT_KINDS: usize = 8;

/// Images of more bytes than this are made ahead: the platform's runtime makes the memory of
/// those up to it ahead itself.
pub(super) const AHEAD_OVER: u64 = PIECE;

/// How long, in nanoseconds, an image made ahead is kept for an ask: 5 s in production to ride
/// out short pauses between high-refresh scrolling bursts without holding stale 4K spare images
/// across window closes (1 s in tests, whose virtual clock tests expect 1 s expiry).
#[cfg(not(test))]
const KEPT_NS: u64 = 5_000_000_000;
#[cfg(test)]
const KEPT_NS: u64 = 1_000_000_000;

/// The kinds the images made ahead count (the module doc). No degradation.
static CODES: SpareCodes = SpareCodes {
    used: "surface-images-ahead-used",
    missed: "surface-images-ahead-missed",
    waited: "surface-images-ahead-waited",
    wait_ns: "surface-images-ahead-wait-ns",
    wait_max_ns: "surface-images-ahead-wait-max-ns",
    made: "surface-images-ahead-made",
    dropped: "surface-images-ahead-dropped",
};

/// The images made ahead for a device's caches (the module doc).
pub(super) struct ImagesAhead<P: Platform> {
    spares: Arc<Spares<(TextureDesc, u64), P::Texture>>,
    /// Recently missed kinds in MRU-at-back order: seeing a kind a second time identifies a
    /// recurring multi-window layer size rather than a one-shot resize step.
    recent: Mutex<VecDeque<(TextureDesc, u64)>>,
    /// Lets go of those no ask took, stopped as these go.
    timer: AgeStop,
    /// Images of more bytes than this are made ahead ([`AHEAD_OVER`]).
    over: u64,
    /// The most nanoseconds an ask waits for the make of its image (`spares::TAKE_WAIT_NS`).
    wait: u64,
}

impl<P: Platform> ImagesAhead<P> {
    /// None made yet; each make will hold the device's reset `gate` shared. `None` where the
    /// host refuses the thread that lets go of those not taken, logged: images are then made at
    /// their asks alone.
    pub(super) fn new(
        platform: Arc<P>,
        gate: Arc<RwLock<()>>,
        now: Now,
        over: u64,
        wait: u64,
    ) -> Option<Self> {
        let spares = Arc::new(Spares::new(
            "reims-vgpu.graphics-images-ahead",
            gate,
            &CODES,
            Arc::clone(&now),
        ));
        spares.set_depth(AHEAD as u64);
        let timer = Arc::new(AgeTimer::new(now, KEPT_NS));
        let aged = Arc::downgrade(&spares);
        let started = timer.start(
            "reims-vgpu.graphics-images-ahead-age",
            platform,
            move |now| match aged.upgrade() {
                Some(spares) => ControlFlow::Continue(spares.age(now, KEPT_NS)),
                None => ControlFlow::Break(()),
            },
        );
        if let Err(error) = started {
            log::warn!(
                kind:% = "images-ahead";
                "no large surface's image is made ahead, as those not taken could not be let go \
                 of ({error}): each is made as it is asked for"
            );
            return None;
        }
        Some(ImagesAhead {
            spares,
            recent: Mutex::new(VecDeque::with_capacity(RECENT_KINDS)),
            timer: AgeStop(timer),
            over,
            wait,
        })
    }

    /// Whether an image of `bytes` is made ahead, where the caches may hold `budget`, if any
    /// bounds them.
    pub(super) fn takes(&self, bytes: u64, budget: Option<u64>) -> bool {
        let held = bytes.saturating_mul(AHEAD as u64);
        bytes > self.over
            && budget.is_none_or(|budget| held <= budget / 8)
            && !reims_vgpu_vulkan::recorder::on()
    }

    /// Notes a miss for `kind` in the recent-kinds LRU, returning whether `kind` was already seen
    /// recently (indicating a recurring multi-window layer size rather than a one-shot resize).
    fn note_miss(&self, kind: (TextureDesc, u64)) -> bool {
        let mut recent = self.recent.lock();
        if let Some(pos) = recent.iter().position(|k| *k == kind) {
            let _ = recent.remove(pos);
            recent.push_back(kind);
            return true;
        }
        if recent.len() >= RECENT_KINDS {
            let _ = recent.pop_front();
        }
        recent.push_back(kind);
        false
    }

    /// An image of `desc` on `device`: one made ahead, where one is or is being made, else one
    /// `maker` makes now, with [`AHEAD`] more made after it (for a single kind on first sight, or
    /// up to [`MAX_KINDS`] recurring kinds concurrently within `budget / 8`). `None` where `maker`
    /// makes none.
    pub(super) fn image(
        &self,
        maker: &ShapeMaker<P>,
        device: &P::Device,
        desc: &TextureDesc,
        bytes: u64,
        budget: Option<u64>,
    ) -> Option<P::Texture> {
        let kind = (*desc, device.recoveries());
        if let Some(image) = self.spares.take_within(&kind, self.wait) {
            return Some(image);
        }
        let image = maker(device, desc, false)?;
        let recurring = self.note_miss(kind);
        let (maker, device, desc) = (Arc::clone(maker), device.clone_ref(), *desc);
        let make_one = move || maker(&device, &desc, false);
        let multi_bytes = bytes.saturating_mul((AHEAD * MAX_KINDS) as u64);
        let multi_fits = budget.is_none_or(|budget| multi_bytes <= budget / 8);
        if recurring && multi_fits {
            self.spares.want(kind, make_one);
        } else {
            self.spares.want_alone(kind, make_one);
        }
        self.timer.0.wanted();
        Some(image)
    }

    /// Waits until no image is being made ahead, then how many are kept.
    #[cfg(test)]
    pub(super) fn settled(&self) -> usize {
        self.spares.settle();
        self.spares.kept().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ApiPlatform as _;
    use reims_vgpu_vulkan::core::platform::os::Clock as _;
    use reims_vgpu_vulkan::core::testkit::FakePlatform;

    #[test]
    fn recurring_multi_size_layers_keep_spares_while_one_shot_resizes_do_not() {
        let platform = Arc::new(FakePlatform::new());
        let device = platform.metal_device(None).expect("device");
        let now_p = Arc::clone(&platform);
        let now: Now = Arc::new(move || now_p.clock().now_mono());
        let ahead = ImagesAhead::new(
            Arc::clone(&platform),
            Arc::default(),
            now,
            128,
            super::super::spares::TAKE_WAIT_NS,
        )
        .expect("images ahead");
        let maker_p = Arc::clone(&platform);
        let maker: ShapeMaker<FakePlatform> =
            Arc::new(move |dev, desc, _| maker_p.own_texture(dev, desc));

        let size_a = TextureDesc {
            width: 32,
            height: 32,
            pixel_format: 80,
            ..TextureDesc::default()
        };
        let size_b = TextureDesc {
            width: 64,
            height: 32,
            pixel_format: 80,
            ..TextureDesc::default()
        };
        let size_c = TextureDesc {
            width: 48,
            height: 32,
            pixel_format: 80,
            ..TextureDesc::default()
        };

        // First ask of size A triggers AHEAD = 2 spares.
        assert!(ahead.image(&maker, &device, &size_a, 4096, None).is_some());
        assert_eq!(ahead.settled(), 2);

        // One-shot ask of size C does NOT pre-make spares while A holds spares.
        assert!(ahead.image(&maker, &device, &size_c, 6144, None).is_some());
        assert_eq!(ahead.settled(), 2);

        // First ask of size B does not pre-make spares yet, second ask recognizes B as recurring
        // and pre-makes 2 spares for B alongside A's 2 spares (4 total).
        assert!(ahead.image(&maker, &device, &size_b, 8192, None).is_some());
        assert_eq!(ahead.settled(), 2);
        assert!(ahead.image(&maker, &device, &size_b, 8192, None).is_some());
        assert_eq!(ahead.settled(), 4);

        // Both A and B now hit spares without shrinking the other kind's spares.
        assert!(ahead.image(&maker, &device, &size_a, 4096, None).is_some());
        assert!(ahead.image(&maker, &device, &size_b, 8192, None).is_some());
        assert_eq!(ahead.settled(), 2);

        // Under a tight low-VRAM budget where `AHEAD * MAX_KINDS * bytes > budget / 8`, a
        // recurring second kind must fall back to `want_alone` instead of expanding spares.
        let tight_budget = Some(8192 * (AHEAD as u64) * 8); // fits AHEAD alone, not MAX_KINDS
        assert!(
            ahead
                .image(&maker, &device, &size_c, 8192, tight_budget)
                .is_some()
        );
        assert_eq!(ahead.settled(), 2);
    }
}
