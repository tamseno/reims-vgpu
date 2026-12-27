//! `reims-win-bt-bridge`: Windows USB-to-H4 Bluetooth HCI bridge for Reims vGPU.
//!
//! Auto-discovers any standard USB Bluetooth adapter on the host (Intel, Realtek, Broadcom,
//! MediaTek, Qualcomm/Atheros, CSR, Apple, or any USB Class `0xE0/0x01/0x01` adapter; `--vid`/
//! `--pid` override supported) via `libusb-1.0` (preferring the non-destructive UsbDk backend so
//! Windows automatically regains Bluetooth when this daemon stops, with WinUSB fallback) and
//! serves the `reims-vgpu` H4 guest protocol over loopback TCP (`127.0.0.1:41955`).

use std::collections::HashMap;
use std::ffi::{CStr, OsStr, c_char, c_int, c_uchar, c_uint, c_void};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_LISTEN: &str = "127.0.0.1:41955";

/// Known USB Bluetooth silicon/OEM Vendor IDs (matching Linux `btusb` major vendors):
/// Intel (`0x8087`), MediaTek (`0x0E8D`), IMC/AzureWave (`0x13D3`), Realtek (`0x0BDA`),
/// Broadcom (`0x0A5C`), Qualcomm/Atheros (`0x0CF3`), Foxconn (`0x0489`), Lite-On (`0x04CA`),
/// CSR (`0x0A12`), Apple (`0x05AC`).
const KNOWN_BT_VIDS: [u16; 10] = [
    0x8087, 0x0E8D, 0x13D3, 0x0BDA, 0x0A5C, 0x0CF3, 0x0489, 0x04CA, 0x0A12, 0x05AC,
];

/// MediaTek USB Vendor IDs (including IMC/AzureWave MediaTek OEM modules) whose firmware
/// advertises broken Enhanced Setup/Accept Synchronous Connection (`0x043D`/`0x043E`).
fn is_mediatek_bt_vid(vid: u16) -> bool {
    matches!(vid, 0x0E8D | 0x13D3)
}

fn is_known_bt_vid(vid: u16) -> bool {
    KNOWN_BT_VIDS.contains(&vid)
}

fn is_bt_hci_class(class: u8, sub_class: u8, protocol: u8) -> bool {
    class == 0xE0 && sub_class == 0x01 && protocol == 0x01
}

fn is_vendor_bt_class(class: u8, sub_class: u8, protocol: u8) -> bool {
    class == 0xFF && sub_class == 0x01 && protocol == 0x01
}

const H4_COMMAND: u8 = 0x01;
const H4_ACL: u8 = 0x02;
const H4_SCO: u8 = 0x03;
const H4_EVENT: u8 = 0x04;

const OPCODE_SHUTDOWN: u16 = 0xFFFD;
const SHUTDOWN_MAGIC: &[u8; 8] = b"REIMSSTP";
const SHUTDOWN_ACK: &[u8] = b"OK\n";
const SHUTDOWN_DONE: &[u8] = b"DONE\n";

const OPCODE_HELLO: u16 = 0xFFFE;
const OPCODE_RESET: u16 = 0x0C03;
const OPCODE_READ_SUPPORTED_CMDS: u16 = 0x1002;
const OPCODE_READ_LOCAL_FEATURES: u16 = 0x1003;
const OPCODE_READ_EXT_FEATURES: u16 = 0x1004;
const OPCODE_READ_BD_ADDR: u16 = 0x1009;
const OPCODE_LE_SET_EVENT_MASK: u16 = 0x2001;
const OPCODE_LE_READ_LOCAL_FEATURES: u16 = 0x2003;
const OPCODE_LE_SET_RANDOM_ADDRESS: u16 = 0x2005;
const OPCODE_LE_SET_ADV_SET_RANDOM_ADDR: u16 = 0x2035;
const OPCODE_LE_SET_EXT_ADV_PARAMS: u16 = 0x2036;
const OPCODE_LE_SET_EXT_ADV_ENABLE: u16 = 0x2039;
const OPCODE_LE_READ_NUM_ADV_SETS: u16 = 0x203B;
const OPCODE_LE_REMOVE_ADV_SET: u16 = 0x203C;
const OPCODE_LE_CLEAR_ADV_SETS: u16 = 0x203D;
const OPCODE_LE_SET_EXT_SCAN_PARAMS: u16 = 0x2041;
const OPCODE_LE_SET_EXT_SCAN_ENABLE: u16 = 0x2042;

const EVT_COMMAND_COMPLETE: u8 = 0x0E;
const EVT_LE_META: u8 = 0x3E;
const SUBEVT_LE_ADV_SET_TERMINATED: u8 = 0x12;
const HELLO_SETS_FORM: u8 = 2;

/// The 12 HCI opcodes required for LE Extended Advertising / Extended Scan / Extended Create
/// (matching `reims-vgpu-bt-arbiter/src/claims.rs::EXTENDED`).
const EXTENDED_OPCODES: [u16; 12] = [
    0x2035, 0x2036, 0x2037, 0x2038, 0x2039, 0x203A, 0x203B, 0x203C, 0x203D, 0x2041, 0x2042, 0x2043,
];

/// LE Meta subevents macOS 26 expects when `bt_pcie_srs=1` (`uses_sets`) is active, even though
/// macOS's `LE Set Event Mask` (`0x2001`) only sets Bluetooth 4.0 bits 0..4 (`0x1F`):
/// - bit 12: LE Extended Advertising Report (subevent 0x0D)
/// - bit 16: LE Scan Timeout (subevent 0x11)
/// - bit 17: LE Advertising Set Terminated (subevent 0x12)
/// - bit 18: LE Scan Request Received (subevent 0x13)
const EXTENDED_LE_EVENTS: u64 = (1 << 12) | (1 << 16) | (1 << 17) | (1 << 18);

/// Maximum advertising sets allowed by Bluetooth Core Spec Vol 4 Part E 7.8.58.
const MAX_ADV_SETS: u8 = 0xF0;

/// Probe payload for `LE Set Extended Scan Parameters` (`0x2041`) on LE 1M passive scan
/// (matching `reims-vgpu-bt-arbiter/src/init.rs::SCAN_1M`).
const PROBE_SCAN_1M: [u8; 11] = [
    0x41, 0x20, 0x08, // opcode 0x2041, param_len 8
    0x00, // Own_Address_Type: Public
    0x00, // Scanning_Filter_Policy: Basic unfiltered
    0x01, // Scanning_PHYs: LE 1M
    0x00, // Scan_Type: Passive
    0x60, 0x00, // Scan_Interval: 60 ms
    0x30, 0x00, // Scan_Window: 30 ms
];

const LIBUSB_OPTION_USE_USBDK: c_int = 1;
const LIBUSB_ERROR_TIMEOUT: c_int = -7;
const LIBUSB_ERROR_OTHER: c_int = -99;

/// Windows PnP instance-ID prefix of a wedged UsbDk redirector PDO (`USBDK*`) left
/// behind when an earlier bridge process is force-killed or crashes while holding the USB adapter.
const USBDK_WEDGED_PATTERN: &str = r"USB\VID_2B23&PID_CAFE*";

static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static LISTEN_ADDR: OnceLock<SocketAddr> = OnceLock::new();

// --- Win32 kernel32 dynamic loading & console Ctrl handler --------------------------------------

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *mut c_void;
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

fn wake_listener(addr: SocketAddr) {
    let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(100));
}

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> i32 {
    SHUTDOWN.store(true, Ordering::SeqCst);
    // Wake the accepting listener by connecting briefly.
    if let Some(&addr) = LISTEN_ADDR.get() {
        wake_listener(addr);
    } else if let Ok(addr) = std::env::var("REIMS_VGPU_BT_BRIDGE")
        .unwrap_or_else(|_| DEFAULT_LISTEN.to_owned())
        .parse::<SocketAddr>()
    {
        wake_listener(addr);
    }
    1
}

// --- libusb-1.0 FFI structs (matching C:\msys64\clang64\include\libusb-1.0\libusb.h) ------------

#[repr(C)]
struct LibusbContext {
    _unused: [u8; 0],
}
#[repr(C)]
struct LibusbDevice {
    _unused: [u8; 0],
}
#[repr(C)]
struct LibusbDeviceHandle {
    _unused: [u8; 0],
}

#[repr(C)]
struct LibusbInitOption {
    option: c_int,
    value: usize, // union { int ival; void* log_cbval; }
}

#[repr(C)]
struct LibusbDeviceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    bcd_usb: u16,
    b_device_class: u8,
    b_device_sub_class: u8,
    b_device_protocol: u8,
    b_max_packet_size0: u8,
    id_vendor: u16,
    id_product: u16,
    bcd_device: u16,
    i_manufacturer: u8,
    i_product: u8,
    i_serial_number: u8,
    b_num_configurations: u8,
}

#[repr(C)]
struct LibusbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *const c_uchar,
    extra_length: c_int,
}

#[repr(C)]
struct LibusbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *const LibusbEndpointDescriptor,
    extra: *const c_uchar,
    extra_length: c_int,
}

#[repr(C)]
struct LibusbInterface {
    altsetting: *const LibusbInterfaceDescriptor,
    num_altsetting: c_int,
}

#[repr(C)]
struct LibusbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *const LibusbInterface,
    extra: *const c_uchar,
    extra_length: c_int,
}

#[allow(dead_code)]
struct LibusbApi {
    init: unsafe extern "system" fn(*mut *mut LibusbContext) -> c_int,
    set_option: Option<unsafe extern "C" fn(*mut LibusbContext, c_int, ...) -> c_int>,
    init_context: Option<
        unsafe extern "system" fn(*mut *mut LibusbContext, *const LibusbInitOption, c_int) -> c_int,
    >,
    exit: unsafe extern "system" fn(*mut LibusbContext),
    error_name: unsafe extern "system" fn(c_int) -> *const c_char,
    get_device_list:
        unsafe extern "system" fn(*mut LibusbContext, *mut *mut *mut LibusbDevice) -> isize,
    free_device_list: unsafe extern "system" fn(*mut *mut LibusbDevice, c_int),
    get_device_descriptor:
        unsafe extern "system" fn(*mut LibusbDevice, *mut LibusbDeviceDescriptor) -> c_int,
    get_active_config_descriptor:
        unsafe extern "system" fn(*mut LibusbDevice, *mut *mut LibusbConfigDescriptor) -> c_int,
    free_config_descriptor: unsafe extern "system" fn(*mut LibusbConfigDescriptor),
    open: unsafe extern "system" fn(*mut LibusbDevice, *mut *mut LibusbDeviceHandle) -> c_int,
    close: unsafe extern "system" fn(*mut LibusbDeviceHandle),
    claim_interface: unsafe extern "system" fn(*mut LibusbDeviceHandle, c_int) -> c_int,
    release_interface: unsafe extern "system" fn(*mut LibusbDeviceHandle, c_int) -> c_int,
    control_transfer: unsafe extern "system" fn(
        *mut LibusbDeviceHandle,
        u8,
        u8,
        u16,
        u16,
        *mut c_uchar,
        u16,
        c_uint,
    ) -> c_int,
    bulk_transfer: unsafe extern "system" fn(
        *mut LibusbDeviceHandle,
        u8,
        *mut c_uchar,
        c_int,
        *mut c_int,
        c_uint,
    ) -> c_int,
    interrupt_transfer: unsafe extern "system" fn(
        *mut LibusbDeviceHandle,
        u8,
        *mut c_uchar,
        c_int,
        *mut c_int,
        c_uint,
    ) -> c_int,
}

unsafe impl Send for LibusbApi {}
unsafe impl Sync for LibusbApi {}

