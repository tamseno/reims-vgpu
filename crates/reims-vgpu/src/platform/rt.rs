//! `RtPlatform` as an `ApiPlatform`: the platform over metal2vulkan-runtime
//! (`reims_vgpu_vulkan::rt_platform`), built piece by piece. A piece not built yet is a counted,
//! typed refusal there. A graphics device's start makes the process's rt device and answers the
//! guest's device info from it; the guest's work is refused at each unbuilt piece it reaches.

use std::sync::OnceLock;

use reims_vgpu_vulkan::core::num::ToU64 as _;
use reims_vgpu_vulkan::core::platform::{Handle as _, Platform};
use reims_vgpu_vulkan::os::GuestRamFile;
use reims_vgpu_vulkan::rt_platform::RestoreFence;
use reims_vgpu_vulkan::{RtPlatform, rt_platform};

use super::*;

/// The pool's blocks of host memory on `device` (`pool::HostMemoryBlocks`): memfds of the
/// process's own imported as dma-bufs, each known to `device` from its take until just before it
/// goes back, as rt's blocks are; `Err` with why where its first import, of 64 KiB, which it gives
/// back, is refused (`HostMemoryBlocks::check`).
#[cfg(target_os = "linux")]
fn host_memory_blocks(
    device: &<RtPlatform as Platform>::Device,
) -> Option<Result<Arc<dyn crate::pool::BlockSource>, String>> {
    let known = Box::new(device.known_blocks().clone());
    let blocks = crate::pool::HostMemoryBlocks::new(device.clone_ref(), known);
    let source = blocks.check().map(|()| Arc::new(blocks));
    Some(source.map(|blocks| blocks as Arc<dyn crate::pool::BlockSource>))
}

/// None off Linux: macOS and Windows make no pool blocks of host memory.
#[cfg(not(target_os = "linux"))]
fn host_memory_blocks(
    _device: &<RtPlatform as Platform>::Device,
) -> Option<Result<Arc<dyn crate::pool::BlockSource>, String>> {
    None
}

impl ApiPlatform for RtPlatform {
    /// rt places a shape's image in a Private block of its own, whose bytes the shape's first
    /// fill writes before anything reads them, rather than clearing an image of its own
    /// ([`ApiPlatform::placed_shape_image`]).
    const PLACED_SHAPE_IMAGES: bool = true;

    /// rt places a pinned buffer or heap at its pin only inside a block it knows that the make
    /// names (`reims_vgpu_vulkan::rt_platform::buffer`, "A pinned address"), and counts each other
    /// one (`rt-gpu-address-unpinned`), which the decoder counts again by kind.
    const PINS_IN_BLOCKS: bool = true;

    fn process() -> Arc<RtPlatform> {
        crate::singleton::platform()
    }

    fn display_thread(&self) -> SerialQueue {
        static DISPLAY: OnceLock<SerialQueue> = OnceLock::new();
        (DISPLAY.get_or_init(|| SerialQueue::new(self.threads(), DISPLAY_THREAD_LABEL))).clone()
    }

    /// The process's platform is the one [`crate::singleton::platform`] made: a platform of a
    /// test's own (`rt_test_end::platform`) is another instance. Asking makes none.
    fn is_process(platform: &Arc<RtPlatform>) -> bool {
        crate::singleton::made().is_some_and(|made| Arc::ptr_eq(made, platform))
    }

    fn keep_code_in_memory(&self, device: &<Self as Platform>::Device) {
        reims_vgpu_vulkan::os::keep_code_in_memory(device.driver_function());
    }

    /// The files behind the map's ranges, registered while the device lives
    /// ([`lease_guest_ram`]): on Linux the views of a pages block's guest pages, an
    /// app's no-copy memory, are mapped from them, and where the GPU takes no pointer to those
    /// pages, the device imports a dma-buf of them (`rt_platform::import_known`). The ranges are
    /// named to the compile helpers' room too, which leaves the guest its unresident RAM.
    fn guest_memory(&self, map: &MemoryMap) -> Box<dyn Any + Send + Sync> {
        lease_guest_ram(map)
    }

    /// rt's blocks (`pool::RtBlocks`), each known to `device` from its take until just before it
    /// goes back (`KnownBlocks`): the buffers and heaps the guest pins inside its pool's blocks
    /// and its Private blocks are ranges of them, at the guest's addresses. The source holds the
    /// platform's handle of `device`, which the let-go of the device counts and waits for.
    fn block_source(
        &self,
        device: &<Self as Platform>::Device,
    ) -> Option<Arc<dyn crate::pool::BlockSource>> {
        let known = Box::new(device.known_blocks().clone());
        Some(Arc::new(
            crate::pool::RtBlocks::new(device.clone_ref(), known).for_boot(),
        ))
    }

