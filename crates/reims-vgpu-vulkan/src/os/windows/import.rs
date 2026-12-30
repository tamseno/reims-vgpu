//! A new view of guest RAM can take a soft fault per page, even when the
//! original mapping is resident. Resolve those faults before suspending the
//! guest for the driver's read and write probe. A read alone never establishes
//! residency for the future and does not take the place of the guest hold.

use crate::core::host::HostPtr;
use std::sync::atomic::{AtomicBool, Ordering};

const PAGE: usize = 4096;
const READERS: usize = 4;

/// The time to start helpers exceeds the savings on small imports. On an
/// RTX 5080, preparing a fresh 36 MiB view with four readers took 1.9 ms
/// and left 2.8 ms in the driver, down from 6.1 ms there. One reader took
/// 4.5 ms by itself. Avoid competing preparations on concurrent imports.
fn eligible(bytes: usize, cpus: usize) -> bool {
    cpus >= 2 * READERS && bytes >= 16 << 20 && bytes.is_multiple_of(PAGE)
}

fn part(pages: usize, i: usize) -> std::ops::Range<usize> {
    pages * i / READERS..pages * (i + 1) / READERS
}

/// Touch disjoint ranges. Each helper finishes before the mapping can be
/// released. The caller reads a range itself if a helper cannot start.
///
/// # Safety
///
/// Every page is a readable page of the host's shared section throughout
/// this call. The view stays mapped even if the guest writes to it.
#[expect(
    clippy::disallowed_types,
    reason = "the scoped readers only load bytes and never call a driver"
)]
pub(crate) unsafe fn prepare_import(first: HostPtr, bytes: usize) -> bool {
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    if bytes < 16 << 20
        || !eligible(
            bytes,
            std::thread::available_parallelism().map_or(1, usize::from),
        )
        || ACTIVE.swap(true, Ordering::Acquire)
    {
        return false;
    }
    struct Preparing;
    impl Drop for Preparing {
        fn drop(&mut self) {
            ACTIVE.store(false, Ordering::Release);
        }
    }
    let _active = Preparing;
    let pages = bytes / PAGE;
    let read = |i: usize| {
        for page in part(pages, i) {
            let at = first.as_ptr::<u8>().wrapping_add(page * PAGE);
            // SAFETY: read a single byte of the live RAM mapping. No reference
            // to guest memory is created. The value, which another processor
            // can change under us, is never observed by Rust.
            unsafe {
                std::arch::asm!(
                    "mov {scratch}, byte ptr [{address}]",
                    address = in(reg) at,
                    scratch = out(reg_byte) _,
                    options(nostack, preserves_flags),
                );
            }
        }
    };
    std::thread::scope(|scope| {
        for i in 1..READERS {
            if std::thread::Builder::new()
                .name("graphics-page-read".to_owned())
                .spawn_scoped(scope, move || read(i))
                .is_err()
            {
                read(i);
            }
        }
        read(0);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_large_whole_views_get_helpers() {
        assert!(!eligible(3 << 20, 32));
        assert!(!eligible(36 << 20, 4));
        assert!(!eligible((16 << 20) - PAGE, 32));
        assert!(eligible(16 << 20, 8));
        assert!(eligible(3840 * 2160 * 4, 8));
        assert!(!eligible((36 << 20) + 1, 8));
    }

    #[test]
    fn readers_cover_the_view_once_including_the_last_page() {
        for pages in 4096..4096 + READERS {
            assert!((0..READERS).flat_map(|i| part(pages, i)).eq(0..pages));
        }
    }

    #[test]
    fn preparing_an_uneven_number_of_pages_keeps_every_byte() {
        let mut memory = vec![0x5a_u8; (16 << 20) + 3 * PAGE];
        let pointer = HostPtr::from_ptr(memory.as_mut_ptr());
        // SAFETY: the initialized private test pages stay live across the call.
        let _ = unsafe { prepare_import(pointer, memory.len()) };
        assert!(memory.iter().all(|&byte| byte == 0x5a));
    }
}
