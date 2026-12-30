//! XNU's software I/O scheduler paces an entire tier when a higher tier is
//! active (bsd/miscfs/specfs/spec_vnops.c). Each blocked thread can wait for
//! every other thread in its tier. Keep its windows and the order of the tiers.
//! Only a guest NVMe disk on a queueing host NVMe volume uses shorter periods.
//! Tier 1 sets the lower bound on all scheduled wakeups. Shortening just
//! tier 2 would leave the 5 ms limit on all three queues and let a busier
//! utility queue compete for the same slots. Keep tier 3 at the OS default.

use super::super::{CONFIG_PLIST, Config, ImageFormat, Vm, read_file, rewrite_config};
use super::{
    ADD, BOOT_ARGS, DELETE, append, at, at_mut, boot_args, fit, member, parsed, remove, value,
    without,
};
use crate::vm::DiskController;
use anyhow::{Context, Result, ensure};

#[cfg(windows)]
fn on_local_nvme(vm: &Vm) -> bool {
    crate::os::local_nvme(&vm.disk())
}

#[cfg(not(windows))]
fn on_local_nvme(_: &Vm) -> bool {
    false
}

/// The periods cover every disk in the guest. A tools image attached
/// read-only may accompany the system disk. Leave other QEMU storage
/// configurations alone, including an escaped comma in a drive name.
fn single_writable_disk(extra: &[String]) -> bool {
    let mut args = extra.iter();
    while let Some(option) = args.next() {
        let Some(value) = args.next() else {
            return false;
        };
        match option.as_str() {
            "-smbios" => {}
            "-device" if value.starts_with("usb-storage,") => {}
            "-drive" => {
                let mut flags = value
                    .split(',')
                    .filter_map(|arg| arg.strip_prefix("readonly="));
                if value.contains(",,")
                    || flags.next() != Some("on")
                    || flags.next().is_some()
                    || value.split(',').any(|arg| arg.starts_with("read-only="))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Only change images produced for reims-vgpu. Re-evaluate storage when a VM
/// moves, but never replace an owner's own timing arguments.
pub(crate) fn match_io_periods(vm: &Vm) -> Result<bool> {
    let Some(q) = vm.config.q35.as_ref() else {
        return Ok(false);
    };
    if q.opencore_format != ImageFormat::Qcow2
        || q.opencore != std::path::Path::new("opencore.qcow2")
    {
        return Ok(false);
    }
    // Do not replace a link to a shared or imported image with a private copy.
    let image = vm.path(&q.opencore);
    let file = std::fs::symlink_metadata(&image)?;
    if !file.is_file() || !crate::os::single_link(&image, &file) {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(false);
        }
    }
    let fast = q.controller() == DiskController::Nvme
        && q.installer.is_none()
        && vm.config.host_disks.is_empty()
        && vm.config.usb.is_empty()
        && single_writable_disk(&vm.config.extra_args)
        && on_local_nvme(vm)
        && super::super::holds_guest_kexts(vm)
        && crate::macos::holds_only(vm, &["26"]);
    configure(vm, fast)
}

fn configure(vm: &Vm, fast: bool) -> Result<bool> {
    let Some(q) = vm.config.q35.as_ref() else {
        return Ok(false);
    };
    let image = vm.path(&q.opencore);
    let Some(now) = read_file(&image, q.opencore_format, CONFIG_PLIST)? else {
        return Ok(false);
    };
    let Some(wanted) = with_periods(&now, fast)? else {
        return Ok(false);
    };
    let expected = Config::parse(&wanted)?.0;
    rewrite_config(
        vm,
        |bytes| {
            ensure!(
                bytes == now,
                "its OpenCore image changed during the I/O check"
            );
            Ok(Some(wanted.clone()))
        },
        |config| {
            ensure!(
                config.0 == expected,
                "the new I/O periods could not be verified"
            );
            Ok(())
        },
    )
}

const PERIODS: &str = "io_throttle_period_tier1=1 io_throttle_period_tier2=2";
const RECORD: &str = "#INFO (added by reims-ctl for NVMe)";

/// Returns the edited XML only when there is a change. The marker lets a
/// later start remove these exact arguments after a move to other storage.
/// A custom policy or a modified set of arguments stays the user's.
fn with_periods(bytes: &[u8], fast: bool) -> Result<Option<Vec<u8>>> {
    if !fast && !bytes.windows(RECORD.len()).any(|w| w == RECORD.as_bytes()) {
        return Ok(None);
    }
    let old = std::str::from_utf8(bytes).context("its config.plist is not UTF-8 text")?;
    let mut expected = parsed(old)?;
    let Some(add) = at(&expected, &ADD).and_then(plist::Value::as_dictionary) else {
        return Ok(None);
    };
    let Some(raw) = add.get(BOOT_ARGS).and_then(plist::Value::as_string) else {
        return Ok(None);
    };
    let managed = match add.get(RECORD) {
        Some(v) if v.as_string() == Some(PERIODS) => true,
        Some(_) => return Ok(None),
        None => false,
    };
    // A Bluetooth adapter may temporarily have supplied either boot-args
    // or the Delete entry. Only use a boot line independent of the adapter.
    let temporary = super::Added::of(&expected)
        .is_some_and(|added| added.boot_args || added.delete.iter().any(|v| v == BOOT_ARGS));
    let refreshes = at(&expected, &DELETE)
        .and_then(plist::Value::as_array)
        .is_some_and(|a| a.iter().any(|v| v.as_string() == Some(BOOT_ARGS)));
    let has_policy = |args: &str| {
        args.split_whitespace()
            .any(|a| a.starts_with("io_throttle_") || a.starts_with("lowpri_throttle_"))
    };
    // Allow for the trailing NUL and for a later start adding Bluetooth's
    // two arguments, even with no adapter on this start.
    let reserve = super::SETS.len() + super::TRANSPORT.len() + 2;
    let fits = |line: &str| line.len() + reserve < 1024;
    let want = fast && !temporary && refreshes;
    let enable = if managed {
        let rest = without(raw, PERIODS);
        if rest == raw
            || without(&rest, PERIODS) != rest
            || (want && fits(raw) && !has_policy(&rest))
        {
            return Ok(None);
        }
        false
    } else {
        if !want || has_policy(raw) {
            return Ok(None);
        }
        true
    };
    let update = |args: &str| {
        if enable {
            let sep = if args.is_empty() { "" } else { " " };
            let joined = format!("{args}{sep}{PERIODS}");
            fits(&joined).then_some(joined)
        } else {
            let rest = without(args, PERIODS);
            (rest != args).then_some(rest)
        }
    };
    let Some(new_args) = update(raw) else {
        return Ok(None);
    };
    let args = boot_args(old)?;
    let Some(replacement) = update(&old[args.inside]) else {
        return Ok(None);
    };
    let mut text = old.to_owned();
    text.replace_range(args.all, &format!("<string>{replacement}</string>"));
    let add = at_mut(&mut expected, &ADD)
        .and_then(plist::Value::as_dictionary_mut)
        .context("no NVRAM dictionary")?;
    add.insert(BOOT_ARGS.to_owned(), new_args.into());
    if enable {
        append(
            &mut text,
            &ADD,
            &format!("<key>{RECORD}</key><string>{PERIODS}</string>"),
        )?;
        add.insert(RECORD.to_owned(), PERIODS.into());
    } else {
        let dict = value(&text, &ADD)?.context("no NVRAM dictionary")?;
        let (key, val) = member(&text, &dict, RECORD)?.context("no NVMe timing record")?;
        remove(&mut text, key.all.start..val.all.end);
        add.remove(RECORD);
    }
    let text = fit(text, bytes.len());
    ensure!(
        parsed(&text)? == expected,
        "the new config.plist differs outside its I/O periods"
    );
    Ok(Some(text.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opencore::nvram::{
        Named, arguments,
        tests::{config, made},
        with_bluetooth,
    };

    #[test]
    fn io_periods_skip_other_disks() {
        let accepts = |args: &[&str]| {
            single_writable_disk(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
        };
        assert!(accepts(&[]));
        assert!(accepts(&[
            "-smbios",
            "type=17,speed=3200",
            "-drive",
            "id=tools,if=none,format=raw,readonly=on,file=tools.img",
            "-device",
            "usb-storage,drive=tools",
        ]));
        for args in [
            &["-drive"][..],
            &["-drive", "file=data.img"],
            &["-drive", "file=tools,,readonly=on"],
            &["-drive", "readonly=on,readonly=off,file=data.img"],
            &["-drive", "readonly=on,read-only=off,file=data.img"],
            &["-blockdev", "driver=file,filename=other"],
            &["-device", "usb-host,hostport=3"],
            &["-readconfig", "custom.conf"],
        ] {
            assert!(!accepts(args), "{args:?}");
        }
    }

    #[test]
    fn io_periods_preserve_user_boot_arguments_and_other_nvram() {
        for args in ["", "-v", "kept&amp;here=yes -v  "] {
            let xml = config(&made(args));
            let before = parsed(&xml).unwrap();
            let fast = with_periods(xml.as_bytes(), true).unwrap().unwrap();
            assert_eq!(fast.len(), xml.len());
            assert!(with_periods(&fast, true).unwrap().is_none());
            let edited = parsed(std::str::from_utf8(&fast).unwrap()).unwrap();
            assert!(arguments(&edited).ends_with(PERIODS));
            assert!(!arguments(&edited).contains("tier3="));
            let back = with_periods(&fast, false).unwrap().unwrap();
            assert_eq!(parsed(std::str::from_utf8(&back).unwrap()).unwrap(), before);
            assert!(with_periods(&back, false).unwrap().is_none());
        }
    }

    #[test]
    fn io_periods_require_a_managed_boot_line_and_no_custom_policy() {
        let user = config(&made(PERIODS));
        assert!(with_periods(user.as_bytes(), false).unwrap().is_none());
        for xml in [
            user,
            config(&made("io_throttle_period_tier2=9")),
            config(&made("io_throttle_window_tier3=99")),
            config(&made(&"x".repeat(975))),
            config(&made(&"x".repeat(945))),
            config(&made("-v").replace("<string>boot-args</string>", "")),
            config(""),
        ] {
            assert!(with_periods(xml.as_bytes(), true).unwrap().is_none());
        }
        let fast = with_periods(config(&made("-v")).as_bytes(), true)
            .unwrap()
            .unwrap();
        let changed = String::from_utf8(fast)
            .unwrap()
            .replacen("tier2=2", "tier2=8", 1);
        for desired in [true, false] {
            assert!(with_periods(changed.as_bytes(), desired).unwrap().is_none());
        }
    }

    #[test]
    fn io_periods_are_atomic_and_restored_when_storage_changes() {
        use crate::opencore::tests::{STOP_BEFORE_RENAME, image, on_reims_vgpu, qcow2};
        let env = crate::testenv::Env::new("io-periods");
        let old = config(&made("-v"));
        let bytes = qcow2(&image(old.as_bytes()));
        let vm = on_reims_vgpu(&env.root, &bytes, ImageFormat::Qcow2);
        let path = env.root.join("opencore.qcow2");
        assert!(!configure(&vm, false).unwrap());
        STOP_BEFORE_RENAME.set(true);
        let stopped = configure(&vm, true);
        STOP_BEFORE_RENAME.set(false);
        assert!(stopped.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(configure(&vm, true).unwrap());
        assert!(!configure(&vm, true).unwrap());
        assert!(match_io_periods(&vm).unwrap());
        assert!(!match_io_periods(&vm).unwrap());
        assert_eq!(
            Config::read(&path, ImageFormat::Qcow2).unwrap().0,
            parsed(&old).unwrap()
        );
        assert!(!env.root.join("opencore.qcow2.part").exists());
    }

    #[test]
    fn io_periods_do_not_split_hard_links() {
        use crate::opencore::tests::{image, on_reims_vgpu, qcow2};
        let env = crate::testenv::Env::new("io-links");
        let original = config(&made("-v"));
        let marked = with_periods(original.as_bytes(), true).unwrap().unwrap();
        let bytes = qcow2(&image(&marked));
        let vm = on_reims_vgpu(&env.root, &bytes, ImageFormat::Qcow2);
        let path = env.root.join("opencore.qcow2");
        let other = env.root.join("another.qcow2");
        std::fs::hard_link(&path, &other).unwrap();
        assert!(!match_io_periods(&vm).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(&other).unwrap();
        assert!(match_io_periods(&vm).unwrap());
        assert_eq!(
            Config::read(&path, ImageFormat::Qcow2).unwrap().0,
            parsed(&original).unwrap()
        );
    }

    #[test]
    fn io_periods_skip_temporary_bluetooth_variables() {
        for xml in [
            config(""),
            config(&made("-v").replace("<string>boot-args</string>", "")),
        ] {
            let temp = with_bluetooth(xml.as_bytes(), Named::Adapter)
                .unwrap()
                .unwrap();
            assert!(with_periods(&temp, true).unwrap().is_none());
            let back = with_bluetooth(&temp, Named::Nothing).unwrap().unwrap();
            assert!(with_periods(&back, false).unwrap().is_none());
        }
    }

    #[test]
    fn io_periods_withdraw_only_the_recorded_group() {
        let original = config(&made("owner"));
        let data = with_periods(original.as_bytes(), true).unwrap().unwrap();
        let xml = String::from_utf8(data).unwrap();
        for extra in ["io_throttle_window_tier2=55", &"x".repeat(960)] {
            let changed = xml.replacen(
                &format!("owner {PERIODS}"),
                &format!("owner {PERIODS} {extra}"),
                1,
            );
            for fast in [false, true] {
                let out = with_periods(changed.as_bytes(), fast).unwrap().unwrap();
                let back = parsed(std::str::from_utf8(&out).unwrap()).unwrap();
                assert_eq!(arguments(&back), format!("owner {extra}"));
            }
        }
    }

    #[test]
    fn io_periods_leave_bluetooth_managed_separately() {
        let xml = config(&made("kept=1"));
        let active = with_periods(xml.as_bytes(), true).unwrap().unwrap();
        let both = with_bluetooth(&active, Named::AdapterWithSets)
            .unwrap()
            .unwrap();
        let bt = with_periods(&both, false).unwrap().unwrap();
        let only = with_bluetooth(xml.as_bytes(), Named::AdapterWithSets)
            .unwrap()
            .unwrap();
        let plist = |data: &[u8]| parsed(std::str::from_utf8(data).unwrap()).unwrap();
        assert_eq!(plist(&bt), plist(&only));
        let back = with_bluetooth(&both, Named::Nothing).unwrap().unwrap();
        assert_eq!(plist(&back), plist(&active));
    }
}