    /// On Linux, memfds of the process's own imported into `device` as dma-bufs
    /// ([`host_memory_blocks`]). None on macOS and Windows, whose hosts never ask for them.
    fn host_memory_block_source(
        &self,
        device: &<Self as Platform>::Device,
    ) -> Option<Result<Arc<dyn crate::pool::BlockSource>, String>> {
        host_memory_blocks(device)
    }

    /// rt's import of a pages block's view ([`import_view`]).
    fn view_imports(&self) -> Option<ViewImports<RtPlatform>> {
        Some(Arc::new(import_view))
    }

    /// rt's zero-remap import of a pages block's host RAM runs directly into a known Shared copy
    /// block ([`import_view_runs`]).
    fn view_run_imports(&self) -> Option<ViewRunImports<RtPlatform>> {
        Some(Arc::new(import_view_runs))
    }

    /// On Windows, where the first byte of each page a driver imports by its pointer is read and
    /// written back, at every import of it (**measured** on an Intel GPU, with Vulkan alone;
    /// `graphics::decode::surface_cache::shapes`, "The hold"). It isn't that driver's doing alone:
    /// Direct3D 12 opening a heap at the pages' address (`OpenExistingHeapFromAddress`) does it too,
    /// on that GPU's driver and on Windows' own software renderer, so no heap of its is a way out.
    /// **Measured** on a UHD 630, 2 s each, stores to the first bytes of 256 pages of a section
    /// lost while the pages were imported again and again, by a WHPX vCPU and by a thread of the
    /// host's: Vulkan 589 in 97 imports and 248 in 46; Direct3D 12 on the GPU 305 in 27 and 126 in
    /// 10, on the software renderer 143 in 46 and 80 in 48. None was lost at a page's bytes 1 and
    /// 64, nor at the first byte with one import kept while the GPU worked in the first page. That
    /// it is Windows' kernel, as it probes the pages for writing, and so the same for every driver,
    /// is still supposed: no AMD or NVIDIA driver was measured, and every Windows host is taken to
    /// do it. So a second import of pages undoes the GPU's writes through the first too. Not on
    /// Linux: with the GPU filling pages through one import while a second of them was made, none
    /// of 18,419 rounds lost a byte on RADV (Radeon 780M) nor of 7,127 on NVIDIA's driver
    /// (RTX 2080), nor did a CPU's write during the import on either (**measured**). Not run on
    /// ANV, nor on macOS.
    fn imports_write_pages(&self) -> bool {
        #[cfg(windows)]
        {
            probe_imports_write_pages(self)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// On Linux, as the driver answers an import of the page: RADV refuses a memfd's pages, the
    /// guest's RAM and the device's region among them. Elsewhere every import is by its pages'
    /// address.
    #[cfg(target_os = "linux")]
    unsafe fn takes_pointer(
        &self,
        device: &<Self as Platform>::Device,
        at: HostPtr,
        then: Box<dyn FnOnce() + Send>,
    ) -> bool {
        // SAFETY: the caller's contract, which is the same.
        unsafe { rt_platform::takes_pointer(device, at, then) }
    }

    /// The process's default device, or the device whose registry ID is `id`
    /// (`Platform::open_device`).
    fn metal_device(&self, registry_id: Option<u64>) -> Option<<Self as Platform>::Device> {
        match registry_id {
            None => self.system_default_device(),
            Some(id) => self.open_device(id),
        }
    }

    /// The limit rt's device is opened with from now on (`RtPlatform::set_host_memory_limit`):
    /// rt refuses a Shared allocation of its pool, or a Private one spilling out of the GPU's
    /// Private memory type (any, where the GPU shares the host's memory), that would take the host memory it holds past it (rt's
    /// `DeviceOptions::host_memory_limit` and `Limit::HostMemory`).
    fn limit_host_memory(&self, bytes: Option<u64>) {
        self.set_host_memory_limit(bytes);
    }

    /// `RtDevice::memory_room`.
    fn memory_room(device: &Self::Device) -> Option<u64> {
        device.memory_room()
    }

    /// The platform's let-go of the process's rt device (`RtPlatform::let_go_of_device`): where
    /// nothing beyond the platform held it, rt tears it down on the calling thread before this
    /// returns, so that no device of rt's is live as the process exits.
    fn let_go_of_devices(&self, bound: std::time::Duration) -> Result<(), String> {
        self.let_go_of_device(bound)
    }

    /// On Linux a shared mapping of a memfd of the library's, registered in its backing table
    /// (`reims_vgpu_vulkan::os::RegionMemory`): RADV takes no pointer to it and imports dma-bufs
    /// of its blocks' pages (`rt_platform::buffer`, "Dma-bufs of the pages"), which spares each of
    /// the device's submissions amdgpu's walk of every page of a userptr import; a device that
    /// takes the pointer imports it by pointer. None on macOS and Windows, whose region is its own
    /// private memory.
    /// The scanouts' tail lies in the same memfd, past BAR 2's bytes: its pages, like those,
    /// take memory only as they are first touched.
    #[cfg(target_os = "linux")]
    fn graphics_region(
        &self,
        len: usize,
        tail: usize,
    ) -> Option<reims_vgpu_graphics::region::Region> {
        let memory = reims_vgpu_vulkan::os::RegionMemory::new(len.checked_add(tail)?.to_u64())?;
        let base = memory.base();
        // SAFETY: the memory's `len + tail` bytes from its page-aligned first byte are fresh zeros
        // of a mapping of its own, read and write, which nothing else reaches and which it unmaps
        // only as it drops, after the region's last use.
        unsafe {
            reims_vgpu_graphics::region::Region::over_with_tail(base, len, tail, Box::new(memory))
        }
    }

    /// The whole texture, through rt's `getBytes:` (`RtTexture::read_pixels`); `dst` is left as
    /// it was where rt refuses it, counted.
    #[cfg(test)]
    fn read_pixels(
        &self,
        texture: &<Self as Platform>::Texture,
        dst: &mut [u8],
        bytes_per_row: usize,
    ) {
        texture.read_pixels(dst, bytes_per_row);
    }

    /// rt's image for views (`RtObj::<RtDevice>::new_texture_for_views`, metal2vulkan-runtime's
    /// `Device::new_texture_for_views`): it takes no index, and the guest's textures over the
    /// shape are its views at their own. Nil where rt refuses it, counted.
    fn shape_image(
        &self,
        device: &<Self as Platform>::Device,
        desc: &TextureDesc,
    ) -> Option<<Self as Platform>::Texture> {
        device.new_texture_for_views(desc)
    }

    /// rt's image for views placed in a Private block of its own
    /// (`RtObj::<RtDevice>::new_placed_texture_for_views`), its bytes the block's as they are.
    /// `None` where rt places none, counted.
    fn placed_shape_image(
        &self,
        device: &<Self as Platform>::Device,
        desc: &TextureDesc,
    ) -> Option<<Self as Platform>::Texture> {
        device.new_placed_texture_for_views(desc)
    }

    /// Where the device's memory is the host's (rt's `has_unified_memory`): rt makes a texture
    /// over host memory's import in place on such a device alone, and refuses it on a discrete or
    /// virtual one with the host-memory cause (`RtObj::<RtBuffer>::new_texture_in_place_for_views`),
    /// so there a surface's shape lies in place over its pages where it may, the import of the
    /// pages kept while one does (`graphics::decode::surface_cache`'s `shapes`, "In place").
    fn shapes_in_place(&self, device: &<Self as Platform>::Device) -> bool {
        device.rt().has_unified_memory()
    }

    /// The kind of memory the platform's imports of the host's pages lie in where it makes them
    /// all by the pages' pointer (`reims_vgpu_vulkan::rt_platform::pages_memory_kind`).
    fn pages_memory_kind(&self, device: &<Self as Platform>::Device) -> Option<&'static str> {
        let _ = device;
        reims_vgpu_vulkan::rt_platform::pages_memory_kind()
    }

    /// rt's texture over the import's buffer in place alone, an image for views
    /// (`RtObj::<RtBuffer>::new_texture_in_place_for_views`): refused with rt's why where rt would
    /// make it any other way, and the kind of memory the refusal holds for where rt's cause comes
    /// from the descriptor and that kind alone, or from the pitch beside them
    /// (`RtObj::<RtBuffer>::kept_memory`, `rt_platform::holds_at_its_pitch`).
    fn shape_image_in_place(
        &self,
        device: &<Self as Platform>::Device,
        over: &<Self as Platform>::Buffer,
        desc: &TextureDesc,
        (offset, bytes_per_row): (u64, u64),
        fence: &mut dyn RestoreFence,
    ) -> Result<<Self as Platform>::Texture, InPlaceRefused> {
        let _ = device;
        (over.new_texture_in_place_for_views(desc, offset, bytes_per_row, fence))
            .map_err(|why| in_place_refused(why, over.kept_memory(why), bytes_per_row))
    }

    /// rt's answer for a buffer over the import it has not made
    /// (`RtObj::<RtDevice>::texture_over_pages_refused`), the make's own; and while the process
    /// records, whose stream holds no make in place, `recording`, as the make itself is refused
    /// (`RtObj::<RtBuffer>::new_texture_in_place_for_views`).
    fn shape_image_refused(
        &self,
        device: &<Self as Platform>::Device,
        length: u64,
        desc: &TextureDesc,
        (offset, bytes_per_row): (u64, u64),
    ) -> Option<InPlaceRefused> {
        if reims_vgpu_vulkan::recorder::on() {
            return Some(InPlaceRefused::of("recording"));
        }
        let refused = device.texture_over_pages_refused(length, desc, offset, bytes_per_row);
        refused.map(|(why, memory)| in_place_refused(why, memory, bytes_per_row))
    }

    /// The first of the host's video arms that takes the device (`graphics::video_choice`): on
    /// Linux, NVDEC's decodes on an NVIDIA GPU, then VA-API's on the GPU's render node; on
    /// Windows, VA-API's on the GPU's DXGI adapter; none on macOS.
    fn graphics_video(
        &self,
        device: &<Self as Platform>::Device,
        runtime: Arc<dyn reims_vgpu_video::core::runtime::Runtime>,
    ) -> Option<Arc<dyn crate::GraphicsVideo<Self>>> {
        crate::graphics::rt_graphics_video(device, runtime)
    }
}

/// rt's import of the `length` bytes of a pages block's view at `first`, as a no-copy buffer's is
/// made and counted, known to `device` from now (`rt_platform::import_known`), a copy of the pages
/// whose GPU writes are dropped where the block's process maps them read-only (`access`), which
/// reads them once where they never change (`PagesAccess::Unchanging`): its GPU address, what
/// forgets it, and what switches it between known and not ([`KnownSwitch`]). A buffer over the
/// view pinned at the address plus its offset is that range of it, at the guest's address. rt
/// runs `then` once it freed the import.
///
/// The switch forgets the block for now by taking its handle out of the device's known blocks
/// (`KnownBlocks::forget`) and keeping it, so a pin at an address in the import finds no block
/// and is made apart, and knows it again by putting that handle back (`KnownBlocks::know`), at the
/// same address: the import holds its range while it lives, which the view's import buffer, held
/// by whoever switches it, keeps it. The forget lets go of the kept handle too.
fn import_view(
    device: &<RtPlatform as Platform>::Device,
    first: HostPtr,
    length: u64,
    access: PagesAccess,
    then: Box<dyn FnOnce() + Send>,
) -> Option<ViewImport> {
    let sel = "newBufferWithBytesNoCopy:length:options:deallocator:";
    let imported = rt_platform::import_known(device, sel, first, length, access, then);
    let (block, _, at) = imported?;
    let (forget, switch) = known_view_controls(device, block, at);
    Some((at, forget, switch))
}

/// rt's zero-remap import of guest RAM runs `runs` (`length` bytes total) directly into a known
/// Shared copy block (`rt_platform::import_known_runs`).
fn import_view_runs(
    device: &<RtPlatform as Platform>::Device,
    runs: &[(HostPtr, u64)],
    length: u64,
    access: PagesAccess,
    then: Box<dyn FnOnce() + Send>,
) -> Option<ViewRunImport> {
    let sel = "newBufferWithBytesNoCopy:length:options:deallocator:";
    // SAFETY: `SurfaceView::new_scattered` holds `Lease` until `then` runs, keeping every run in
    // guest RAM mapped readable (and writable when `!access.read_only()`) for the import's life.
    let imported =
        unsafe { rt_platform::import_known_runs(device, sel, runs, length, access, then) };
    let (block, copy_ptr, at) = imported?;
    let (forget, switch) = known_view_controls(device, block, at);
    Some((at, copy_ptr, forget, switch))
}

/// Builds the `forget` closure and [`KnownSwitch`] for a known view import `block` at `at`.
fn known_view_controls(
    device: &<RtPlatform as Platform>::Device,
    block: rt_platform::RtBlock,
    at: u64,
) -> (Box<dyn FnOnce() + Send>, KnownSwitch) {
    let (known, id) = (device.known_blocks().clone(), block.id);
    drop(block);
    // The block's handle while it is forgotten for now, to know it again by.
    let parked = Arc::new(Mutex::new(None));
    let (blocks, held) = (known.clone(), Arc::clone(&parked));
    let forget: Box<dyn FnOnce() + Send> = Box::new(move || {
        drop(blocks.forget(id));
        drop(held.lock().take());
    });
    let switch: KnownSwitch = Arc::new(move |know| {
        let mut parked = parked.lock();
        match know {
            false => {
                if let Some(block) = known.forget(id) {
                    *parked = Some(block);
                }
                false
            }
            true => match parked.take() {
                Some(block) => known.know(block).is_some(),
                None => known.at(at, 1).is_some_and(|(block, _)| block.id == id),
            },
        }
    });
    (forget, switch)
}

/// rt's refusal of a shape's image in place for `why`, its rows `bytes_per_row` apart: kept for
/// the kind of memory `memory` where given, and at that pitch alone where the why is its
/// (`rt_platform::holds_at_its_pitch`).
fn in_place_refused(
    why: &'static str,
    memory: Option<&'static str>,
    bytes_per_row: u64,
) -> InPlaceRefused {
    InPlaceRefused {
        why,
        memory,
        bytes_per_row: rt_platform::holds_at_its_pitch(why).then_some(bytes_per_row),
    }
}

/// The files behind `map`'s ranges, registered while what this returns lives
/// (`reims_vgpu_vulkan::os::lease_guest_memory`): on Linux the platform makes its views of the
/// guest's pages of them, and the dma-bufs of those pages. A range without a file is not
/// registered, and a view of its pages is refused as a failed remap is. On macOS nothing is
/// registered, since Mach makes a view by remapping addresses. Every range is named to the room
/// the compile helpers run side by side in too (`reims_vgpu_vulkan::os::hold_guest_ram`), which
/// leaves the guest what of its RAM is not resident yet.
fn lease_guest_ram(map: &MemoryMap) -> Box<dyn Any + Send + Sync> {
    let held = reims_vgpu_vulkan::os::hold_guest_ram(
        (map.ranges().iter())
            .map(|range| (range.host_address.addr().to_u64(), range.physical_length)),
    );
    let ranges = map.ranges().iter().zip(map.files());
    let files = ranges.filter_map(|(range, file)| {
        let file = file.as_ref()?;
        Some(GuestRamFile {
            host: range.host_address.addr().to_u64(),
            guest: range.physical_address,
            length: range.physical_length,
            file: Arc::clone(&file.file),
            offset: file.offset,
        })
    });
    Box::new((reims_vgpu_vulkan::os::lease_guest_memory(files), held))
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
struct WindowsImportProbe {
    writes_pages: bool,
    dirty_pages: usize,
    sentinel_ok: bool,
    concurrent_lost_writes: u64,
    concurrent_writes: u64,
    import_failed: bool,
}

/// One-shot Windows startup probe determining whether `VK_EXT_external_memory_host`
/// (`import_host_memory`) writes to imported host pages (e.g. via non-atomic `*p = *p` page
/// probing in `MmProbeAndLockPages`). Cached process-wide once a device is probed; falls back
/// conservatively to `true` if allocation, device open, or import fails.
#[cfg(windows)]
fn probe_imports_write_pages(platform: &RtPlatform) -> bool {
    static PROBED: OnceLock<bool> = OnceLock::new();
    if let Some(&cached) = PROBED.get() {
        return cached;
    }
    let Some(device) = platform.system_default_device() else {
        return true;
    };
    let report = run_windows_import_probe(&device, false);
    drop(device);
    *PROBED.get_or_init(|| report.writes_pages)
}

/// The writer publishes a count after each sweep. The first sweep observed could have
/// started before the import, so require a second to cover every page during the call.
#[cfg(windows)]
fn import_saw_a_sweep(before: u64, after: u64, pages: u64) -> bool {
    after.wrapping_sub(before) >= 2 * pages
}

/// Executes the three-stage Windows host-memory import probe on `device`:
/// 1. `MEM_WRITE_WATCH` dirty-page tracking across an `import_host_memory` round (detects even a
///    same-value `*p = *p` kernel write-back in ~5 ms).
/// 2. Full 64 KiB non-zero sentinel verification after import + release.
/// 3. A CPU writer checks the first word of every page while the imports run. A failed
///    writer or a run with no full sweep inside an import is inconclusive, so keep the
///    protection. Skipped in production if stage 1/2 already proved `writes_pages == true` so VM
///    startup stays fast (~5 ms); always executed when `force_concurrent` is set or stage 1/2 is
///    clean.
#[cfg(windows)]
fn run_windows_import_probe(
    device: &<RtPlatform as Platform>::Device,
    force_concurrent: bool,
) -> WindowsImportProbe {
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    use parking_lot::{Condvar, Mutex};

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const MEM_WRITE_WATCH: u32 = 0x0020_0000;
    const PAGE_READWRITE: u32 = 0x04;
    const WRITE_WATCH_FLAG_RESET: u32 = 0x01;

    const PAGE_LEN: usize = 4096;
    const PAGES: usize = 16;
    const PROBE_LEN: usize = PAGE_LEN * PAGES;
    const CONCURRENT_ROUNDS: usize = 256;
    const RELEASE_WAIT: Duration = Duration::from_secs(5);

    let failed = || WindowsImportProbe {
        writes_pages: true,
        dirty_pages: 0,
        sentinel_ok: false,
        concurrent_lost_writes: 0,
        concurrent_writes: 0,
        import_failed: true,
    };

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            addr: *mut c_void,
            size: usize,
            alloc_type: u32,
            protect: u32,
        ) -> *mut c_void;
        fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
        fn ResetWriteWatch(base: *mut c_void, region_size: usize) -> u32;
        fn GetWriteWatch(
            flags: u32,
            base: *mut c_void,
            region_size: usize,
            addresses: *mut *mut c_void,
            count: *mut usize,
            granularity: *mut u32,
        ) -> u32;
    }

