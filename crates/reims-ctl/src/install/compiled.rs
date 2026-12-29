//! Static property lists for the Windows QEMU shipped alongside this executable.
//!
//! One CLI invocation can otherwise load the same large binary for each question.
//! Only a byte-identical QEMU earns the answers. Every dynamic host check, every
//! unknown option and every failed probe stays on the live path. A changed file
//! or path in a long-lived caller also takes the live path.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    length: u64,
    digest: [u8; 32],
    answers: Vec<(Vec<String>, String)>,
}

impl Snapshot {
    // The normal release embeds the complete snapshot. Fast builds keep the
    // same immutable answers across GPU-only changes. Accept an external pin
    // only for that explicit format and the exact table compiled into us.
    fn bound(bytes: &[u8], read_pin: impl FnOnce() -> Option<[u8; 72]>) -> Option<Self> {
        let mut table: Self = serde_json::from_slice(bytes).ok()?;
        if table.length == 0 {
            let pin = read_pin()?;
            let hash: [u8; 32] = Sha256::digest(bytes).into();
            if table.digest != [0; 32] || pin[40..] != hash {
                return None;
            }
            table.length = u64::from_le_bytes(pin[..8].try_into().ok()?);
            if table.length == 0 {
                return None;
            }
            table.digest.copy_from_slice(&pin[8..40]);
        }
        Some(table)
    }

    fn exact(&self, args: &[String]) -> Option<&str> {
        self.answers
            .iter()
            .find_map(|(key, text)| (key == args).then_some(text.as_str()))
    }

    fn matches(&self, path: &Path, stamp: SystemTime) -> bool {
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let expected = |m: std::fs::Metadata| {
            m.is_file() && m.len() == self.length && m.modified().ok() == Some(stamp)
        };
        if !file.metadata().is_ok_and(expected) {
            return false;
        }
        let mut sha = Sha256::new();
        let mut block = vec![0; 128 * 1024];
        let mut left = self.length;
        while left > 0 {
            let n = left.min(block.len() as u64) as usize;
            if file.read_exact(&mut block[..n]).is_err() {
                return false;
            }
            sha.update(&block[..n]);
            left -= n as u64;
        }
        <[u8; 32]>::from(sha.finalize()) == self.digest
            && std::fs::metadata(path).is_ok_and(expected)
    }

    fn answer(
        &self,
        seen: &OnceLock<(PathBuf, SystemTime, bool)>,
        path: &Path,
        stamp: SystemTime,
        args: &[String],
    ) -> Option<String> {
        let text = self.exact(args)?;
        let (file, built, same) =
            seen.get_or_init(|| (path.to_owned(), stamp, self.matches(path, stamp)));
        (*same && file == path && *built == stamp).then(|| text.to_owned())
    }
}

pub(super) fn answer(path: &Path, stamp: Option<SystemTime>, args: &[String]) -> Option<String> {
    const BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/qemu-help.json"));
    static SNAPSHOT: OnceLock<Option<Snapshot>> = OnceLock::new();
    static SEEN: OnceLock<(PathBuf, SystemTime, bool)> = OnceLock::new();
    let snap = SNAPSHOT.get_or_init(|| {
        Snapshot::bound(BYTES, || {
            let path = std::env::current_exe().ok()?.with_extension("qemu-pin");
            let mut file = std::fs::File::open(path).ok()?;
            let mut pin = [0; 72];
            let meta = file.metadata().ok()?;
            if !meta.is_file() || meta.len() != pin.len() as u64 {
                return None;
            }
            file.read_exact(&mut pin).ok()?;
            Some(pin)
        })
    });
    snap.as_ref()?.answer(&SEEN, path, stamp?, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(bytes: &[u8]) -> Snapshot {
        Snapshot {
            length: bytes.len() as u64,
            digest: Sha256::digest(bytes).into(),
            answers: vec![(
                vec!["-device".into(), "usb-kbd,help".into()],
                "  layout=<str>\n".into(),
            )],
        }
    }

    #[test]
    fn a_fast_pin_needs_the_exact_compiled_table_and_binary() {
        let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let stamp = path.metadata().unwrap().modified().unwrap();
        let data = std::fs::read(path).unwrap();
        let digest = [0u8; 32];
        let bytes = |length| {
            serde_json::to_vec(&serde_json::json!({
                "length": length, "digest": digest, "answers": []
            }))
            .unwrap()
        };
        let table = bytes(0);
        let mut pin = [0; 72];
        pin[..8].copy_from_slice(&(data.len() as u64).to_le_bytes());
        pin[8..40].copy_from_slice(&Sha256::digest(&data));
        pin[40..].copy_from_slice(&Sha256::digest(&table));
        assert!(Snapshot::bound(&table, || None).is_none());
        let resolve = |pin| Snapshot::bound(&table, || Some(pin));
        assert!(resolve(pin).unwrap().matches(path, stamp));
        pin[8] ^= 1;
        assert!(!resolve(pin).unwrap().matches(path, stamp));
        pin[40] ^= 1;
        assert!(resolve(pin).is_none());
        assert!(Snapshot::bound(&bytes(1), || None).is_some());
    }

    #[test]
    fn the_compiled_answers_need_the_entire_binary_and_unchanged_stamp() {
        let file = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let data = std::fs::read(file).unwrap();
        let stamp = file.metadata().unwrap().modified().unwrap();
        let snap = example(&data);
        let seen = OnceLock::new();
        let ask = &snap.answers[0].0;
        assert_eq!(snap.answer(&seen, file, stamp, &ask[..1]), None);
        assert!(seen.get().is_none());
        assert_eq!(
            snap.answer(&seen, file, stamp, ask),
            Some(snap.answers[0].1.clone())
        );
        assert_eq!(snap.answer(&seen, file, SystemTime::UNIX_EPOCH, ask), None);
        assert_eq!(
            snap.answer(&seen, &file.with_extension("other"), stamp, ask),
            None
        );
        let mut different = data.clone();
        *different.last_mut().unwrap() ^= 1;
        assert!(!example(&different).matches(file, stamp));
        assert!(!example(&data[1..]).matches(file, stamp));
        assert!(!snap.matches(file, SystemTime::UNIX_EPOCH));
        assert!(!snap.matches(&file.with_extension("missing"), stamp));
    }

    #[test]
    fn the_compiled_answers_never_reuse_a_failed_match_for_another_file() {
        let first = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.lock"));
        let other = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let stamp = |p: &Path| p.metadata().unwrap().modified().unwrap();
        let snap = example(&std::fs::read(other).unwrap());
        let seen = OnceLock::new();
        let args = &snap.answers[0].0;
        assert_eq!(snap.answer(&seen, first, stamp(first), args), None);
        assert_eq!(snap.answer(&seen, other, stamp(other), args), None);
        assert!(
            snap.answer(&OnceLock::new(), other, stamp(other), args)
                .is_some()
        );
    }
}