impl LibusbApi {
    fn load() -> Result<Self, String> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join("libusb-1.0.dll"));
            candidates.push(dir.join("qemu").join("bin").join("libusb-1.0.dll"));
            if let Some(root) = dir.parent() {
                candidates.push(root.join("qemu").join("bin").join("libusb-1.0.dll"));
            }
        }
        candidates.push(PathBuf::from(r"C:\msys64\clang64\bin\libusb-1.0.dll"));
        candidates.push(PathBuf::from("libusb-1.0.dll"));

        let mut module = null_mut();
        for cand in &candidates {
            let wide: Vec<u16> = OsStr::new(cand).encode_wide().chain([0]).collect();
            let h = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !h.is_null() {
                eprintln!("[bt-bridge] loaded {}", cand.display());
                module = h;
                break;
            }
        }
        if module.is_null() {
            return Err(
                "failed to load libusb-1.0.dll (place beside exe or install MSYS2 CLANG64 libusb)"
                    .into(),
            );
        }

        let sym = |name: &CStr| -> Result<*mut c_void, String> {
            let p = unsafe { GetProcAddress(module, name.as_ptr()) };
            if p.is_null() {
                Err(format!("missing symbol {:?}", name))
            } else {
                Ok(p)
            }
        };
        let opt_sym = |name: &CStr| -> Option<*mut c_void> {
            let p = unsafe { GetProcAddress(module, name.as_ptr()) };
            (!p.is_null()).then_some(p)
        };

        #[allow(clippy::missing_transmute_annotations)]
        unsafe {
            Ok(Self {
                init: std::mem::transmute(sym(c"libusb_init")?),
                set_option: opt_sym(c"libusb_set_option").map(|p| std::mem::transmute(p)),
                init_context: opt_sym(c"libusb_init_context").map(|p| std::mem::transmute(p)),
                exit: std::mem::transmute(sym(c"libusb_exit")?),
                error_name: std::mem::transmute(sym(c"libusb_error_name")?),
                get_device_list: std::mem::transmute(sym(c"libusb_get_device_list")?),
                free_device_list: std::mem::transmute(sym(c"libusb_free_device_list")?),
                get_device_descriptor: std::mem::transmute(sym(c"libusb_get_device_descriptor")?),
                get_active_config_descriptor: std::mem::transmute(sym(
                    c"libusb_get_active_config_descriptor",
                )?),
                free_config_descriptor: std::mem::transmute(sym(c"libusb_free_config_descriptor")?),
                open: std::mem::transmute(sym(c"libusb_open")?),
                close: std::mem::transmute(sym(c"libusb_close")?),
                claim_interface: std::mem::transmute(sym(c"libusb_claim_interface")?),
                release_interface: std::mem::transmute(sym(c"libusb_release_interface")?),
                control_transfer: std::mem::transmute(sym(c"libusb_control_transfer")?),
                bulk_transfer: std::mem::transmute(sym(c"libusb_bulk_transfer")?),
                interrupt_transfer: std::mem::transmute(sym(c"libusb_interrupt_transfer")?),
            })
        }
    }

    fn err_str(&self, code: c_int) -> String {
        let p = unsafe { (self.error_name)(code) };
        if p.is_null() {
            format!("LIBUSB_ERROR({code})")
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }
}

// --- USB Bluetooth adapter handle ---------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Endpoints {
    iface: c_int,
    evt_in: u8,
    acl_in: u8,
    acl_out: u8,
}

struct UsbBt {
    api: Arc<LibusbApi>,
    ctx: *mut LibusbContext,
    handle: *mut LibusbDeviceHandle,
    eps: Endpoints,
    vid: u16,
    pid: u16,
    backend: &'static str,
}

// SAFETY: libusb_device_handle supports concurrent synchronous transfers on distinct endpoints.
unsafe impl Send for UsbBt {}
unsafe impl Sync for UsbBt {}

