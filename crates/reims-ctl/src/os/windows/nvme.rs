//! Check the volume that actually contains the guest disk. A QEMU NVMe controller
//! alone says nothing about the host storage behind it.

use std::fs::{File, OpenOptions};
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeNvme, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
    StorageDeviceSeekPenaltyProperty,
};

/// Read properties without asking for read or write access to the volume.
fn volume(disk: &Path) -> Option<File> {
    let path = disk.canonicalize().ok()?;
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut root = [0_u16; 1024];
    let mut name = [0_u16; 64];
    // SAFETY: wide is NUL-terminated. Each output holds the UTF-16 count passed
    // to Windows. Only a successful call supplies the next one's input.
    let found = unsafe {
        GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0
            && GetVolumeNameForVolumeMountPointW(
                root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
            ) != 0
    };
    if !found {
        return None;
    }
    let end = name.iter().position(|&c| c == 0)?;
    let volume = String::from_utf16(&name[..end]).ok()?;
    OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(volume.strip_suffix('\\')?)
        .ok()
}

/// Read just the fixed fields. Device descriptors can contain additional strings.
fn query(file: &File, id: STORAGE_PROPERTY_ID, output: &mut [u8]) -> bool {
    let input = STORAGE_PROPERTY_QUERY {
        PropertyId: id,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut bytes = 0;
    // SAFETY: the volume lives through the synchronous call. The query, writable
    // output and count refer to live buffers of the indicated sizes.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const input).cast(),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut bytes,
            std::ptr::null_mut(),
        )
    };
    ok != 0 && bytes as usize >= output.len()
}

fn suitable(device: &[u8], seek: &[u8]) -> bool {
    type Device = STORAGE_DEVICE_DESCRIPTOR;
    type Seek = DEVICE_SEEK_PENALTY_DESCRIPTOR;
    let bus = offset_of!(Device, BusType);
    let header = |data: &[u8], min: usize| {
        if data.len() < min {
            return false;
        }
        let version = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        (min..=size).contains(&version)
    };
    header(device, size_of::<Device>())
        && header(seek, size_of::<Seek>())
        && device[bus..bus + 4] == BusTypeNvme.to_le_bytes()
        && device[offset_of!(Device, RemovableMedia)] == 0
        && device[offset_of!(Device, CommandQueueing)] == 1
        && seek[offset_of!(Seek, IncursSeekPenalty)] == 0
}

/// Is the VM's disk on a fixed, queueing NVMe volume with no seek penalty?
pub fn local_nvme(path: &Path) -> bool {
    let Some(file) = volume(path) else {
        return false;
    };
    let mut device = [0_u8; size_of::<STORAGE_DEVICE_DESCRIPTOR>()];
    let mut seek = [0_u8; size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()];
    if !query(&file, StorageDeviceProperty, &mut device) {
        // Some drivers return just a header for a short output buffer.
        let mut header = [0u8; 8];
        if !query(&file, StorageDeviceProperty, &mut header) {
            return false;
        }
        let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        if !(device.len()..=65536).contains(&len) {
            return false;
        }
        let mut full = vec![0; len];
        if !query(&file, StorageDeviceProperty, &mut full) {
            return false;
        }
        device.copy_from_slice(&full[..size_of::<STORAGE_DEVICE_DESCRIPTOR>()]);
    }
    query(&file, StorageDeviceSeekPenaltyProperty, &mut seek) && suitable(&device, &seek)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_nvme_only_with_complete_descriptors() {
        let mut device = [0_u8; 40];
        device[..4].copy_from_slice(&40u32.to_le_bytes());
        device[4..8].copy_from_slice(&396u32.to_le_bytes());
        device[11] = 1;
        device[28] = 17;
        let mut seek = [0_u8; 12];
        seek[..4].copy_from_slice(&12u32.to_le_bytes());
        seek[4..8].copy_from_slice(&12u32.to_le_bytes());
        assert!(suitable(&device, &seek));
        for (index, value) in [(0, 0), (4, 0), (10, 1), (11, 0), (28, 7)] {
            let mut other = device;
            other[index] = value;
            if index == 4 {
                other[5] = 0;
            }
            assert!(!suitable(&other, &seek));
        }
        assert!(!suitable(&device[..32], &seek));
        assert!(!suitable(&device, &seek[..8]));
        seek[0] = 13;
        assert!(!suitable(&device, &seek));
        seek[0] = 12;
        seek[8] = 1;
        assert!(!suitable(&device, &seek));
        assert!(!local_nvme(Path::new("no-such-guest-disk.img")));
    }
}
