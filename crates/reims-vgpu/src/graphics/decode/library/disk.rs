//! A VM's large verified libraries. Entries are immutable. A full cache stops accepting new
//! entries, and an unreadable directory or a failed write leaves the guest's normal path alone.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use super::{LibraryKey, RELEASED_BUDGET, verified_key};

const MIN: u64 = 8 << 20;
const SUFFIX: &str = ".rgfxlib";
// At most sixteen entries fit, with room here for unrelated names and a write in progress.
const SCAN: usize = 64;

fn name(key: LibraryKey) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut text = String::with_capacity(64 + SUFFIX.len());
    for byte in key {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text.push_str(SUFFIX);
    text
}

fn parse(text: &str) -> Option<LibraryKey> {
    let hex = text.strip_suffix(SUFFIX)?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return None;
    }
    let mut key = [0; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(key)
}

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return false;
    }
    !meta.is_symlink()
}

/// Reject links in the directory and its parents. On Windows hold the directories without
/// delete sharing while working in them, so a junction cannot replace one after the check.
fn directory(dir: &Path, create: bool) -> Option<Vec<File>> {
    if !dir.is_absolute()
        || dir.file_name().is_none()
        || dir.components().any(|c| c == Component::ParentDir)
    {
        return None;
    }
    let mut held = Vec::new();
    let parents: Vec<_> = dir.ancestors().collect();
    for path in parents.into_iter().rev() {
        if create
            && path == dir
            && fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                fs::DirBuilder::new().mode(0o700).create(path).ok()?;
            }
            #[cfg(not(unix))]
            fs::create_dir(path).ok()?;
        }
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_dir() || !plain(&meta) {
            return None;
        }
        #[cfg(windows)]
        {
            let file = OpenOptions::new()
                .read(true)
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .ok()?;
            let opened = file.metadata().ok()?;
            if !opened.is_dir() || !plain(&opened) {
                return None;
            }
            held.push(file);
        }
        #[cfg(unix)]
        if path == dir {
            held.push(File::open(path).ok()?);
        }
    }
    Some(held)
}

/// An incomplete census cannot establish that another file fits. Count every regular file,
/// including foreign files and interrupted writes, without opening any of them.
fn fits(dir: &Path, len: u64) -> Option<()> {
    let mut room = RELEASED_BUDGET.checked_sub(len)?;
    for (i, entry) in fs::read_dir(dir).ok()?.enumerate() {
        if i >= SCAN {
            return None;
        }
        let meta = entry.ok()?.metadata().ok()?;
        if meta.is_file() && plain(&meta) {
            room = room.checked_sub(meta.len())?;
        }
    }
    Some(())
}

/// The writer serializes stores and supplied the verified key. Publish the complete file
/// with a hard link: unlike a rename, a link never replaces an existing destination.
pub(super) fn store(dir: &Path, key: LibraryKey, bytes: &[u8]) {
    let len = bytes.len() as u64;
    if !(MIN..=RELEASED_BUDGET).contains(&len) {
        return;
    }
    let Some(_held) = directory(dir, true) else {
        return;
    };
    let target = dir.join(name(key));
    if fs::symlink_metadata(&target).is_ok() || fits(dir, len).is_none() {
        return;
    }
    let staging = dir.join(format!(".rgfxlib-{}.part", std::process::id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let Ok(mut file) = options.open(&staging) else {
        return;
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_data());
    drop(file);
    if written.is_ok() {
        let _ = fs::hard_link(&staging, target);
    }
    let _ = fs::remove_file(staging);
}

fn read(entry: &fs::DirEntry, meta: &Metadata) -> Option<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ);
    let mut file = options.open(entry.path()).ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() || !plain(&opened) || opened.len() != meta.len() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
            return None;
        }
    }
    let len = usize::try_from(meta.len()).ok()?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    file.read_exact(&mut bytes).ok()?;
    (file.metadata().ok()?.len() == meta.len()).then_some(bytes)
}

