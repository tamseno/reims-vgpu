//! A single thread reads and writes large libraries for a running VM. It owns no
//! device reference between reads. A full queue, missing directory or refused
//! thread leaves a library in RAM only. The guest never waits for a cache file.

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};

use super::{LibraryKey, disk};

/// reims-ctl starts QEMU in this VM's directory. Do not write to a caller's
/// working directory when the library is embedded independently.
fn directory() -> Option<PathBuf> {
    let dir = std::env::current_dir().ok()?;
    let pid = dir.join("qemu.pid");
    for path in [&pid, &dir.join("vm.toml")] {
        if !std::fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
    }
    let mut text = String::new();
    std::fs::File::open(pid)
        .ok()?
        .take(128)
        .read_to_string(&mut text)
        .ok()?;
    let owner = text.lines().next()?.trim().parse::<u32>().ok()?;
    (owner == std::process::id()).then(|| dir.join("library-cache-v1"))
}

/// A write's reservation is returned even when the thread exits with a full queue.
struct Write {
    key: LibraryKey,
    bytes: Vec<u8>,
    available: Arc<AtomicU64>,
}

impl Drop for Write {
    fn drop(&mut self) {
        self.available
            .fetch_add(self.bytes.capacity() as u64, Ordering::Relaxed);
    }
}

pub(crate) struct LibraryFiles {
    sender: SyncSender<Write>,
    available: Arc<AtomicU64>,
}

impl LibraryFiles {
    pub(crate) fn start(
        budget: u64,
        visit: impl FnMut(LibraryKey, Vec<u8>) -> bool + Send + 'static,
    ) -> Option<Self> {
        let (sender, jobs) = mpsc::sync_channel::<Write>(8);
        crate::singleton::spawn_off_wake_path("reims-vgpu.library-files", move || {
            let Some(dir) = directory() else { return };
            {
                let Some(_making) = reims_vgpu_vulkan::exit_gate::making() else {
                    return;
                };
                disk::load(&dir, budget, visit);
            }
            for job in jobs {
                disk::store(&dir, job.key, &job.bytes);
            }
        })
        .ok()?;
        Some(Self {
            sender,
            available: Arc::new(AtomicU64::new(budget)),
        })
    }

    pub(crate) fn offer(&self, key: LibraryKey, bytes: Vec<u8>) {
        if self
            .available
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |room| {
                room.checked_sub(bytes.capacity() as u64)
            })
            .is_ok()
        {
            let _ = self.sender.try_send(Write {
                key,
                bytes,
                available: Arc::clone(&self.available),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_writer_never_waits_or_keeps_the_refused_bytes() {
        let (sender, jobs) = mpsc::sync_channel(1);
        let files = LibraryFiles {
            sender,
            available: Arc::new(AtomicU64::new(50)),
        };
        files.offer([1; 32], vec![0; 51]);
        assert!(jobs.try_recv().is_err());
        files.offer([2; 32], vec![0; 30]);
        files.offer([3; 32], vec![0; 15]);
        assert_eq!(files.available.load(Ordering::Relaxed), 20);
        assert_eq!(jobs.try_recv().expect("one write").key, [2; 32]);
        assert_eq!(files.available.load(Ordering::Relaxed), 50);
        drop(jobs);
        files.offer([4; 32], vec![0; 50]);
        assert_eq!(files.available.load(Ordering::Relaxed), 50);
    }
}
