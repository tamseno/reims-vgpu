//! Optional Windows PGO builds. Only the static library and its target
//! dependencies receive the extra codegen option. The helper stays unprofiled.
use std::path::Path;
use std::process::Command;

use super::{archive, dist, install_license, library_args, native, parse_args};
use crate::tools::{System, Tools};
use crate::util::{Res, repo_root};

struct Library {
    expected: [Vec<String>; 2],
    flags: String,
    next: usize,
}

impl Library {
    fn command(&self, cargo: &str, args: &[String], index: usize) -> Res<Command> {
        if index != self.next
            || args != self.expected[index].as_slice()
            || !args.windows(2).any(|w| w == ["--target", native::TARGET])
        {
            return Err("unexpected PGO library invocation".into());
        }
        let mut command = Command::new(cargo);
        command
            .arg("rustc")
            .arg("--locked")
            .args(&args[1..])
            .current_dir(repo_root())
            .env("CARGO_ENCODED_RUSTFLAGS", &self.flags);
        Ok(command)
    }

    fn invoke(&mut self, cargo: &str, args: &[String], index: usize) -> Res<String> {
        let output = self
            .command(cargo, args, index)?
            .output()
            .map_err(|_| "cannot start PGO library build")?;
        if !output.status.success()
            || [&output.stderr, &output.stdout]
                .iter()
                .any(|stream| String::from_utf8_lossy(stream).contains("mismatched data"))
        {
            // Cargo errors can contain verbatim command lines and private paths.
            return Err("PGO library build failed".into());
        }
        self.next += 1;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl Tools for Library {
    fn run(&mut self, program: &str, args: &[String]) -> Res<()> {
        if self.next < 2 {
            self.invoke(program, args, 0).map(drop)
        } else {
            System.run(program, args)
        }
    }

    fn output(&mut self, program: &str, args: &[String]) -> Res<String> {
        if self.next < 2 {
            self.invoke(program, args, 1)
        } else {
            System.output(program, args)
        }
    }
}

fn option(args: &[String], target: &Path) -> Res<String> {
    let lab = repo_root().join("target/windows-pgo");
    let (stage, flag) = match args {
        [g] if g == "--pgo-generate" => {
            let fallback = lab.join("generate/smoke");
            let path = fallback.to_str().ok_or("unsupported PGO target")?;
            if path.contains('\x1f') {
                return Err("invalid PGO target".into());
            }
            ("generate", format!("-Cprofile-generate={path}"))
        }
        [u, hash]
            if u == "--pgo-use"
                && hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) =>
        {
            let file = lab.join("profiles").join(format!("{hash}.profdata"));
            let path = file.to_str().ok_or("unsupported PGO file name")?;
            if !file.is_file() || path.contains('\x1f') {
                return Err("missing PGO input".into());
            }
            ("use", format!("-Cprofile-use={path}"))
        }
        _ => return Err("invalid PGO stage or profile digest".into()),
    };
    if target != lab.join(stage) {
        return Err("use build-incremental.sh with the isolated PGO target".into());
    }
    Ok(flag)
}

fn encoded(base: &str, flag: &str) -> Res<String> {
    let mut threads = 0;
    let mut remaps = 0;
    for f in base.split('\x1f') {
        match f {
            "-Zthreads=4" => threads += 1,
            s if s.starts_with("--remap-path-prefix=") => remaps += 1,
            _ => return Err("unexpected rustflags for PGO".into()),
        }
    }
    if threads != 1 || remaps < 4 {
        return Err("missing release flags for PGO".into());
    }
    Ok(format!("{base}\x1f{flag}"))
}

pub(super) fn cmd(args: &[String], target: &Path) -> Res<bool> {
    let flag = option(args, target)?;
    let base = std::env::var("CARGO_ENCODED_RUSTFLAGS").map_err(|_| "missing release flags")?;
    let o = parse_args(&[], target)?;
    let build = library_args(&o, &native::cargo_args());
    let json = archive::with_json_messages(build.clone());
    let mut tools = Library {
        expected: [build, json],
        flags: encoded(&base, &flag)?,
        next: 0,
    };
    let header = repo_root()
        .join("crates/reims-vgpu-c/include")
        .join(super::HEADER);
    dist(&mut tools, &o, target, &header)?;
    if tools.next != 2 {
        return Err("incomplete PGO library build".into());
    }
    install_license(&repo_root(), &o.out)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_library_calls_receive_one_option_and_the_helper_is_excluded() {
        let o = parse_args(&[], Path::new("unused")).unwrap();
        let args = native::cargo_args();
        let build = library_args(&o, &args);
        let json = archive::with_json_messages(build.clone());
        let helper = super::super::helper_args(&o, &args);
        let mut tools = Library {
            expected: [build.clone(), json.clone()],
            flags: "-Zthreads=4\x1f-Cprofile-generate=pgo-fallback".into(),
            next: 0,
        };
        for (i, call) in [build, json].iter().enumerate() {
            assert!(tools.command("cargo", &helper, i).is_err());
            let cmd = tools.command("cargo", call, i).unwrap();
            assert!(cmd.get_args().any(|a| a == "--locked"));
            assert_eq!(cmd.get_args().any(|a| a == "json"), i == 1);
            assert!(cmd.get_envs().any(|(k, v)| k == "CARGO_ENCODED_RUSTFLAGS"
                && v == Some(std::ffi::OsStr::new(&tools.flags))));
            tools.next += 1;
        }
    }

    #[test]
    fn keeps_remaps_and_rejects_conflicting_flags() {
        let base = "-Zthreads=4\x1f--remap-path-prefix=C:/with space=a".to_owned()
            + &"\x1f--remap-path-prefix=path=b".repeat(3);
        let opt = "-Cprofile-generate";
        assert_eq!(encoded(&base, opt).unwrap(), format!("{base}\x1f{opt}"));
        for extra in [
            "",
            opt,
            "-Cprofile-use=bad",
            "-Zthreads=0",
            "-C",
            "profile-use=bad",
        ] {
            assert!(encoded(&format!("{base}\x1f{extra}"), opt).is_err());
        }
        assert!(encoded("-Zthreads=4", opt).is_err());
    }

    #[test]
    fn requires_the_dedicated_target_and_no_overrides() {
        let lab = repo_root().join("target/windows-pgo");
        let args = super::super::strs(&["--pgo-generate"]);
        assert!(option(&args, &lab.join("generate")).is_ok());
        assert!(option(&args, &lab.join("use")).is_err());
        assert!(option(&args, &repo_root().join("target")).is_err());
        let args = super::super::strs(&["--pgo-generate", "--out", "elsewhere"]);
        assert!(option(&args, &lab.join("generate")).is_err());
        let args = super::super::strs(&["--pgo-use", "../other"]);
        assert!(option(&args, &lab.join("use")).is_err());
    }
}