/// Even a corrupt entry spends its read budget. A filename alone never vouches for bytes.
pub(super) fn load(dir: &Path, budget: u64, mut visit: impl FnMut(LibraryKey, Vec<u8>) -> bool) {
    let mut room = budget.min(RELEASED_BUDGET);
    if room < MIN {
        return;
    }
    let Some(_held) = directory(dir, false) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.take(SCAN).flatten() {
        let Some(key) = entry.file_name().to_str().and_then(parse) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || !plain(&meta) || !(MIN..=room).contains(&meta.len()) {
            continue;
        }
        room -= meta.len();
        if let Some(bytes) = read(&entry, &meta)
            && verified_key(&bytes) == Some(key)
            && !visit(key, bytes)
        {
            break;
        }
        if room < MIN {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::super::tests::{metallib, sha};
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let base = std::env::temp_dir().canonicalize().unwrap();
            loop {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = base.join(format!("reims-library-{}-{n}", std::process::id()));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create the test directory: {e}"),
                }
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn library(tag: u8) -> (LibraryKey, Vec<u8>) {
        let code = [tag; 8];
        let mut bytes = metallib(&code, &[(0, 8, sha(&code))]);
        bytes.resize(MIN as usize, tag);
        bytes[0x10..0x18].copy_from_slice(&MIN.to_le_bytes());
        (verified_key(&bytes).unwrap(), bytes)
    }

    #[test]
    fn disk_names_are_exact_lowercase_keys() {
        let key = std::array::from_fn(|i| (i * 7) as u8);
        let text = name(key);
        assert_eq!(parse(&text), Some(key));
        assert_eq!(parse(&text[1..]), None);
        assert_eq!(parse(&text.replace('a', "A")), None);
        assert_eq!(parse(&format!("{text}.part")), None);
        assert_eq!(parse(&format!("{}{SUFFIX}", "é".repeat(32))), None);
    }

    #[test]
    fn disk_rechecks_contents_and_never_replaces_a_file() {
        let temp = Scratch::new();
        let dir = temp.0.join("cache");
        let (key, mut bytes) = library(1);
        store(&dir, key, &bytes[..bytes.len() - 1]);
        assert!(!dir.exists());
        store(&dir, key, &bytes);
        let target = dir.join(name(key));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let mut seen = 0;
        load(&dir, MIN, |found, data| {
            assert_eq!((found, data.as_slice()), (key, bytes.as_slice()));
            seen += 1;
            true
        });
        assert_eq!(seen, 1);
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&target, &bytes).unwrap();
        load(&dir, RELEASED_BUDGET, |_, _| panic!("a damaged library"));
        fs::write(&target, b"keep").unwrap();
        store(&dir, key, &bytes);
        assert_eq!(fs::read(target).unwrap(), b"keep");
    }

    #[test]
    fn disk_bounds_the_read_and_honours_the_visitor() {
        let temp = Scratch::new();
        for tag in [1, 2] {
            let (key, bytes) = library(tag);
            store(&temp.0, key, &bytes);
        }
        for (budget, more, expected) in [
            (MIN - 1, true, 0),
            (MIN, true, 1),
            (2 * MIN, false, 1),
            (u64::MAX, true, 2),
        ] {
            let mut count = 0;
            load(&temp.0, budget, |_, _| {
                count += 1;
                more
            });
            assert_eq!(count, expected);
        }
    }

    #[test]
    fn disk_requires_a_complete_scan_and_room_for_the_whole_file() {
        let temp = Scratch::new();
        fs::write(temp.0.join("other"), b"x").unwrap();
        assert!(fits(&temp.0, RELEASED_BUDGET - 1).is_some());
        assert!(fits(&temp.0, RELEASED_BUDGET).is_none());
        for i in 0..SCAN {
            File::create(temp.0.join(i.to_string())).unwrap();
        }
        assert!(fits(&temp.0, MIN).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn disk_rejects_linked_entries_and_directories() {
        use std::os::unix::fs::symlink;
        let temp = Scratch::new();
        let (key, bytes) = library(9);
        let dir = temp.0.join("cache");
        fs::create_dir(&dir).unwrap();
        let file = temp.0.join("library");
        fs::write(&file, &bytes).unwrap();
        symlink(&file, dir.join(name(key))).unwrap();
        load(&dir, MIN, |_, _| panic!("followed the file link"));
        let link = temp.0.join("link");
        symlink(&dir, &link).unwrap();
        store(&link.join("nested"), key, &bytes);
        assert!(!dir.join("nested").exists());
    }
}