    struct ProbeMemory {
        ptr: NonNull<u8>,
    }

    impl Drop for ProbeMemory {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` was returned by `VirtualAlloc(..., MEM_RESERVE | MEM_COMMIT, ...)`.
            let _ = unsafe { VirtualFree(self.ptr.as_ptr().cast(), 0, MEM_RELEASE) };
        }
    }

    let wait_release = |done: &Arc<(Mutex<bool>, Condvar)>| -> bool {
        let mut finished = done.0.lock();
        if !*finished {
            let _ = done.1.wait_for(&mut finished, RELEASE_WAIT);
        }
        *finished
    };

    // SAFETY: allocates 64 KiB of private read-write memory with write-watch tracking.
    let raw = unsafe {
        VirtualAlloc(
            std::ptr::null_mut(),
            PROBE_LEN,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
        )
    };
    let Some(ptr) = NonNull::new(raw.cast::<u8>()) else {
        log::info!(
            "Windows host-memory import probe: VirtualAlloc(MEM_WRITE_WATCH) failed ({}); \
             assuming imports_write_pages=true",
            std::io::Error::last_os_error()
        );
        return failed();
    };
    let mem = ProbeMemory { ptr };

    // Stage 1 & 2: fill deterministic non-zero sentinels, reset write-watch, import once, drop,
    // wait for release, then query write-watch and verify all bytes.
    // SAFETY: `mem.ptr` owns `PROBE_LEN` writable bytes and no other thread touches them yet.
    let slice = unsafe { std::slice::from_raw_parts_mut(mem.ptr.as_ptr(), PROBE_LEN) };
    for (idx, byte) in slice.iter_mut().enumerate() {
        *byte = ((idx ^ 0xA5) & 0xFF) as u8;
    }
    // SAFETY: valid `MEM_WRITE_WATCH` allocation base and exact byte size.
    let reset_status = unsafe { ResetWriteWatch(mem.ptr.as_ptr().cast(), PROBE_LEN) };
    if reset_status != 0 {
        log::info!(
            "Windows host-memory import probe: ResetWriteWatch failed ({reset_status}); \
             assuming imports_write_pages=true"
        );
        return failed();
    }

    let released = Arc::new((Mutex::new(false), Condvar::new()));
    let signal = Arc::clone(&released);
    let release_cb: Box<dyn FnOnce() + Send> = Box::new(move || {
        *signal.0.lock() = true;
        signal.1.notify_all();
    });
    // SAFETY: `mem.ptr` is 64 KiB-aligned, mapped read-write for `PROBE_LEN`, and kept mapped
    // until `release_cb` fires (or leaked on timeout).
    let imported = unsafe {
        device
            .rt()
            .import_host_memory(mem.ptr, PROBE_LEN as u64, Some(release_cb))
    };
    let Ok((block, _memory_type)) = imported else {
        log::info!(
            "Windows host-memory import probe: import_host_memory unavailable; \
             assuming imports_write_pages=true"
        );
        return failed();
    };
    drop(block);
    if !wait_release(&released) {
        log::warn!(
            "Windows host-memory import probe: timed out waiting for import release; \
             assuming imports_write_pages=true"
        );
        std::mem::forget(mem);
        return failed();
    }

    let mut dirty_addrs = [std::ptr::null_mut::<c_void>(); PAGES * 2];
    let mut dirty_count = dirty_addrs.len();
    let mut granularity = 0u32;
    // SAFETY: valid `MEM_WRITE_WATCH` region and live output buffers.
    let watch_status = unsafe {
        GetWriteWatch(
            WRITE_WATCH_FLAG_RESET,
            mem.ptr.as_ptr().cast(),
            PROBE_LEN,
            dirty_addrs.as_mut_ptr(),
            &mut dirty_count,
            &mut granularity,
        )
    };
    if watch_status != 0 {
        log::info!(
            "Windows host-memory import probe: GetWriteWatch failed ({watch_status}); \
             assuming imports_write_pages=true"
        );
        return failed();
    }

    // SAFETY: `mem.ptr` is still exclusively owned after `release_cb` completed.
    let sentinel_ok = unsafe { std::slice::from_raw_parts(mem.ptr.as_ptr(), PROBE_LEN) }
        .iter()
        .enumerate()
        .all(|(idx, &byte)| byte == ((idx ^ 0xA5) & 0xFF) as u8);

    if (!sentinel_ok || dirty_count > 0) && !force_concurrent {
        let report = WindowsImportProbe {
            writes_pages: true,
            dirty_pages: dirty_count,
            sentinel_ok,
            concurrent_lost_writes: 0,
            concurrent_writes: 0,
            import_failed: false,
        };
        log::info!(
            "Windows host-memory import probe: dirty_pages={}/{PAGES}, sentinel_ok={} \
             (write-watch proved kernel page-write) -> imports_write_pages=true",
            report.dirty_pages,
            report.sentinel_ok
        );
        return report;
    }

    // Stage 3: concurrent byte-0 writer check across `CONCURRENT_ROUNDS` back-to-back imports.
    // Keep the expected values across iterations to detect a stale write-back.
    let stop = Arc::new(AtomicBool::new(false));
    let lost_writes = Arc::new(AtomicU64::new(0));
    let total_writes = Arc::new(AtomicU64::new(0));
    let base_addr = mem.ptr.as_ptr() as usize;
    let mut all_released = true;
    let writer_stop = Arc::clone(&stop);
    let writer_lost = Arc::clone(&lost_writes);
    let writer_total = Arc::clone(&total_writes);
    let writer =
        crate::singleton::spawn_off_wake_path("reims-vgpu.import-probe".to_owned(), move || {
            let mut expected = [0u64; PAGES];
            for (page, slot) in expected.iter_mut().enumerate() {
                let init = (page as u64).wrapping_add(1);
                let word_ptr = (base_addr + page * PAGE_LEN) as *const AtomicU64;
                // SAFETY: `base_addr + page * PAGE_LEN` is 4 KiB-aligned inside `mem`.
                unsafe { (&*word_ptr).store(init, Ordering::Relaxed) };
                *slot = init;
            }
            let mut writes: u64 = 0;
            while !writer_stop.load(Ordering::Relaxed) {
                for (page, slot) in expected.iter_mut().enumerate() {
                    let word_ptr = (base_addr + page * PAGE_LEN) as *const AtomicU64;
                    // SAFETY: `base_addr + page * PAGE_LEN` is 4 KiB-aligned inside `mem`,
                    // kept live until after this thread is joined.
                    let word = unsafe { &*word_ptr };
                    let observed = word.load(Ordering::Relaxed);
                    if observed != *slot {
                        writer_lost.fetch_add(1, Ordering::Relaxed);
                    }
                    let next = slot.wrapping_add(1);
                    word.store(next, Ordering::Relaxed);
                    *slot = next;
                    writes = writes.wrapping_add(1);
                }
                writer_total.store(writes, Ordering::Release);
            }
            for (page, &slot) in expected.iter().enumerate() {
                let word_ptr = (base_addr + page * PAGE_LEN) as *const AtomicU64;
                // SAFETY: `mem` is still live until after this thread joins.
                let observed = unsafe { (&*word_ptr).load(Ordering::Relaxed) };
                if observed != slot {
                    writer_lost.fetch_add(1, Ordering::Relaxed);
                }
            }
        });
    let mut sampled = false;
    let mut import_failed = false;
    if let Ok(handle) = writer {
        for _ in 0..CONCURRENT_ROUNDS {
            let done = Arc::new((Mutex::new(false), Condvar::new()));
            let signal = Arc::clone(&done);
            let cb: Box<dyn FnOnce() + Send> = Box::new(move || {
                *signal.0.lock() = true;
                signal.1.notify_all();
            });
            let before = total_writes.load(Ordering::Acquire);
            // SAFETY: `mem.ptr` stays live until after `done` fires (or `mem` is forgotten).
            let res = unsafe {
                device
                    .rt()
                    .import_host_memory(mem.ptr, PROBE_LEN as u64, Some(cb))
            };
            let after = total_writes.load(Ordering::Acquire);
            sampled |= import_saw_a_sweep(before, after, PAGES as u64);
            match res {
                Ok((blk, _)) => {
                    drop(blk);
                    if !wait_release(&done) {
                        all_released = false;
                        break;
                    }
                }
                Err(_) => {
                    import_failed = true;
                    break;
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        // Join even after an import failure. The worker still has a pointer into mem.
        import_failed |= handle.join().is_err() || !sampled;
    } else {
        import_failed = true;
    }

    if !all_released {
        std::mem::forget(mem);
        log::warn!(
            "Windows host-memory import probe: concurrent round timed out waiting for release; \
             assuming imports_write_pages=true"
        );
        return failed();
    }

    let lost = lost_writes.load(Ordering::Relaxed);
    let writes = total_writes.load(Ordering::Relaxed);
    let report = WindowsImportProbe {
        writes_pages: import_failed || !sentinel_ok || dirty_count > 0 || lost > 0,
        dirty_pages: dirty_count,
        sentinel_ok,
        concurrent_lost_writes: lost,
        concurrent_writes: writes,
        import_failed,
    };
    log::info!(
        "Windows host-memory import probe: dirty_pages={}/{PAGES}, sentinel_ok={}, \
         concurrent_lost_writes={} across {} writes / {CONCURRENT_ROUNDS} rounds, \
         import_failed={} -> imports_write_pages={}",
        report.dirty_pages,
        report.sentinel_ok,
        report.concurrent_lost_writes,
        report.concurrent_writes,
        report.import_failed,
        report.writes_pages
    );
    report
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_sweep_during_import_counts_as_concurrent() {
        assert!(!import_saw_a_sweep(0, 0, 16));
        assert!(!import_saw_a_sweep(640, 640, 16));
        assert!(!import_saw_a_sweep(640, 656, 16));
        assert!(import_saw_a_sweep(640, 672, 16));
        assert!(import_saw_a_sweep(u64::MAX - 15, 16, 16));
    }

    /// Runs the empirical Windows host-memory import probe against the live Vulkan device (when
    /// present) and verifies conservative fallback on devices lacking `VK_EXT_external_memory_host`
    /// as well as consistent caching across repeated calls.
    #[test]
    fn windows_import_probe_completes_and_caches() {
        let platform = RtPlatform::process();
        let Some(device) = platform.system_default_device() else {
            // Headless / CI hosts without a Vulkan GPU must conservatively assume page writes.
            assert!(platform.imports_write_pages());
            return;
        };
        let report = run_windows_import_probe(&device, true);
        eprintln!("windows_import_probe report: {report:?}");
        if report.import_failed {
            // GPUs lacking `VK_EXT_external_memory_host` must fall back conservatively to true.
            assert!(
                report.writes_pages,
                "failed import probe must fall back conservatively to imports_write_pages=true"
            );
        } else {
            assert!(report.sentinel_ok, "sentinel bytes corrupted");
            assert!(report.concurrent_writes > 0);
        }
        drop(device);
        let first = platform.imports_write_pages();
        let second = platform.imports_write_pages();
        assert_eq!(first, second, "probe result must be cached consistently");
        // The two independent probes can see different scheduling or a transient failure.
        // A write-watch hit is still conclusive even when the forced writer could not run.
        if report.dirty_pages > 0 || !report.import_failed {
            assert_eq!(first, report.writes_pages);
        }
        let _ = platform.let_go_of_devices(std::time::Duration::from_secs(5));
    }
}