impl Drop for UsbBt {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.api.release_interface)(self.handle, self.eps.iface);
            (self.api.close)(self.handle);
            (self.api.exit)(self.ctx);
        }
        eprintln!(
            "[bt-bridge] released USB {:04X}:{:04X} ({})",
            self.vid, self.pid, self.backend
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenError {
    message: String,
    usbdk_wedged: bool,
}

impl OpenError {
    fn plain(message: String) -> Self {
        Self {
            message,
            usbdk_wedged: false,
        }
    }
}

fn format_open_hint(err: &OpenError) -> String {
    if err.usbdk_wedged {
        format!(
            "[bt-bridge] hint: UsbDk redirector appears wedged (stale {pat} / USBDK* device, typically left behind after an earlier force-kill/crash).\n\
             [bt-bridge] hint: Run scripts\\windows\\recover-bluetooth.cmd as Administrator, or run in an elevated PowerShell:\n\
             [bt-bridge] hint:   Get-PnpDevice | Where-Object {{ $_.InstanceId -like '{pat}' -and $_.Present }} | ForEach-Object {{ pnputil /restart-device $_.InstanceId }}\n\
             [bt-bridge] hint:   (fallback: pnputil /remove-device <InstanceId>, then: net stop UsbDk && net start UsbDk && pnputil /scan-devices)\n\
             [bt-bridge] hint: Then restart your VM (stop-vm.cmd -> start-vm.cmd).",
            pat = USBDK_WEDGED_PATTERN,
        )
    } else {
        "[bt-bridge] hint: install UsbDk (recommended) or WinUSB for the Bluetooth adapter"
            .to_owned()
    }
}

impl UsbBt {
    fn open(
        api: Arc<LibusbApi>,
        target_vid: Option<u16>,
        target_pid: Option<u16>,
    ) -> Result<Self, OpenError> {
        // 1. Prefer UsbDk (non-destructive filter driver: Windows keeps MediaTek driver and regains
        //    Bluetooth automatically when this bridge exits).
        //    NOTE: In libusb 1.0.30, `libusb_init_context(..., LIBUSB_OPTION_USE_USBDK)` fails on
        //    the very first context because `windows_set_option` checks `usbdk_available` before
        //    `windows_init()` has loaded `UsbDkHelper.dll`. Calling `libusb_init` first initializes
        //    the Windows backend and detects UsbDk, then `libusb_set_option(ctx, USE_USBDK)`
        //    switches that context to UsbDk cleanly!
        let mut tried_usbdk = false;
        let mut usbdk_wedged_msg: Option<String> = None;

        if let Some(set_opt) = api.set_option {
            let mut ctx = null_mut();
            let rc = unsafe { (api.init)(&mut ctx) };
            if rc == 0 && !ctx.is_null() {
                let opt_rc = unsafe { set_opt(ctx, LIBUSB_OPTION_USE_USBDK) };
                if opt_rc == 0 {
                    tried_usbdk = true;
                    match Self::find_and_open(Arc::clone(&api), ctx, target_vid, target_pid, "UsbDk")
                    {
                        Ok(bt) => return Ok(bt),
                        Err(e) => {
                            eprintln!(
                                "[bt-bridge] UsbDk open failed: {}; trying WinUSB fallback...",
                                e.message
                            );
                            if e.usbdk_wedged {
                                usbdk_wedged_msg = Some(e.message);
                            }
                        }
                    }
                } else {
                    eprintln!(
                        "[bt-bridge] libusb_set_option(USE_USBDK) returned {}; trying fallback...",
                        api.err_str(opt_rc)
                    );
                }
                unsafe { (api.exit)(ctx) };
            }
        }
        if !tried_usbdk && let Some(init_ctx) = api.init_context {
            let mut ctx = null_mut();
            let opt = LibusbInitOption {
                option: LIBUSB_OPTION_USE_USBDK,
                value: 0,
            };
            let rc = unsafe { init_ctx(&mut ctx, &opt, 1) };
            if rc == 0 && !ctx.is_null() {
                match Self::find_and_open(Arc::clone(&api), ctx, target_vid, target_pid, "UsbDk") {
                    Ok(bt) => return Ok(bt),
                    Err(e) => {
                        eprintln!(
                            "[bt-bridge] UsbDk open failed: {}; trying WinUSB fallback...",
                            e.message
                        );
                        if e.usbdk_wedged {
                            usbdk_wedged_msg = Some(e.message);
                        }
                        unsafe { (api.exit)(ctx) };
                    }
                }
            }
        }
        // 2. Fallback to standard Windows WinUSB backend.
        let mut ctx = null_mut();
        let rc = unsafe { (api.init)(&mut ctx) };
        if rc != 0 || ctx.is_null() {
            return Err(OpenError::plain(format!(
                "libusb_init failed: {}",
                api.err_str(rc)
            )));
        }
        match Self::find_and_open(Arc::clone(&api), ctx, target_vid, target_pid, "WinUSB") {
            Ok(bt) => Ok(bt),
            Err(e) => {
                unsafe { (api.exit)(ctx) };
                if let Some(usbdk_msg) = usbdk_wedged_msg {
                    Err(OpenError {
                        message: format!("{usbdk_msg} (WinUSB fallback: {})", e.message),
                        usbdk_wedged: true,
                    })
                } else {
                    Err(e)
                }
            }
        }
    }

    fn find_and_open(
        api: Arc<LibusbApi>,
        ctx: *mut LibusbContext,
        target_vid: Option<u16>,
        target_pid: Option<u16>,
        backend: &'static str,
    ) -> Result<Self, OpenError> {
        let mut list: *mut *mut LibusbDevice = null_mut();
        let count = unsafe { (api.get_device_list)(ctx, &mut list) };
        if count < 0 || list.is_null() {
            return Err(OpenError::plain(format!(
                "libusb_get_device_list failed: {}",
                api.err_str(count as c_int)
            )));
        }
        let mut best: Option<(u8, *mut LibusbDevice, u16, u16, Endpoints)> = None;

        for i in 0..(count as usize) {
            let dev = unsafe { *list.add(i) };
            if dev.is_null() {
                continue;
            }
            let mut desc: LibusbDeviceDescriptor = unsafe { std::mem::zeroed() };
            if unsafe { (api.get_device_descriptor)(dev, &mut desc) } != 0 {
                continue;
            }
            let explicit_match = match (target_vid, target_pid) {
                (Some(v), Some(p)) => desc.id_vendor == v && desc.id_product == p,
                (Some(v), None) => desc.id_vendor == v,
                (None, Some(p)) => desc.id_product == p,
                (None, None) => false,
            };
            if (target_vid.is_some() || target_pid.is_some()) && !explicit_match {
                continue;
            }
            let dev_class = (
                desc.b_device_class,
                desc.b_device_sub_class,
                desc.b_device_protocol,
            );
            if let Some((rank, eps)) = discover_bt_endpoints(
                &api,
                dev,
                desc.id_vendor,
                dev_class,
                explicit_match,
            ) {
                let better = best.is_none_or(|(best_rank, ..)| rank < best_rank);
                if better {
                    best = Some((rank, dev, desc.id_vendor, desc.id_product, eps));
                    if rank == 0 {
                        break;
                    }
                }
            }
        }

        let Some((_, dev, vid, pid, eps)) = best else {
            unsafe { (api.free_device_list)(list, 1) };
            let target = match (target_vid, target_pid) {
                (Some(v), Some(p)) => format!("{v:04X}:{p:04X}"),
                (Some(v), None) => format!("{v:04X}:*"),
                (None, Some(p)) => format!("*:{p:04X}"),
                (None, None) => "auto".to_owned(),
            };
            return Err(OpenError::plain(format!(
                "no Bluetooth USB device found (target {target}) on {backend}"
            )));
        };

        let mut handle = null_mut();
        let rc = unsafe { (api.open)(dev, &mut handle) };
        unsafe { (api.free_device_list)(list, 1) };
        if rc != 0 || handle.is_null() {
            return Err(OpenError {
                message: format!(
                    "libusb_open({vid:04X}:{pid:04X}) failed on {backend}: {}",
                    api.err_str(rc)
                ),
                usbdk_wedged: backend == "UsbDk" && rc == LIBUSB_ERROR_OTHER,
            });
        }

        let claim_rc = unsafe { (api.claim_interface)(handle, eps.iface) };
        if claim_rc != 0 {
            unsafe { (api.close)(handle) };
            return Err(OpenError {
                message: format!(
                    "libusb_claim_interface(iface={}) failed on {backend}: {}",
                    eps.iface,
                    api.err_str(claim_rc)
                ),
                usbdk_wedged: backend == "UsbDk" && claim_rc == LIBUSB_ERROR_OTHER,
            });
        }

        eprintln!(
            "[bt-bridge] opened {:04X}:{:04X} via {backend} (iface={}, evt=0x{:02X}, acl_in=0x{:02X}, acl_out=0x{:02X})",
            vid, pid, eps.iface, eps.evt_in, eps.acl_in, eps.acl_out
        );
        Ok(Self {
            api,
            ctx,
            handle,
            eps,
            vid,
            pid,
            backend,
        })
    }

    fn send_hci_command(&self, cmd: &[u8]) -> Result<(), String> {
        let mut buf = cmd.to_vec();
        let rc = unsafe {
            (self.api.control_transfer)(
                self.handle,
                0x20, // Host-to-device | Class | Device
                0x00,
                0x0000,
                self.eps.iface as u16,
                buf.as_mut_ptr(),
                buf.len() as u16,
                2000,
            )
        };
        if rc < 0 {
            Err(format!("HCI cmd control_transfer failed: {}", self.api.err_str(rc)))
        } else {
            Ok(())
        }
    }

    fn send_acl(&self, acl: &[u8]) -> Result<(), String> {
        let mut buf = acl.to_vec();
        let mut xfer = 0;
        let rc = unsafe {
            (self.api.bulk_transfer)(
                self.handle,
                self.eps.acl_out,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut xfer,
                2000,
            )
        };
        if rc < 0 {
            Err(format!("ACL bulk_transfer OUT failed: {}", self.api.err_str(rc)))
        } else {
            Ok(())
        }
    }

    fn read_event_chunk(&self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, c_int> {
        let mut xfer = 0;
        let rc = unsafe {
            (self.api.interrupt_transfer)(
                self.handle,
                self.eps.evt_in,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut xfer,
                timeout_ms,
            )
        };
        if rc == 0 || rc == LIBUSB_ERROR_TIMEOUT {
            Ok(xfer.max(0) as usize)
        } else {
            Err(rc)
        }
    }

    fn read_acl_chunk(&self, buf: &mut [u8], timeout_ms: u32) -> Result<usize, c_int> {
        let mut xfer = 0;
        let rc = unsafe {
            (self.api.bulk_transfer)(
                self.handle,
                self.eps.acl_in,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut xfer,
                timeout_ms,
            )
        };
        if rc == 0 || rc == LIBUSB_ERROR_TIMEOUT {
            Ok(xfer.max(0) as usize)
        } else {
            Err(rc)
        }
    }

    /// Resets the HCI controller and reads its real BD_ADDR (returned MSB-first `aa:bb:cc:dd:ee:ff`).
    fn init_and_read_bd_addr(&self) -> Result<[u8; 6], String> {
        // Drain any stale events left in the interrupt pipe.
        let mut drain = [0u8; 260];
        for _ in 0..8 {
            match self.read_event_chunk(&mut drain, 40) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }

        // 1. HCI_Reset (0x0C03)
        self.send_hci_command(&[0x03, 0x0C, 0x00])?;
        let reset_rsp = self.wait_cmd_complete(OPCODE_RESET, Duration::from_secs(3))?;
        if reset_rsp.first().copied() != Some(0) {
            return Err(format!("HCI_Reset failed with status {:?}", reset_rsp.first()));
        }

        // 2. HCI_Read_BD_ADDR (0x1009)
        self.send_hci_command(&[0x09, 0x10, 0x00])?;
        let addr_rsp = self.wait_cmd_complete(OPCODE_READ_BD_ADDR, Duration::from_secs(2))?;
        if addr_rsp.len() < 7 || addr_rsp[0] != 0 {
            return Err(format!("HCI_Read_BD_ADDR failed: {:02X?}", addr_rsp));
        }
        // HCI returns LSB-first; convert to MSB-first standard colon display order.
        Ok([
            addr_rsp[6],
            addr_rsp[5],
            addr_rsp[4],
            addr_rsp[3],
            addr_rsp[2],
            addr_rsp[1],
        ])
    }

    /// Dynamically probes whether this adapter supports BLE Extended Advertising (`0x2035..=0x2043`,
    /// LE Features bit 12, `0x203B` set count > 0, and `0x2041` LE 1M extended scan) and leaves the
    /// controller cleanly reset afterwards. Returns the supported set count (0 if unsupported).
    fn probe_extended_advertising(&self) -> u8 {
        let mut probed_sets = 0u8;

        // 1. Read Local Supported Commands (0x1002)
        let cmds_ok = match self
            .send_hci_command(&[0x02, 0x10, 0x00])
            .and_then(|()| self.wait_cmd_complete(OPCODE_READ_SUPPORTED_CMDS, Duration::from_secs(2)))
        {
            Ok(rsp) if rsp.len() >= 65 && rsp[0] == 0 => {
                let missing = missing_extended_cmds(&rsp[1..65]);
                if missing.is_empty() {
                    true
                } else {
                    let list: Vec<String> = missing.iter().map(|op| format!("0x{op:04X}")).collect();
                    eprintln!(
                        "[bt-bridge] LE Extended Advertising probe: missing supported commands [{}]",
                        list.join(", ")
                    );
                    false
                }
            }
            Ok(rsp) => {
                eprintln!(
                    "[bt-bridge] LE Extended Advertising probe: 0x1002 returned status {:?}",
                    rsp.first()
                );
                false
            }
            Err(e) => {
                eprintln!("[bt-bridge] LE Extended Advertising probe: 0x1002 failed: {e}");
                false
            }
        };

        // 2. LE Read Local Supported Features (0x2003) — bit 12 = LE Extended Advertising
        let le_feat = if cmds_ok {
            match self
                .send_hci_command(&[0x03, 0x20, 0x00])
                .and_then(|()| {
                    self.wait_cmd_complete(OPCODE_LE_READ_LOCAL_FEATURES, Duration::from_secs(2))
                }) {
                Ok(rsp) if rsp.len() >= 9 && rsp[0] == 0 => {
                    let f = u64::from_le_bytes(rsp[1..9].try_into().unwrap());
                    if f & (1 << 12) == 0 {
                        eprintln!(
                            "[bt-bridge] LE Extended Advertising probe: LE features 0x{f:016X} lacks bit 12"
                        );
                    }
                    Some(f)
                }
                Ok(rsp) => {
                    eprintln!(
                        "[bt-bridge] LE Extended Advertising probe: 0x2003 returned status {:?}",
                        rsp.first()
                    );
                    None
                }
                Err(e) => {
                    eprintln!("[bt-bridge] LE Extended Advertising probe: 0x2003 failed: {e}");
                    None
                }
            }
        } else {
            None
        };

        // 3. LE Read Number of Supported Advertising Sets (0x203B)
        let raw_sets = if le_feat.is_some_and(|f| f & (1 << 12) != 0) {
            match self
                .send_hci_command(&[0x3B, 0x20, 0x00])
                .and_then(|()| {
                    self.wait_cmd_complete(OPCODE_LE_READ_NUM_ADV_SETS, Duration::from_secs(2))
                }) {
                Ok(rsp) if rsp.len() >= 2 && rsp[0] == 0 => rsp[1].min(MAX_ADV_SETS),
                Ok(rsp) => {
                    eprintln!(
                        "[bt-bridge] LE Extended Advertising probe: 0x203B returned status {:?}",
                        rsp.first()
                    );
                    0
                }
                Err(e) => {
                    eprintln!("[bt-bridge] LE Extended Advertising probe: 0x203B failed: {e}");
                    0
                }
            }
        } else {
            0
        };

        // 4. Probe LE Set Extended Scan Parameters (0x2041) on LE 1M passive scan
        if raw_sets > 0 {
            match self
                .send_hci_command(&PROBE_SCAN_1M)
                .and_then(|()| {
                    self.wait_cmd_complete(OPCODE_LE_SET_EXT_SCAN_PARAMS, Duration::from_secs(2))
                }) {
                Ok(rsp) if rsp.first().copied() == Some(0) => {
                    probed_sets = raw_sets;
                    eprintln!(
                        "[bt-bridge] LE Extended Advertising probe: OK (le_features=0x{:016X}, sets={probed_sets}, ext_scan_1m=ok)",
                        le_feat.unwrap_or(0)
                    );
                }
                Ok(rsp) => {
                    eprintln!(
                        "[bt-bridge] LE Extended Advertising probe: 0x2041 (1M scan) rejected with status 0x{:02X}; disabling sets",
                        rsp.first().copied().unwrap_or(0xFF)
                    );
                }
                Err(e) => {
                    eprintln!(
                        "[bt-bridge] LE Extended Advertising probe: 0x2041 failed: {e}; disabling sets"
                    );
                }
            }
        }

        // 5. Clean HCI_Reset (0x0C03) so the adapter starts fresh for the guest.
        if let Err(e) = self
            .send_hci_command(&[0x03, 0x0C, 0x00])
            .and_then(|()| self.wait_cmd_complete(OPCODE_RESET, Duration::from_secs(3)).map(|_| ()))
        {
            eprintln!("[bt-bridge] warning: post-probe HCI_Reset failed: {e}");
        }

        probed_sets
    }

    fn wait_cmd_complete(&self, opcode: u16, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        let mut asm = PacketAssembler::new(PacketKind::Event);
        let mut buf = [0u8; 260];
        while Instant::now() < deadline {
            match self.read_event_chunk(&mut buf, 200) {
                Ok(n) if n > 0 => {
                    for evt in asm.feed(&buf[..n]) {
                        if evt.len() >= 5 && evt[0] == EVT_COMMAND_COMPLETE {
                            let op = u16::from_le_bytes([evt[3], evt[4]]);
                            if op == opcode {
                                return Ok(evt[5..].to_vec());
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(code) => {
                    return Err(format!(
                        "interrupt_transfer failed waiting for 0x{opcode:04X}: {}",
                        self.api.err_str(code)
                    ));
                }
            }
        }
        Err(format!("timed out waiting for Command Complete 0x{opcode:04X}"))
    }
}

/// Ranks a USB interface with BT HCI endpoints (`Interrupt IN` + `Bulk IN` + `Bulk OUT`).
/// Lower rank is preferred (`0` = explicit `--vid`/`--pid` match, `1` = standard BT HCI class on
/// a known BT vendor, `2` = standard BT HCI class on any vendor, `3` = vendor-specific BT HCI
/// class `0xFF/0x01/0x01` on a known BT vendor). Returns `None` for non-Bluetooth interfaces so
/// `--auto` never claims unrelated USB devices.
fn classify_bt_interface(
    vid: u16,
    dev_class: (u8, u8, u8),
    iface_num: u8,
    iface_class: (u8, u8, u8),
    explicit_match: bool,
) -> Option<u8> {
    let std_bt = is_bt_hci_class(dev_class.0, dev_class.1, dev_class.2)
        || is_bt_hci_class(iface_class.0, iface_class.1, iface_class.2);
    let vendor_bt = is_vendor_bt_class(dev_class.0, dev_class.1, dev_class.2)
        || is_vendor_bt_class(iface_class.0, iface_class.1, iface_class.2);
    if explicit_match {
        if std_bt || vendor_bt || iface_num == 0 {
            return Some(0);
        }
        return None;
    }
    if std_bt {
        return Some(if is_known_bt_vid(vid) { 1 } else { 2 });
    }
    if vendor_bt && is_known_bt_vid(vid) {
        return Some(3);
    }
    None
}

fn discover_bt_endpoints(
    api: &LibusbApi,
    dev: *mut LibusbDevice,
    vid: u16,
    dev_class: (u8, u8, u8),
    explicit_match: bool,
) -> Option<(u8, Endpoints)> {
    let mut cfg: *mut LibusbConfigDescriptor = null_mut();
    if unsafe { (api.get_active_config_descriptor)(dev, &mut cfg) } != 0 || cfg.is_null() {
        return None;
    }
    let result = unsafe {
        let c = &*cfg;
        let mut best: Option<(u8, Endpoints)> = None;
        for i in 0..(c.b_num_interfaces as usize) {
            let iface = &*c.interface.add(i);
            for a in 0..(iface.num_altsetting as usize) {
                let alt = &*iface.altsetting.add(a);
                if alt.b_alternate_setting != 0 {
                    continue;
                }
                let iface_class = (
                    alt.b_interface_class,
                    alt.b_interface_sub_class,
                    alt.b_interface_protocol,
                );
                let Some(rank) = classify_bt_interface(
                    vid,
                    dev_class,
                    alt.b_interface_number,
                    iface_class,
                    explicit_match,
                ) else {
                    continue;
                };
                let mut evt_in = None;
                let mut acl_in = None;
                let mut acl_out = None;
                for e in 0..(alt.b_num_endpoints as usize) {
                    let ep = &*alt.endpoint.add(e);
                    let xfer_type = ep.bm_attributes & 0x03;
                    let is_in = (ep.b_endpoint_address & 0x80) != 0;
                    match (xfer_type, is_in) {
                        (3, true) => evt_in = Some(ep.b_endpoint_address),
                        (2, true) => acl_in = Some(ep.b_endpoint_address),
                        (2, false) => acl_out = Some(ep.b_endpoint_address),
                        _ => {}
                    }
                }
                if let (Some(evt_in), Some(acl_in), Some(acl_out)) = (evt_in, acl_in, acl_out) {
                    let eps = Endpoints {
                        iface: alt.b_interface_number as c_int,
                        evt_in,
                        acl_in,
                        acl_out,
                    };
                    if best.is_none_or(|(best_rank, _)| rank < best_rank) {
                        best = Some((rank, eps));
                    }
                }
            }
        }
        best
    };
    unsafe { (api.free_config_descriptor)(cfg) };
    result
}

// --- H4 packet framing & macOS/MediaTek HCI capability filter -----------------------------------

#[derive(Clone, Copy)]
enum PacketKind {
    Event,
    Acl,
}

struct PacketAssembler {
    kind: PacketKind,
    buf: Vec<u8>,
}

impl PacketAssembler {
    fn new(kind: PacketKind) -> Self {
        Self {
            kind,
            buf: Vec::with_capacity(512),
        }
    }

    fn feed(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            let needed = match self.kind {
                PacketKind::Event => {
                    if self.buf.len() < 2 {
                        break;
                    }
                    2 + self.buf[1] as usize
                }
                PacketKind::Acl => {
                    if self.buf.len() < 4 {
                        break;
                    }
                    4 + u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize
                }
            };
            if self.buf.len() < needed {
                break;
            }
            out.push(self.buf.drain(..needed).collect());
        }
        out
    }
}

/// Bit position of an LE opcode in `0x2020..=0x204E` inside Read Local Supported Commands' 64-byte
/// bitmap (`RUN_2` starts at `0x2020` = bit 268, octet 33 bit 4).
fn run2_cmd_bit(opcode: u16) -> Option<(usize, u8)> {
    if !(0x2020..=0x204E).contains(&opcode) {
        return None;
    }
    let bit = 268 + usize::from(opcode - 0x2020);
    let octet = bit / 8;
    (octet < 64).then_some((octet, 1u8 << (bit % 8)))
}

/// Returns any opcodes from [`EXTENDED_OPCODES`] that are absent from `cmds` (64-byte bitmap).
fn missing_extended_cmds(cmds: &[u8]) -> Vec<u16> {
    EXTENDED_OPCODES
        .into_iter()
        .filter(|&op| {
            run2_cmd_bit(op).is_none_or(|(octet, mask)| {
                cmds.get(octet).copied().unwrap_or(0) & mask == 0
            })
        })
        .collect()
}

/// Rewrites `LE Set Event Mask` (`0x2001`) when `uses_sets` is true so the controller delivers
/// extended advertising/scan subevents (`0x0D`, `0x11`, `0x12`, `0x13`) that macOS 26 expects
/// under `bt_pcie_srs=1` despite only setting Bluetooth 4.0 bits 0..4 (`0x1F`).
fn rewrite_le_event_mask(cmd: &mut [u8], uses_sets: bool) {
    if !uses_sets || cmd.len() != 11 {
        return;
    }
    let opcode = u16::from_le_bytes([cmd[0], cmd[1]]);
    if opcode != OPCODE_LE_SET_EVENT_MASK || cmd[2] != 8 {
        return;
    }
    let raw = u64::from_le_bytes(cmd[3..11].try_into().unwrap());
    let patched = raw | EXTENDED_LE_EVENTS;
    cmd[3..11].copy_from_slice(&patched.to_le_bytes());
}

/// Applies proven `reims-vgpu-bt-arbiter` capability masks for macOS guests (plus vendor-scoped
/// MediaTek SCO quirks on MediaTek VIDs `0x0E8D`/`0x13D3` only) so macOS enables Bluetooth
/// reliably across USB Bluetooth adapters without stalling on unsupported LE/ISO commands.
fn filter_event_for_guest(evt: &mut [u8], uses_sets: bool, vid: u16) {
    // Event format: [code, param_len, num_cmd, op_lo, op_hi, status, returns...]
    if evt.len() < 6 || evt[0] != EVT_COMMAND_COMPLETE || evt[5] != 0 {
        return;
    }
    let opcode = u16::from_le_bytes([evt[3], evt[4]]);
    let ret = &mut evt[6..];
    match opcode {
        OPCODE_READ_SUPPORTED_CMDS if ret.len() >= 64 => {
            // Clear Stored Link Keys (0x0c0d, 0x0c11, 0x0c12) — kept by model.
            ret[6] &= !0xE0;
            // MediaTek-only quirk: clear broken Enhanced Setup/Accept Synchronous Connection
            // (0x043d, 0x043e) strictly on MediaTek USB VIDs (0x0E8D / 0x13D3).
            if is_mediatek_bt_vid(vid) {
                ret[29] &= !0x18;
            }
            // Clear Periodic Advertising commands (0x203E..=0x2040) since LE feature bit 13 is
            // always masked out.
            for op in 0x203Eu16..=0x2040u16 {
                if let Some((octet, mask)) = run2_cmd_bit(op) {
                    ret[octet] &= !mask;
                }
            }
            // Clear LE Isochronous / v2 buffer commands (octets 41..=45) so macOS never calls
            // LE Read Buffer Size [v2].
            for b in &mut ret[41..=45] {
                *b = 0;
            }
            // Clear LE Extended Advertising / Extended Scan / Extended Create (0x2035..=0x2043)
            // unless macOS was booted with `bt_pcie_srs=1` (`uses_sets`).
            if !uses_sets {
                for op in 0x2035u16..=0x2043u16 {
                    if let Some((octet, mask)) = run2_cmd_bit(op) {
                        ret[octet] &= !mask;
                    }
                }
            }
        }
        OPCODE_LE_READ_LOCAL_FEATURES if ret.len() >= 8 => {
            // Exact `GUEST_LE_FEATURES` bitmask from `reims-vgpu-bt-arbiter/src/claims.rs`:
            // bits 0, 2, 3, 6, 9, 10, 15, 16, 27 (+ bit 12 if `uses_sets`).
            let mut mask: u64 = (1 << 0)
                | (1 << 2)
                | (1 << 3)
                | (1 << 6)
                | (1 << 9)
                | (1 << 10)
                | (1 << 15)
                | (1 << 16)
                | (1 << 27);
            if uses_sets {
                mask |= 1 << 12;
            }
            let raw = u64::from_le_bytes([
                ret[0], ret[1], ret[2], ret[3], ret[4], ret[5], ret[6], ret[7],
            ]);
            ret[..8].copy_from_slice(&(raw & mask).to_le_bytes());
        }
        OPCODE_READ_LOCAL_FEATURES if ret.len() >= 8 => {
            // Clear Transparent Synchronous Data (octet 2, bit 3) since SCO ISOC iface 1 isn't
            // bridged; keeps classic A2DP audio & HID working cleanly.
            ret[2] &= !0x08;
        }
        OPCODE_READ_EXT_FEATURES if ret.len() >= 10 && ret[0] == 0 => {
            // Page 0 of extended features mirrors local features.
            ret[4] &= !0x08;
        }
        _ => {}
    }
}

/// Reads one complete H4 packet from `stream`, returning `Ok(None)` on clean EOF before any byte
/// or when `shutdown` becomes true.
fn read_h4_packet(stream: &mut TcpStream, shutdown: &AtomicBool) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut kind = [0u8; 1];
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return Ok(None);
        }
        match stream.read(&mut kind) {
            Ok(0) => return Ok(None),
            Ok(1) => break,
            Ok(_) => unreachable!(),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if shutdown.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    let header_len = match kind[0] {
        H4_COMMAND => 3,
        H4_ACL => 4,
        H4_SCO => 3,
        H4_EVENT => 2,
        other => {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("unknown H4 packet kind 0x{other:02X}"),
            ));
        }
    };
    let mut header = vec![0u8; header_len];
    stream.read_exact(&mut header)?;
    let payload_len = match kind[0] {
        H4_COMMAND => header[2] as usize,
        H4_ACL => u16::from_le_bytes([header[2], header[3]]) as usize,
        H4_SCO => header[2] as usize,
        H4_EVENT => header[1] as usize,
        _ => 0,
    };
    let mut body = vec![0u8; header_len + payload_len];
    body[..header_len].copy_from_slice(&header);
    if payload_len > 0 {
        stream.read_exact(&mut body[header_len..])?;
    }
    Ok(Some((kind[0], body)))
}

struct ActiveClient {
    id: u64,
    writer: TcpStream,
    uses_sets: bool,
}

/// Synchronizes bridge-injected HCI commands (e.g. `0x2035` before `0x2039`) with `evt_thread` so
/// their synthetic Command Complete events are cleanly consumed and never leaked to the guest.
///
/// Lock order guarantee: `InjectGate::state` is NEVER held across USB I/O and NEVER acquired
/// while holding `active` or `AdvSetTracker`.
struct InjectState {
    pending_opcode: Option<u16>,
    completed_status: Option<u8>,
}

struct InjectGate {
    /// Serializes synthetic command injections across client transitions.
    cmd_lock: Mutex<()>,
    state: Mutex<InjectState>,
    cv: Condvar,
}

impl InjectGate {
    fn new() -> Self {
        Self {
            cmd_lock: Mutex::new(()),
            state: Mutex::new(InjectState {
                pending_opcode: None,
                completed_status: None,
            }),
            cv: Condvar::new(),
        }
    }

    /// If `evt_thread` received a Command Complete matching an in-flight injected command, records
    /// its status, wakes the waiter, and returns `true` (meaning the caller must NOT forward this
    /// event to the guest).
    fn try_consume(&self, opcode: u16, status: u8) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.pending_opcode == Some(opcode) && st.completed_status.is_none() {
            st.completed_status = Some(status);
            self.cv.notify_all();
            true
        } else {
            false
        }
    }

    /// Wakes any waiter on shutdown.
    fn wake_all(&self) {
        let _st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        self.cv.notify_all();
    }

    /// Sends a synthetic HCI command via `send_fn` and waits up to `timeout` for `evt_thread` to
    /// consume its matching Command Complete.
    fn send_and_wait<F>(&self, opcode: u16, timeout: Duration, send_fn: F) -> Result<u8, String>
    where
        F: FnOnce() -> Result<(), String>,
    {
        let _cmd_guard = self.cmd_lock.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.pending_opcode = Some(opcode);
            st.completed_status = None;
        }
        if let Err(e) = send_fn() {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.pending_opcode = None;
            st.completed_status = None;
            return Err(e);
        }
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let deadline = Instant::now() + timeout;
        while st.completed_status.is_none() && !SHUTDOWN.load(Ordering::Relaxed) {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            let (guard, wait_res) = self
                .cv
                .wait_timeout(st, rem)
                .unwrap_or_else(|p| p.into_inner());
            st = guard;
            if wait_res.timed_out() {
                break;
            }
        }
        let result = st.completed_status;
        st.pending_opcode = None;
        st.completed_status = None;
        result.ok_or_else(|| format!("timed out waiting for synthetic 0x{opcode:04X} complete"))
    }
}

/// How an advertising set received its random address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetAddrState {
    /// No random address set yet.
    Unset,
    /// Injected by the bridge from legacy `0x2005` / `HELLO` identity, recording the exact address
    /// last written to this set so pre- or post-disable RPA rotation always triggers a refresh.
    FromLegacy([u8; 6]),
    /// Explicitly set by the guest via `0x2035`.
    Explicit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AdvSetEntry {
    needs_random: bool,
    addr_state: SetAddrState,
    enabled: bool,
}

/// Pending `0x2039` (`LE Set Extended Advertising Enable`) awaiting its Command Complete so a
/// failed `0x2039` (or failed synthetic `0x2035`) never leaves sets stuck marked `enabled = true`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingEnable {
    enable: bool,
    /// Empty with `enable == false` means "disable all sets".
    handles: Vec<u8>,
}

/// Tracks extended advertising sets and random addresses so macOS 26 (which sets its random
/// address via legacy `0x2005` rather than per-set `0x2035`) never hits `0x12 Invalid HCI Command
/// Parameters` when enabling a random-address set via `0x2039`.
#[derive(Debug, Default)]
struct AdvSetTracker {
    guest_identity: Option<[u8; 6]>,
    guest_random: Option<[u8; 6]>,
    sets: HashMap<u8, AdvSetEntry>,
    pending_enable: Option<PendingEnable>,
}

impl AdvSetTracker {
    fn reset_all(&mut self) {
        self.guest_random = None;
        self.sets.clear();
        self.pending_enable = None;
    }

    fn on_hello(&mut self, body: &[u8]) {
        self.sets.clear();
        self.guest_random = None;
        self.pending_enable = None;
        if body.len() >= 10 {
            let mut id = [0u8; 6];
            id.copy_from_slice(&body[4..10]);
            self.guest_identity = (id != [0u8; 6]).then_some(id);
        } else {
            self.guest_identity = None;
        }
    }

    fn on_legacy_random_addr(&mut self, body: &[u8]) {
        if body.len() >= 9 {
            let mut addr = [0u8; 6];
            addr.copy_from_slice(&body[3..9]);
            self.guest_random = Some(addr);
        }
    }

    fn on_set_params(&mut self, body: &[u8]) {
        // 0x2036 params: [handle, props(2), min(3), max(3), chan_map(1), own_addr_type(1), ...]
        if body.len() < 3 + 11 {
            return;
        }
        let params = &body[3..];
        let handle = params[0];
        let own_addr_type = params[10];
        let needs_random = (own_addr_type & 0x01) != 0;
        let entry = self.sets.entry(handle).or_insert(AdvSetEntry {
            needs_random,
            addr_state: SetAddrState::Unset,
            enabled: false,
        });
        entry.needs_random = needs_random;
    }

    fn on_explicit_set_addr(&mut self, body: &[u8]) {
        if body.len() >= 10 {
            let handle = body[3];
            let entry = self.sets.entry(handle).or_insert(AdvSetEntry {
                needs_random: true,
                addr_state: SetAddrState::Explicit,
                enabled: false,
            });
            entry.addr_state = SetAddrState::Explicit;
        }
    }

    fn on_remove_set(&mut self, body: &[u8]) {
        if body.len() >= 4 {
            self.sets.remove(&body[3]);
        }
    }

    fn on_clear_sets(&mut self) {
        self.sets.clear();
        self.pending_enable = None;
    }

    fn on_set_terminated(&mut self, handle: u8) {
        if let Some(entry) = self.sets.get_mut(&handle) {
            entry.enabled = false;
        }
    }

    /// Returns `(handle, random_addr)` pairs that must receive a synthetic `0x2035` command before
    /// forwarding `0x2039` (`LE Set Extended Advertising Enable`).
    fn needed_set_addresses(&self, body: &[u8]) -> Vec<(u8, [u8; 6])> {
        if body.len() < 5 {
            return Vec::new();
        }
        let params = &body[3..];
        let enable = params[0];
        let count = usize::from(params[1]);
        if enable == 0 || params.len() < 2 + count * 4 {
            return Vec::new();
        }
        let Some(addr) = self.guest_random.or(self.guest_identity) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for i in 0..count {
            let handle = params[2 + i * 4];
            if let Some(entry) = self.sets.get(&handle)
                && entry.needs_random
                && !entry.enabled
                && match entry.addr_state {
                    SetAddrState::Unset => true,
                    SetAddrState::FromLegacy(prev) => prev != addr,
                    SetAddrState::Explicit => false,
                }
                && !out.iter().any(|(h, _)| *h == handle)
            {
                out.push((handle, addr));
            }
        }
        out
    }

    fn mark_legacy_addr_applied(&mut self, handle: u8, addr: [u8; 6]) {
        if let Some(entry) = self.sets.get_mut(&handle) {
            entry.addr_state = SetAddrState::FromLegacy(addr);
        }
    }

    /// Records the handles of a `0x2039` command about to be sent to the controller; `enabled` is
    /// committed only when its Command Complete arrives with `status == 0` ([`on_enable_complete`]).
    fn on_enable_pending(&mut self, body: &[u8], skip_handles: &[u8]) {
        if body.len() < 5 {
            self.pending_enable = None;
            return;
        }
        let params = &body[3..];
        let enable = params[0] != 0;
        let count = usize::from(params[1]);
        if !enable && count == 0 {
            self.pending_enable = Some(PendingEnable {
                enable: false,
                handles: Vec::new(),
            });
            return;
        }
        if params.len() < 2 + count * 4 {
            self.pending_enable = None;
            return;
        }
        let mut handles = Vec::with_capacity(count);
        for i in 0..count {
            let handle = params[2 + i * 4];
            if !(enable && skip_handles.contains(&handle)) {
                handles.push(handle);
            }
        }
        self.pending_enable = Some(PendingEnable { enable, handles });
    }

    /// Commits a pending `0x2039` transition only when the controller returned `status == 0`.
    fn on_enable_complete(&mut self, status: u8) {
        let Some(pending) = self.pending_enable.take() else {
            return;
        };
        if status != 0 {
            return;
        }
        if !pending.enable && pending.handles.is_empty() {
            for entry in self.sets.values_mut() {
                entry.enabled = false;
            }
            return;
        }
        for handle in pending.handles {
            if let Some(entry) = self.sets.get_mut(&handle) {
                entry.enabled = pending.enable;
            }
        }
    }
}

fn build_set_adv_random_addr_cmd(handle: u8, addr: [u8; 6]) -> [u8; 10] {
    [
        (OPCODE_LE_SET_ADV_SET_RANDOM_ADDR & 0xFF) as u8,
        (OPCODE_LE_SET_ADV_SET_RANDOM_ADDR >> 8) as u8,
        7,
        handle,
        addr[0],
        addr[1],
        addr[2],
        addr[3],
        addr[4],
        addr[5],
    ]
}

fn default_address_file() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("REIMS_VGPU_BT_ADDRESS_FILE")
        && !p.trim().is_empty()
    {
        return Some(PathBuf::from(p));
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("reims-vgpu").join("bt-adapter-address"))
}

fn default_sets_file() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("REIMS_VGPU_BT_SETS_FILE")
        && !p.trim().is_empty()
    {
        return Some(PathBuf::from(p));
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("reims-vgpu").join("bt-guest-sets"))
}

fn format_sets_file(addr: [u8; 6], sets: u8) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} {sets}\n",
        addr[0], addr[1], addr[2], addr[3], addr[4], addr[5]
    )
}

fn write_address_file(path: &Path, addr: [u8; 6]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n",
        addr[0], addr[1], addr[2], addr[3], addr[4], addr[5]
    );
    match std::fs::write(path, text.as_bytes()) {
        Ok(()) => eprintln!("[bt-bridge] wrote BD_ADDR {} to {}", text.trim(), path.display()),
        Err(e) => eprintln!("[bt-bridge] warning: could not write {}: {e}", path.display()),
    }
}

fn write_sets_file(path: &Path, addr: [u8; 6], sets: u8) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = format_sets_file(addr, sets);
    match std::fs::write(path, text.as_bytes()) {
        Ok(()) => eprintln!(
            "[bt-bridge] wrote guest sets '{}' to {}",
            text.trim(),
            path.display()
        ),
        Err(e) => eprintln!("[bt-bridge] warning: could not write {}: {e}", path.display()),
    }
}

/// Builds the 12-byte loopback graceful-shutdown control packet (`0xFFFD` + `REIMSSTP`).
fn build_shutdown_packet() -> [u8; 12] {
    let mut pkt = [0u8; 12];
    pkt[0] = H4_COMMAND;
    pkt[1] = (OPCODE_SHUTDOWN & 0xFF) as u8;
    pkt[2] = (OPCODE_SHUTDOWN >> 8) as u8;
    pkt[3] = SHUTDOWN_MAGIC.len() as u8;
    pkt[4..12].copy_from_slice(SHUTDOWN_MAGIC);
    pkt
}

/// Returns true iff `(kind, body)` is a valid graceful-shutdown control packet.
fn is_shutdown_command(kind: u8, body: &[u8]) -> bool {
    kind == H4_COMMAND
        && body.len() == 3 + SHUTDOWN_MAGIC.len()
        && u16::from_le_bytes([body[0], body[1]]) == OPCODE_SHUTDOWN
        && body[2] as usize == SHUTDOWN_MAGIC.len()
        && &body[3..3 + SHUTDOWN_MAGIC.len()] == SHUTDOWN_MAGIC
}

/// Connects to a running `reims-win-bt-bridge` on `addr`, requests graceful shutdown so UsbDk
/// releases the Bluetooth adapter cleanly via `UsbBt::drop`, and waits up to `wait` for the daemon
/// to finish releasing USB (`DONE\n` / EOF on the control socket).
fn send_stop_request(addr: SocketAddr, wait: Duration) -> Result<(), String> {
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(150)) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::TimedOut | ErrorKind::AddrNotAvailable
            ) =>
        {
            eprintln!("[bt-bridge] no bridge listening on {addr} (already stopped)");
            return Ok(());
        }
        Err(e) => return Err(format!("failed to connect to {addr}: {e}")),
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_read_timeout(Some(wait));
    let pkt = build_shutdown_packet();
    stream
        .write_all(&pkt)
        .and_then(|()| stream.flush())
        .map_err(|e| format!("failed to send shutdown request to {addr}: {e}"))?;

    let mut ack = [0u8; 3];
    stream
        .read_exact(&mut ack)
        .map_err(|e| format!("failed waiting for shutdown ack from {addr}: {e}"))?;
    if ack != SHUTDOWN_ACK {
        return Err(format!("unexpected shutdown ack from {addr}: {ack:?}"));
    }

    // Wait for `DONE\n` (written strictly AFTER `UsbBt::drop` releases UsbDk) or clean EOF.
    let mut done = Vec::with_capacity(SHUTDOWN_DONE.len());
    let mut buf = [0u8; 16];
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        match stream.read(&mut buf) {
            Ok(0) => {
                eprintln!("[bt-bridge] bridge on {addr} stopped cleanly");
                return Ok(());
            }
            Ok(n) => {
                done.extend_from_slice(&buf[..n]);
                if done.starts_with(SHUTDOWN_DONE) {
                    eprintln!("[bt-bridge] bridge on {addr} stopped and released USB cleanly");
                    return Ok(());
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {
                eprintln!("[bt-bridge] bridge on {addr} stopped cleanly");
                return Ok(());
            }
            Err(e) => return Err(format!("error waiting for bridge shutdown on {addr}: {e}")),
        }
    }
    Err(format!(
        "bridge on {addr} did not complete USB release within {} ms",
        wait.as_millis()
    ))
}

struct Args {
    vid: Option<u16>,
    pid: Option<u16>,
    listen: String,
    address_file: Option<PathBuf>,
    sets_file: Option<PathBuf>,
    probe: bool,
    stop: bool,
}

fn parse_hex_u16(s: &str) -> Result<u16, String> {
    let trimmed = s.trim_start_matches("0x").trim_start_matches("0X");
    u16::from_str_radix(trimmed, 16).map_err(|e| format!("invalid hex '{s}': {e}"))
}

fn parse_args() -> Result<Args, String> {
    parse_args_from(std::env::args().skip(1))
}

fn parse_args_from<I>(iter: I) -> Result<Args, String>
where
    I: IntoIterator<Item = String>,
{
    let mut args = Args {
        // Universal auto-discovery by default; use `--vid XXXX --pid YYYY` to pin a specific card.
        vid: None,
        pid: None,
        listen: std::env::var("REIMS_VGPU_BT_BRIDGE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_LISTEN.to_owned()),
        address_file: default_address_file(),
        sets_file: default_sets_file(),
        probe: false,
        stop: false,
    };
    let mut it = iter.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--vid" => {
                let v = it.next().ok_or("--vid requires a value")?;
                args.vid = Some(parse_hex_u16(&v)?);
            }
            "--pid" => {
                let v = it.next().ok_or("--pid requires a value")?;
                args.pid = Some(parse_hex_u16(&v)?);
            }
            "--auto" => {
                args.vid = None;
                args.pid = None;
            }
            "--listen" => {
                args.listen = it.next().ok_or("--listen requires addr:port")?;
            }
            "--address-file" => {
                args.address_file = Some(PathBuf::from(
                    it.next().ok_or("--address-file requires a path")?,
                ));
            }
            "--sets-file" => {
                args.sets_file = Some(PathBuf::from(
                    it.next().ok_or("--sets-file requires a path")?,
                ));
            }
            "--probe" => args.probe = true,
            "--stop" => args.stop = true,
            "-h" | "--help" => {
                println!(
                    "reims-win-bt-bridge [--auto | --vid XXXX [--pid YYYY]] [--listen 127.0.0.1:41955] [--address-file PATH] [--sets-file PATH] [--probe | --stop]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("[bt-bridge] error: {e}");
            std::process::exit(2);
        }
    };

    if args.stop {
        let addr = match args.listen.parse::<SocketAddr>() {
            Ok(a) => a,
            Err(e) => {
                eprintln!("[bt-bridge] invalid --listen address '{}': {e}", args.listen);
                std::process::exit(2);
            }
        };
        if let Err(e) = send_stop_request(addr, Duration::from_millis(2500)) {
            eprintln!("[bt-bridge] error: {e}");
            std::process::exit(1);
        }
        return;
    }

    unsafe {
        SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }

    let api = match LibusbApi::load() {
        Ok(a) => Arc::new(a),
        Err(e) => {
            eprintln!("[bt-bridge] error: {e}");
            std::process::exit(1);
        }
    };

    let usb = match UsbBt::open(api, args.vid, args.pid) {
        Ok(u) => Arc::new(u),
        Err(e) => {
            eprintln!("[bt-bridge] error: {}", e.message);
            eprintln!("{}", format_open_hint(&e));
            std::process::exit(1);
        }
    };

    let bd_addr = match usb.init_and_read_bd_addr() {
        Ok(a) => {
            eprintln!(
                "[bt-bridge] adapter ready: BD_ADDR {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                a[0], a[1], a[2], a[3], a[4], a[5]
            );
            a
        }
        Err(e) => {
            eprintln!("[bt-bridge] error initializing adapter: {e}");
            drop(usb);
            std::process::exit(1);
        }
    };

    let probed_sets = usb.probe_extended_advertising();

    if let Some(ref path) = args.address_file {
        write_address_file(path, bd_addr);
    }
    if let Some(ref path) = args.sets_file {
        write_sets_file(path, bd_addr, probed_sets);
    }

    if args.probe {
        eprintln!("[bt-bridge] --probe succeeded (sets={probed_sets}); releasing adapter.");
        drop(usb);
        return;
    }

    let listener = match TcpListener::bind(&args.listen) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("[bt-bridge] failed to bind {}: {e}", args.listen);
            drop(usb);
            std::process::exit(1);
        }
    };
    let listen_addr = listener
        .local_addr()
        .unwrap_or_else(|_| args.listen.parse().unwrap_or_else(|_| DEFAULT_LISTEN.parse().unwrap()));
    let _ = LISTEN_ADDR.set(listen_addr);
    eprintln!("[bt-bridge] listening on {listen_addr} for Reims vGPU guest");

    let active: Arc<Mutex<Option<ActiveClient>>> = Arc::new(Mutex::new(None));
    let inject = Arc::new(InjectGate::new());
    let adv_tracker: Arc<Mutex<AdvSetTracker>> = Arc::new(Mutex::new(AdvSetTracker::default()));
    let stop_waiter: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));

    // USB Interrupt IN -> Guest H4 Event thread
    let evt_thread = {
        let usb = Arc::clone(&usb);
        let active = Arc::clone(&active);
        let inject = Arc::clone(&inject);
        let adv_tracker = Arc::clone(&adv_tracker);
        let ext_err_logs = Arc::new(AtomicU32::new(0));
        let first_ext_adv_ok = Arc::new(AtomicBool::new(false));
        let first_ext_scan_ok = Arc::new(AtomicBool::new(false));
        thread::spawn(move || {
            let mut asm = PacketAssembler::new(PacketKind::Event);
            let mut buf = [0u8; 260];
            while !SHUTDOWN.load(Ordering::Relaxed) {
                match usb.read_event_chunk(&mut buf, 100) {
                    Ok(0) => continue,
                    Ok(n) => {
                        for mut evt in asm.feed(&buf[..n]) {
                            // 1. Consume Command Complete for any bridge-injected command before
                            //    acquiring `active` so there is zero lock-order inversion.
                            if evt.len() >= 6 && evt[0] == EVT_COMMAND_COMPLETE {
                                let op = u16::from_le_bytes([evt[3], evt[4]]);
                                let status = evt[5];
                                if inject.try_consume(op, status) {
                                    continue;
                                }
                                if op == OPCODE_LE_SET_EXT_ADV_ENABLE {
                                    let mut tracker =
                                        adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                                    tracker.on_enable_complete(status);
                                }
                                if (0x2035..=0x2043).contains(&op) {
                                    if status != 0 {
                                        if ext_err_logs.fetch_add(1, Ordering::Relaxed) < 16 {
                                            eprintln!(
                                                "[bt-bridge] warning: ext HCI cmd 0x{op:04X} returned status 0x{status:02X}"
                                            );
                                        }
                                    } else if op == OPCODE_LE_SET_EXT_ADV_ENABLE
                                        && !first_ext_adv_ok.swap(true, Ordering::Relaxed)
                                    {
                                        eprintln!(
                                            "[bt-bridge] first LE Extended Advertising Enable (0x2039) succeeded"
                                        );
                                    } else if op == OPCODE_LE_SET_EXT_SCAN_ENABLE
                                        && !first_ext_scan_ok.swap(true, Ordering::Relaxed)
                                    {
                                        eprintln!(
                                            "[bt-bridge] first LE Extended Scan Enable (0x2042) succeeded"
                                        );
                                    }
                                }
                            } else if evt.len() >= 5
                                && evt[0] == EVT_LE_META
                                && evt[2] == SUBEVT_LE_ADV_SET_TERMINATED
                            {
                                let handle = evt[4];
                                let mut tracker =
                                    adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                                tracker.on_set_terminated(handle);
                            }

                            let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(client) = guard.as_mut() {
                                filter_event_for_guest(&mut evt, client.uses_sets, usb.vid);
                                let mut frame = Vec::with_capacity(1 + evt.len());
                                frame.push(H4_EVENT);
                                frame.extend_from_slice(&evt);
                                if client.writer.write_all(&frame).is_err() {
                                    let _ = client.writer.shutdown(Shutdown::Both);
                                    *guard = None;
                                }
                            }
                        }
                    }
                    Err(code) => {
                        if !SHUTDOWN.load(Ordering::Relaxed) {
                            eprintln!(
                                "[bt-bridge] USB event read error: {}",
                                usb.api.err_str(code)
                            );
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            }
        })
    };

    // USB Bulk IN -> Guest H4 ACL thread
    let acl_thread = {
        let usb = Arc::clone(&usb);
        let active = Arc::clone(&active);
        thread::spawn(move || {
            let mut asm = PacketAssembler::new(PacketKind::Acl);
            let mut buf = [0u8; 4096];
            while !SHUTDOWN.load(Ordering::Relaxed) {
                match usb.read_acl_chunk(&mut buf, 100) {
                    Ok(0) => continue,
                    Ok(n) => {
                        for acl in asm.feed(&buf[..n]) {
                            let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(client) = guard.as_mut() {
                                let mut frame = Vec::with_capacity(1 + acl.len());
                                frame.push(H4_ACL);
                                frame.extend_from_slice(&acl);
                                if client.writer.write_all(&frame).is_err() {
                                    let _ = client.writer.shutdown(Shutdown::Both);
                                    *guard = None;
                                }
                            }
                        }
                    }
                    Err(code) => {
                        if !SHUTDOWN.load(Ordering::Relaxed) {
                            eprintln!(
                                "[bt-bridge] USB ACL read error: {}",
                                usb.api.err_str(code)
                            );
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            }
        })
    };

    let mut next_id = 1u64;
    let mut client_threads: Vec<thread::JoinHandle<()>> = Vec::new();
    for incoming in listener.incoming() {
        client_threads.retain(|t| !t.is_finished());
        if SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }
        let Ok(stream) = incoming else {
            continue;
        };
        if SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }
        let client_id = next_id;
        next_id = next_id.wrapping_add(1);
        let usb = Arc::clone(&usb);
        let active = Arc::clone(&active);
        let inject = Arc::clone(&inject);
        let adv_tracker = Arc::clone(&adv_tracker);
        let stop_waiter = Arc::clone(&stop_waiter);
        client_threads.push(thread::spawn(move || {
            handle_client(
                client_id,
                stream,
                listen_addr,
                usb,
                active,
                inject,
                adv_tracker,
                stop_waiter,
            );
        }));
    }

    eprintln!("[bt-bridge] shutting down...");
    drop(listener);
    inject.wake_all();
    {
        let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = guard.take() {
            let _ = c.writer.shutdown(Shutdown::Both);
        }
    }
    let _ = usb.send_hci_command(&[0x03, 0x0C, 0x00]);
    for t in client_threads {
        let _ = t.join();
    }
    let _ = evt_thread.join();
    let _ = acl_thread.join();
    // All threads holding `Arc<UsbBt>` have now joined; dropping `usb` deterministically runs
    // `UsbBt::drop` (release_interface + libusb_close + libusb_exit) so UsbDk cleanly returns the
    // adapter to Windows BEFORE we notify `--stop` with `DONE\n`.
    drop(usb);
    eprintln!("[bt-bridge] shutdown complete");
    if let Some(mut waiter) = stop_waiter.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let _ = waiter.write_all(SHUTDOWN_DONE);
        let _ = waiter.flush();
        let _ = waiter.shutdown(Shutdown::Both);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_client(
    client_id: u64,
    mut reader: TcpStream,
    listen_addr: SocketAddr,
    usb: Arc<UsbBt>,
    active: Arc<Mutex<Option<ActiveClient>>>,
    inject: Arc<InjectGate>,
    adv_tracker: Arc<Mutex<AdvSetTracker>>,
    stop_waiter: Arc<Mutex<Option<TcpStream>>>,
) {
    let _ = reader.set_nodelay(true);
    let _ = reader.set_read_timeout(Some(Duration::from_millis(150)));
    let mut registered = false;
    let mut client_uses_sets = false;

    while !SHUTDOWN.load(Ordering::Relaxed) {
        let packet = match read_h4_packet(&mut reader, &SHUTDOWN) {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => {
                if registered {
                    eprintln!("[bt-bridge] client #{client_id} read ended: {e}");
                }
                break;
            }
        };

        let (kind, mut body) = packet;

        // Handle loopback graceful-shutdown request (`--stop`) BEFORE touching `active` so we
        // never attach/log as a guest client and can release UsbDk cleanly within <500 ms.
        if is_shutdown_command(kind, &body) {
            eprintln!("[bt-bridge] graceful shutdown requested via loopback control");
            SHUTDOWN.store(true, Ordering::SeqCst);
            inject.wake_all();
            {
                let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(c) = guard.take() {
                    let _ = c.writer.shutdown(Shutdown::Both);
                }
            }
            let _ = reader.write_all(SHUTDOWN_ACK);
            let _ = reader.flush();
            if let Some(old) = stop_waiter
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .replace(reader)
            {
                let _ = old.shutdown(Shutdown::Both);
            }
            wake_listener(listen_addr);
            return;
        }

        if !registered {
            let Ok(writer) = reader.try_clone() else {
                break;
            };
            let _ = writer.set_nodelay(true);
            let _ = writer.set_write_timeout(Some(Duration::from_secs(2)));
            let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(old) = guard.replace(ActiveClient {
                id: client_id,
                writer,
                uses_sets: false,
            }) {
                let _ = old.writer.shutdown(Shutdown::Both);
            }
            registered = true;
            eprintln!("[bt-bridge] guest client #{client_id} attached");
        }

        match kind {
            H4_COMMAND if body.len() >= 3 => {
                let opcode = u16::from_le_bytes([body[0], body[1]]);
                if opcode == OPCODE_HELLO {
                    let uses_sets = body.get(3).copied() == Some(HELLO_SETS_FORM);
                    client_uses_sets = uses_sets;
                    {
                        let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(c) = guard.as_mut().filter(|c| c.id == client_id) {
                            c.uses_sets = uses_sets;
                        }
                    }
                    {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_hello(&body);
                    }
                    eprintln!("[bt-bridge] client #{client_id} HELLO (sets={uses_sets})");
                    continue;
                }

                // Apply macOS 26 extended-advertising compatibility transforms when `uses_sets`.
                match opcode {
                    OPCODE_RESET => {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.reset_all();
                    }
                    OPCODE_LE_SET_EVENT_MASK => {
                        rewrite_le_event_mask(&mut body, client_uses_sets);
                    }
                    OPCODE_LE_SET_RANDOM_ADDRESS => {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_legacy_random_addr(&body);
                    }
                    OPCODE_LE_SET_EXT_ADV_PARAMS => {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_set_params(&body);
                    }
                    OPCODE_LE_SET_ADV_SET_RANDOM_ADDR => {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_explicit_set_addr(&body);
                    }
                    OPCODE_LE_REMOVE_ADV_SET => {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_remove_set(&body);
                    }
                    OPCODE_LE_CLEAR_ADV_SETS => {
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_clear_sets();
                    }
                    OPCODE_LE_SET_EXT_ADV_ENABLE if client_uses_sets => {
                        let to_inject = {
                            let tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                            tracker.needed_set_addresses(&body)
                        };
                        let mut failed_handles = Vec::new();
                        for (handle, addr) in to_inject {
                            let cmd = build_set_adv_random_addr_cmd(handle, addr);
                            match inject.send_and_wait(
                                OPCODE_LE_SET_ADV_SET_RANDOM_ADDR,
                                Duration::from_secs(2),
                                || usb.send_hci_command(&cmd),
                            ) {
                                Ok(0) => {
                                    let mut tracker =
                                        adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                                    tracker.mark_legacy_addr_applied(handle, addr);
                                }
                                Ok(status) => {
                                    failed_handles.push(handle);
                                    eprintln!(
                                        "[bt-bridge] warning: synthetic 0x2035 for set {handle} returned status 0x{status:02X}"
                                    );
                                }
                                Err(e) => {
                                    failed_handles.push(handle);
                                    eprintln!(
                                        "[bt-bridge] warning: synthetic 0x2035 for set {handle} failed: {e}"
                                    );
                                }
                            }
                        }
                        let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                        tracker.on_enable_pending(&body, &failed_handles);
                    }
                    _ => {}
                }

                if let Err(e) = usb.send_hci_command(&body) {
                    eprintln!("[bt-bridge] cmd 0x{opcode:04X} error: {e}");
                    break;
                }
            }
            H4_ACL => {
                if let Err(e) = usb.send_acl(&body) {
                    eprintln!("[bt-bridge] ACL out error: {e}");
                    break;
                }
            }
            H4_SCO => {
                // SCO ISOC interface 1 not bridged yet; drop silently.
            }
            _ => {}
        }
    }

    if registered {
        let mut was_active = false;
        {
            let mut guard = active.lock().unwrap_or_else(|p| p.into_inner());
            if guard.as_ref().is_some_and(|c| c.id == client_id) {
                *guard = None;
                was_active = true;
            }
        }
        eprintln!("[bt-bridge] guest client #{client_id} detached");
        if was_active && !SHUTDOWN.load(Ordering::Relaxed) {
            {
                let mut tracker = adv_tracker.lock().unwrap_or_else(|p| p.into_inner());
                tracker.reset_all();
            }
            let _ = usb.send_hci_command(&[0x03, 0x0C, 0x00]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_mediatek_vs_non_mediatek_and_universal_macos_le_features() {
        // MediaTek (0x0E8D and OEM 0x13D3): clears broken 0x043D/0x043E (octet 29 bits 3..4)
        // along with all universal macOS capability masks.
        for vid in [0x0E8Du16, 0x13D3u16] {
            let mut cmds = vec![EVT_COMMAND_COMPLETE, 68, 1, 0x02, 0x10, 0x00];
            cmds.extend(vec![0xFFu8; 64]);
            filter_event_for_guest(&mut cmds, false, vid);
            assert_eq!(cmds[6 + 6] & 0xE0, 0, "stored link keys cleared ({vid:04X})");
            assert_eq!(
                cmds[6 + 29] & 0x18,
                0,
                "MediaTek enhanced SCO cleared ({vid:04X})"
            );
            assert_eq!(cmds[6 + 41], 0, "LE ISO cleared ({vid:04X})");
            assert!(
                !missing_extended_cmds(&cmds[6..70]).is_empty(),
                "extended cmds masked without sets ({vid:04X})"
            );
        }

        // Non-MediaTek adapters (Intel 0x8087, Broadcom 0x0A5C, Realtek 0x0BDA): preserve
        // Enhanced Sync Connection bits (0x043D/0x043E) while still applying universal macOS masks.
        for vid in [0x8087u16, 0x0A5Cu16, 0x0BDAu16] {
            let mut cmds = vec![EVT_COMMAND_COMPLETE, 68, 1, 0x02, 0x10, 0x00];
            cmds.extend(vec![0xFFu8; 64]);
            filter_event_for_guest(&mut cmds, false, vid);
            assert_eq!(cmds[6 + 6] & 0xE0, 0, "stored link keys cleared ({vid:04X})");
            assert_eq!(
                cmds[6 + 29] & 0x18,
                0x18,
                "non-MediaTek enhanced SCO preserved ({vid:04X})"
            );
            assert_eq!(cmds[6 + 41], 0, "LE ISO cleared ({vid:04X})");
            assert!(
                !missing_extended_cmds(&cmds[6..70]).is_empty(),
                "extended cmds masked without sets ({vid:04X})"
            );
        }

        let mut cmds_sets = vec![EVT_COMMAND_COMPLETE, 68, 1, 0x02, 0x10, 0x00];
        cmds_sets.extend(vec![0xFFu8; 64]);
        filter_event_for_guest(&mut cmds_sets, true, 0x8087);
        assert!(
            missing_extended_cmds(&cmds_sets[6..70]).is_empty(),
            "all 12 extended cmds kept with sets"
        );
        assert_eq!(
            cmds_sets[6 + 29] & 0x18,
            0x18,
            "Intel enhanced SCO preserved with sets"
        );
        // Periodic advertising (0x203E..=0x2040) stays masked even with sets.
        for op in 0x203Eu16..=0x2040u16 {
            let (octet, mask) = run2_cmd_bit(op).unwrap();
            assert_eq!(cmds_sets[6 + octet] & mask, 0, "periodic adv 0x{op:04X} cleared");
        }

        let mut le_feat = vec![EVT_COMMAND_COMPLETE, 12, 1, 0x03, 0x20, 0x00];
        le_feat.extend([0xFFu8; 8]);
        filter_event_for_guest(&mut le_feat, false, 0x8087);
        let masked = u64::from_le_bytes(le_feat[6..14].try_into().unwrap());
        assert_eq!(masked, 0x0000_0000_0801_864D);
        assert_eq!(masked & (1 << 12), 0, "extended adv masked without sets");

        let mut le_feat_sets = vec![EVT_COMMAND_COMPLETE, 12, 1, 0x03, 0x20, 0x00];
        le_feat_sets.extend([0xFFu8; 8]);
        filter_event_for_guest(&mut le_feat_sets, true, 0x8087);
        let masked_sets = u64::from_le_bytes(le_feat_sets[6..14].try_into().unwrap());
        assert_ne!(masked_sets & (1 << 12), 0, "extended adv kept with sets");
    }

    #[test]
    fn default_args_use_auto_discovery_and_support_manual_override() {
        let default = parse_args_from(Vec::<String>::new()).unwrap();
        assert_eq!(default.vid, None);
        assert_eq!(default.pid, None);

        let manual = parse_args_from(
            ["--vid", "8087", "--pid", "0032"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(manual.vid, Some(0x8087));
        assert_eq!(manual.pid, Some(0x0032));

        let auto_after = parse_args_from(
            ["--vid", "0E8D", "--pid", "0616", "--auto"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(auto_after.vid, None);
        assert_eq!(auto_after.pid, None);
    }

    #[test]
    fn universal_auto_discovery_matches_bt_adapters_and_rejects_non_bt_usb() {
        // Intel AX210 (device-level 0xE0/0x01/0x01) -> rank 1
        assert_eq!(
            classify_bt_interface(0x8087, (0xE0, 0x01, 0x01), 0, (0xE0, 0x01, 0x01), false),
            Some(1)
        );
        // MediaTek RZ616 composite (device 0xEF/0x02/0x01, iface 0 0xE0/0x01/0x01) -> rank 1
        assert_eq!(
            classify_bt_interface(0x0E8D, (0xEF, 0x02, 0x01), 0, (0xE0, 0x01, 0x01), false),
            Some(1)
        );
        // Realtek, Qualcomm, CSR, Apple standard BT class -> rank 1
        for vid in [0x0BDAu16, 0x0CF3, 0x0A12, 0x05AC] {
            assert_eq!(
                classify_bt_interface(vid, (0x00, 0x00, 0x00), 0, (0xE0, 0x01, 0x01), false),
                Some(1),
                "known VID {vid:04X}"
            );
        }
        // Generic unknown-VID USB BT dongle with standard BT class -> rank 2
        assert_eq!(
            classify_bt_interface(0x1234, (0xE0, 0x01, 0x01), 0, (0xE0, 0x01, 0x01), false),
            Some(2)
        );
        // Broadcom / Apple vendor-class BT interface (0xFF/0x01/0x01) -> rank 3
        assert_eq!(
            classify_bt_interface(0x0A5C, (0xFF, 0x01, 0x01), 0, (0xFF, 0x01, 0x01), false),
            Some(3)
        );
        assert_eq!(
            classify_bt_interface(0x05AC, (0x00, 0x00, 0x00), 2, (0xFF, 0x01, 0x01), false),
            Some(3)
        );
        // Unrelated USB devices MUST be rejected in --auto mode even on iface 0!
        assert_eq!(
            classify_bt_interface(0x046D, (0x00, 0x00, 0x00), 0, (0x03, 0x01, 0x02), false),
            None,
            "HID mouse rejected"
        );
        assert_eq!(
            classify_bt_interface(0x0BDA, (0xEF, 0x02, 0x01), 0, (0x0E, 0x01, 0x00), false),
            None,
            "Realtek USB webcam rejected"
        );
        assert_eq!(
            classify_bt_interface(0x1234, (0xFF, 0x01, 0x01), 0, (0xFF, 0x01, 0x01), false),
            None,
            "unknown VID vendor-class rejected"
        );
        // Explicit --vid/--pid override wins with rank 0.
        assert_eq!(
            classify_bt_interface(0x1234, (0xFF, 0x00, 0x00), 0, (0xFF, 0x00, 0x00), true),
            Some(0)
        );
    }

    #[test]
    fn rewrites_le_event_mask_only_when_sets_enabled() {
        let mut cmd = vec![0x01, 0x20, 0x08, 0x1F, 0, 0, 0, 0, 0, 0, 0];
        rewrite_le_event_mask(&mut cmd, false);
        assert_eq!(u64::from_le_bytes(cmd[3..11].try_into().unwrap()), 0x1F);

        rewrite_le_event_mask(&mut cmd, true);
        assert_eq!(
            u64::from_le_bytes(cmd[3..11].try_into().unwrap()),
            0x1F | EXTENDED_LE_EVENTS
        );
    }

    #[test]
    fn tracks_adv_sets_and_injects_random_address_for_macos() {
        let mut t = AdvSetTracker::default();
        // HELLO with sets=true and static random identity
        t.on_hello(&[0xFE, 0xFF, 0x07, HELLO_SETS_FORM, 1, 2, 3, 4, 5, 0xC6]);
        // Legacy LE Set Random Address (0x2005)
        let rpa1 = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        t.on_legacy_random_addr(&[0x05, 0x20, 0x06, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);

        // Set 0: Random own address type (0x01); Set 1: Public own address type (0x00)
        let mut p0 = vec![0x36, 0x20, 25];
        p0.extend([0u8; 25]);
        p0[3] = 0; // handle 0
        p0[3 + 10] = 0x01; // Random
        t.on_set_params(&p0);

        let mut p1 = vec![0x36, 0x20, 25];
        p1.extend([0u8; 25]);
        p1[3] = 1; // handle 1
        p1[3 + 10] = 0x00; // Public
        t.on_set_params(&p1);

        // Enable both sets 0 and 1: only set 0 needs 0x2035 injection
        let enable = [0x39, 0x20, 10, 0x01, 0x02, 0, 0, 0, 0, 1, 0, 0, 0];
        assert_eq!(t.needed_set_addresses(&enable), vec![(0, rpa1)]);
        // If 0x2035 or 0x2039 fails, handle 0 must NOT get stuck `enabled = true`
        t.on_enable_pending(&enable, &[0]);
        t.on_enable_complete(0x12);
        assert_eq!(t.needed_set_addresses(&enable), vec![(0, rpa1)]);

        // Now 0x2035 and 0x2039 succeed -> set 0 is enabled with rpa1
        t.mark_legacy_addr_applied(0, rpa1);
        t.on_enable_pending(&enable, &[]);
        t.on_enable_complete(0x00);
        assert!(t.needed_set_addresses(&enable).is_empty());

        // Pre-disable RPA rotation: 0x2005 arrives WHILE set 0 is still enabled, then set 0 is
        // disabled and re-enabled -> must inject the rotated rpa2!
        let rpa2 = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x77];
        t.on_legacy_random_addr(&[0x05, 0x20, 0x06, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x77]);
        assert!(
            t.needed_set_addresses(&enable).is_empty(),
            "do not inject 0x2035 while set 0 is still enabled"
        );
        let disable0 = [0x39, 0x20, 6, 0x00, 0x01, 0, 0, 0, 0];
        t.on_enable_pending(&disable0, &[]);
        t.on_enable_complete(0x00);
        assert_eq!(t.needed_set_addresses(&enable), vec![(0, rpa2)]);

        // Re-enable with rpa2, then verify failed 0x2039 after successful 0x2035 leaves enabled=false
        t.mark_legacy_addr_applied(0, rpa2);
        t.on_enable_pending(&enable, &[]);
        t.on_enable_complete(0x0C);
        assert!(!t.sets[&0].enabled);

        // Post-disable rotation to rpa3 also refreshes
        let rpa3 = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60];
        t.on_legacy_random_addr(&[0x05, 0x20, 0x06, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
        assert_eq!(t.needed_set_addresses(&enable), vec![(0, rpa3)]);

        // Explicit 0x2035 suppresses bridge injection
        t.on_explicit_set_addr(&[0x35, 0x20, 0x07, 0, 1, 2, 3, 4, 5, 6]);
        assert!(t.needed_set_addresses(&enable).is_empty());
    }

    #[test]
    fn inject_gate_consumes_matching_command_complete_without_deadlock() {
        let gate = Arc::new(InjectGate::new());
        let gate_bg = Arc::clone(&gate);
        let status = gate
            .send_and_wait(OPCODE_LE_SET_ADV_SET_RANDOM_ADDR, Duration::from_secs(1), || {
                thread::spawn(move || {
                    assert!(!gate_bg.try_consume(OPCODE_RESET, 0));
                    assert!(gate_bg.try_consume(OPCODE_LE_SET_ADV_SET_RANDOM_ADDR, 0x00));
                    // Second call for same opcode after already consumed must not match
                    assert!(!gate_bg.try_consume(OPCODE_LE_SET_ADV_SET_RANDOM_ADDR, 0x00));
                });
                Ok(())
            })
            .unwrap();
        assert_eq!(status, 0);
    }

    #[test]
    fn formats_sets_file_matching_reims_ctl_parser() {
        assert_eq!(
            format_sets_file([0x02, 0x11, 0x22, 0x33, 0x44, 0x55], 6),
            "02:11:22:33:44:55 6\n"
        );
    }

    #[test]
    fn reassembles_fragmented_events_and_acl() {
        let mut asm = PacketAssembler::new(PacketKind::Event);
        assert!(asm.feed(&[0x0E]).is_empty());
        assert!(asm.feed(&[0x04, 0x01, 0x03]).is_empty());
        let pkts = asm.feed(&[0x0C, 0x00]);
        assert_eq!(pkts, vec![vec![0x0E, 0x04, 0x01, 0x03, 0x0C, 0x00]]);

        let mut acl = PacketAssembler::new(PacketKind::Acl);
        assert!(acl.feed(&[0x01, 0x20, 0x03]).is_empty());
        let pkts = acl.feed(&[0x00, 0xAA, 0xBB, 0xCC]);
        assert_eq!(pkts, vec![vec![0x01, 0x20, 0x03, 0x00, 0xAA, 0xBB, 0xCC]]);
    }

    #[test]
    fn graceful_stop_control_packet_shuts_down_server_and_releases_resource() {
        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        // Verify malformed/other 0xFFFD packets do NOT match.
        let pkt = build_shutdown_packet();
        assert!(is_shutdown_command(pkt[0], &pkt[1..]));
        assert!(!is_shutdown_command(H4_COMMAND, &[0xFD, 0xFF, 0x00]));
        assert!(!is_shutdown_command(H4_COMMAND, &[0xFE, 0xFF, 0x07, 2, 0, 0, 0, 0, 0, 0]));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        let active: Arc<Mutex<Option<ActiveClient>>> = Arc::new(Mutex::new(None));

        let server_shutdown = Arc::clone(&shutdown);
        let server_dropped = Arc::clone(&dropped);
        let server_active = Arc::clone(&active);
        let server = thread::spawn(move || {
            let resource = Arc::new(DropFlag(server_dropped));
            let stop_waiter: Arc<Mutex<Option<TcpStream>>> = Arc::new(Mutex::new(None));
            let mut handles = Vec::new();
            let mut next_id = 1u64;
            for incoming in listener.incoming() {
                handles.retain(|h: &thread::JoinHandle<()>| !h.is_finished());
                if server_shutdown.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    continue;
                };
                if server_shutdown.load(Ordering::Relaxed) {
                    break;
                }
                let id = next_id;
                next_id += 1;
                let sh = Arc::clone(&server_shutdown);
                let act = Arc::clone(&server_active);
                let res = Arc::clone(&resource);
                let sw = Arc::clone(&stop_waiter);
                handles.push(thread::spawn(move || {
                    let _keep = res;
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                    let mut registered = false;
                    while !sh.load(Ordering::Relaxed) {
                        let Ok(Some((kind, body))) = read_h4_packet(&mut stream, &sh) else {
                            break;
                        };
                        if is_shutdown_command(kind, &body) {
                            sh.store(true, Ordering::SeqCst);
                            let mut g = act.lock().unwrap();
                            if let Some(c) = g.take() {
                                let _ = c.writer.shutdown(Shutdown::Both);
                            }
                            let _ = stream.write_all(SHUTDOWN_ACK);
                            let _ = stream.flush();
                            sw.lock().unwrap().replace(stream);
                            wake_listener(addr);
                            return;
                        }
                        if !registered {
                            let w = stream.try_clone().unwrap();
                            act.lock().unwrap().replace(ActiveClient {
                                id,
                                writer: w,
                                uses_sets: false,
                            });
                            registered = true;
                        }
                    }
                }));
            }
            drop(listener);
            if let Some(c) = server_active.lock().unwrap().take() {
                let _ = c.writer.shutdown(Shutdown::Both);
            }
            for h in handles {
                let _ = h.join();
            }
            drop(resource);
            if let Some(mut waiter) = stop_waiter.lock().unwrap().take() {
                let _ = waiter.write_all(SHUTDOWN_DONE);
                let _ = waiter.flush();
                let _ = waiter.shutdown(Shutdown::Both);
            }
        });

        // 1. Bare TCP liveness probe must NOT trigger shutdown.
        let probe = TcpStream::connect(addr).unwrap();
        drop(probe);
        assert!(!shutdown.load(Ordering::SeqCst));

        // 2. Attach a simulated guest sending HELLO and keep socket open.
        let mut guest = TcpStream::connect(addr).unwrap();
        guest
            .write_all(&[H4_COMMAND, 0xFE, 0xFF, 0x07, HELLO_SETS_FORM, 1, 2, 3, 4, 5, 0xC6])
            .unwrap();
        // Give the server a brief moment to register the guest.
        let wait_reg = Instant::now() + Duration::from_millis(500);
        while active.lock().unwrap().is_none() && Instant::now() < wait_reg {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(active.lock().unwrap().is_some());
        assert!(!dropped.load(Ordering::SeqCst));

        // 3. Send `--stop` graceful shutdown and verify clean exit + DropFlag runs BEFORE
        //    `send_stop_request` even returns, well under 500ms.
        let start = Instant::now();
        send_stop_request(addr, Duration::from_secs(2)).unwrap();
        assert!(
            dropped.load(Ordering::SeqCst),
            "UsbBt::drop equivalent must run BEFORE --stop returns"
        );
        server.join().unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "graceful shutdown took too long: {elapsed:?}"
        );
        // 4. Calling `--stop` again when already stopped succeeds cleanly.
        send_stop_request(addr, Duration::from_millis(200)).unwrap();
        drop(guest);
    }

    #[test]
    fn open_hint_reports_usbdk_wedge_and_suppresses_install_hint() {
        let wedged = OpenError {
            message: "libusb_open(8087:0032) failed on UsbDk: LIBUSB_ERROR_OTHER".into(),
            usbdk_wedged: true,
        };
        let hint = format_open_hint(&wedged);
        assert!(hint.contains(USBDK_WEDGED_PATTERN));
        assert!(hint.contains("scripts\\windows\\recover-bluetooth.cmd"));
        assert!(hint.contains("pnputil /restart-device"));
        assert!(hint.contains("net stop UsbDk && net start UsbDk"));
        assert!(!hint.contains("D:\\Portable"), "no hardcoded local portable path");
        assert!(hint.contains("stop-vm.cmd -> start-vm.cmd"));
        assert!(
            !hint.contains("install UsbDk"),
            "must not tell user to install UsbDk when UsbDk is already installed and wedged"
        );

        let generic = OpenError::plain("no Bluetooth USB device found on WinUSB".into());
        let generic_hint = format_open_hint(&generic);
        assert!(generic_hint.contains("install UsbDk"));
        assert!(!generic_hint.contains(USBDK_WEDGED_PATTERN));
    }
}
