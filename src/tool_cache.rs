//! What a tool program's cached identity (see
//! `fingerprint::compiler_identity`) depends on: the files that running it
//! reads and, on macOS, the selected Xcode. While these stay as they were, the
//! probe would print what it printed before, so it need not run.
//!
//! Nothing here runs a process or reads forge's environment: the caller passes
//! the environment in as a [`Host`].

use std::{
    ffi::OsStr,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{config::vocab::Os, deps::cache::nanos_since_epoch};

/// What `xcode-select -s` changes.
pub const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";

/// What Windows uses when `PATHEXT` is unset.
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// The surroundings a program is run in.
#[derive(Debug, Clone, Copy)]
pub struct Host<'a> {
    /// The system forge runs on, not the one it builds for.
    pub os: Os,
    /// The working directory of the commands.
    pub cwd: &'a Path,
    /// `PATH`.
    pub path: Option<&'a OsStr>,
    /// `PATHEXT`, only read on Windows.
    pub pathext: Option<&'a str>,
    /// `DEVELOPER_DIR`, only read on macOS.
    pub developer_dir: Option<&'a str>,
    /// The target of [`XCODE_SELECT_LINK`], only read on macOS.
    pub xcode_link: Option<&'a Path>,
}

/// A file's size and modification time, or that there is none.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub enum FileStamp {
    Missing,
    Present { size: u64, mtime_ns: i128 },
}

impl FileStamp {
    /// What `path` is like now; `None` if that cannot be told, as a change
    /// could then not be seen.
    pub fn of(path: &Path) -> Option<FileStamp> {
        match fs::metadata(path) {
            Ok(meta) => Some(FileStamp::Present {
                size: meta.len(),
                mtime_ns: nanos_since_epoch(meta.modified().ok()?),
            }),
            // `NotADirectory`: a file where a folder of the path should be
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                Some(FileStamp::Missing)
            }
            Err(_) => None,
        }
    }
}

/// The Xcode that the macOS tool shims run.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Xcode {
    pub developer_dir: Option<String>,
    pub select_link: Option<PathBuf>,
}

/// What one program's identity depends on.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct ToolKey {
    /// The resolved binary first, then the files its probe output names, in
    /// the order it names them.
    pub files: Vec<(PathBuf, FileStamp)>,
    /// `Some` exactly on macOS.
    pub xcode: Option<Xcode>,
}

/// The file that running `program` starts, symlinks followed: a path relative
/// to the working directory, or else the first match on `PATH`. `None` if
/// there is none.
pub fn resolve(program: &str, host: &Host) -> Option<PathBuf> {
    let windows = host.os == Os::Windows;
    let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
    let found = if program.contains(separators) {
        first_program(host.cwd.join(program), host)
    } else {
        std::env::split_paths(host.path?)
            // Windows skips empty entries; elsewhere one is the working directory
            .filter(|dir| !(windows && dir.as_os_str().is_empty()))
            .find_map(|dir| first_program(host.cwd.join(dir).join(program), host))
    };
    fs::canonicalize(found?).ok()
}

/// `name` itself or, on Windows, else `name` with an extension of `PATHEXT`:
/// whichever is first a file that can be run.
fn first_program(name: PathBuf, host: &Host) -> Option<PathBuf> {
    if runnable(&name, host.os) {
        return Some(name);
    }
    if host.os != Os::Windows {
        return None;
    }
    host.pathext
        .unwrap_or(DEFAULT_PATHEXT)
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| {
            let mut file = name.clone().into_os_string();
            file.push(extension);
            PathBuf::from(file)
        })
        .find(|file| runnable(file, host.os))
}

/// Whether `path` is a file and, where files say so, an executable one: the
/// system passes over the others when it searches `PATH`.
fn runnable(path: &Path, os: Os) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    if os != Os::Windows {
        use std::os::unix::fs::PermissionsExt as _;
        return meta.is_file() && meta.permissions().mode() & 0o111 != 0;
    }
    #[cfg(not(unix))]
    let _ = os;
    meta.is_file()
}

/// The files `probe_output` says the compiler `binary` reads: itself in
/// clang's `InstalledDir` (what a launcher runs) and clang's configuration
/// files.
fn named_files<'a>(
    binary: &'a Path,
    probe_output: &'a str,
    cwd: &'a Path,
) -> impl Iterator<Item = PathBuf> + 'a {
    probe_output.lines().filter_map(move |line| {
        if let Some(dir) = line.strip_prefix("InstalledDir:") {
            Some(cwd.join(dir.trim()).join(binary.file_name()?))
        } else {
            let file = line.strip_prefix("Configuration file:")?;
            Some(cwd.join(file.trim()))
        }
    })
}

fn xcode(host: &Host) -> Option<Xcode> {
    (host.os == Os::Macos).then(|| Xcode {
        developer_dir: host.developer_dir.map(str::to_string),
        select_link: host.xcode_link.map(Path::to_path_buf),
    })
}

impl ToolKey {
    /// The key of `program`, whose probe printed `probe_output`. `None` if it
    /// cannot be cached.
    pub fn new(program: &str, probe_output: &str, host: &Host) -> Option<ToolKey> {
        let binary = resolve(program, host)?;
        let files = std::iter::once(binary.clone())
            .chain(named_files(&binary, probe_output, host.cwd))
            .map(|path| FileStamp::of(&path).map(|stamp| (path, stamp)))
            .collect::<Option<_>>()?;
        Some(ToolKey {
            files,
            xcode: xcode(host),
        })
    }

    /// Whether everything is still as it was: `program` resolves to the same
    /// binary, no file has changed and, on macOS, the same Xcode is selected.
    pub fn holds(&self, program: &str, host: &Host) -> bool {
        let Some(binary) = resolve(program, host) else {
            return false;
        };
        self.files.first().is_some_and(|(path, _)| *path == binary)
            && self.xcode == xcode(host)
            && self
                .files
                .iter()
                .all(|(path, stamp)| FileStamp::of(path).as_ref() == Some(stamp))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        fs::File,
        time::{Duration, SystemTime},
    };

    /// A temporary directory, by its canonical path.
    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        (dir, root)
    }

    /// Writes an executable file.
    fn tool(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        #[cfg(unix)]
        set_mode(path, 0o755);
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn search(dirs: &[&Path]) -> OsString {
        std::env::join_paths(dirs).unwrap()
    }

    fn host<'a>(os: Os, cwd: &'a Path, path: &'a OsStr) -> Host<'a> {
        Host {
            os,
            cwd,
            path: Some(path),
            pathext: None,
            developer_dir: None,
            xcode_link: None,
        }
    }

    fn paths(key: &ToolKey) -> Vec<&Path> {
        key.files.iter().map(|(path, _)| path.as_path()).collect()
    }

    /// `clang --version`, with the given directory and configuration files.
    fn clang_output(dir: &Path, configs: &[&Path]) -> String {
        let mut out = format!(
            "clang++\nUbuntu clang version 18.1.3 (1ubuntu1)\r\n\
             Target: x86_64-pc-linux-gnu\r\nThread model: posix\r\n\
             InstalledDir: {}\r\n",
            dir.display()
        );
        for config in configs {
            out += &format!("Configuration file: {}\r\n", config.display());
        }
        out
    }

    #[test]
    fn path_entries_are_searched_in_order() {
        let (_t, root) = temp();
        tool(&root.join("b/clang"), "b");
        tool(&root.join("c/clang"), "c");
        fs::create_dir_all(root.join("a/clang")).unwrap(); // a directory is no program
        let path = search(&[&root.join("a"), &root.join("b"), &root.join("c")]);
        let found = resolve("clang", &host(Os::Linux, &root, &path));
        assert_eq!(found, Some(root.join("b/clang")));
    }

    #[test]
    fn relative_path_entries_start_at_the_working_directory() {
        let (_t, root) = temp();
        tool(&root.join("bin/clang"), "");
        let path = search(&[Path::new("bin")]);
        let found = resolve("clang", &host(Os::Linux, &root, &path));
        assert_eq!(found, Some(root.join("bin/clang")));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_executed_is_passed_over() {
        let (_t, root) = temp();
        tool(&root.join("a/clang"), "");
        set_mode(&root.join("a/clang"), 0o644);
        tool(&root.join("b/clang"), "");
        let path = search(&[&root.join("a"), &root.join("b")]);
        let found = resolve("clang", &host(Os::Linux, &root, &path));
        assert_eq!(found, Some(root.join("b/clang")));
    }

    #[test]
    fn windows_tries_the_name_then_each_pathext_extension() {
        let (_t, root) = temp();
        tool(&root.join("a/clang.EXE"), "");
        tool(&root.join("a/gcc.cmd"), "");
        tool(&root.join("a/cl.exe"), "");
        let path = search(&[&root.join("a")]);
        let windows = host(Os::Windows, &root, &path);
        assert_eq!(resolve("clang", &windows), Some(root.join("a/clang.EXE")));
        assert_eq!(resolve("cl.exe", &windows), Some(root.join("a/cl.exe")));
        let custom = Host {
            pathext: Some(".bat;;.cmd"),
            ..windows
        };
        assert_eq!(resolve("gcc", &custom), Some(root.join("a/gcc.cmd")));
        assert_eq!(resolve("clang", &host(Os::Linux, &root, &path)), None);
    }

    #[test]
    fn a_program_with_a_separator_is_relative_to_the_working_directory() {
        let (_t, root) = temp();
        tool(&root.join("tools/cc"), "");
        tool(&root.join("elsewhere/tools/cc"), "");
        let path = search(&[&root.join("elsewhere")]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(resolve("tools/cc", &linux), Some(root.join("tools/cc")));
        assert_eq!(resolve("./tools/cc", &linux), Some(root.join("tools/cc")));
        assert_eq!(resolve("tools/missing", &linux), None);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_followed_and_the_real_name_is_looked_up_in_installed_dir() {
        let (_t, root) = temp();
        tool(&root.join("llvm/clang"), "");
        fs::create_dir_all(root.join("bin")).unwrap();
        std::os::unix::fs::symlink(root.join("llvm/clang"), root.join("bin/clang++")).unwrap();
        let path = search(&[&root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(resolve("clang++", &linux), Some(root.join("llvm/clang")));

        let installed = root.join("shim");
        let key = ToolKey::new("clang++", &clang_output(&installed, &[]), &linux).unwrap();
        assert_eq!(
            paths(&key),
            [root.join("llvm/clang"), installed.join("clang")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_retargeted_symlink_makes_the_key_stale() {
        let (_t, root) = temp();
        tool(&root.join("gcc-12"), "");
        tool(&root.join("gcc-13"), "");
        let link = root.join("cc");
        std::os::unix::fs::symlink(root.join("gcc-12"), &link).unwrap();
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        let key = ToolKey::new("cc", "", &linux).unwrap();
        assert!(key.holds("cc", &linux));
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(root.join("gcc-13"), &link).unwrap();
        assert!(!key.holds("cc", &linux));
    }

    #[test]
    fn a_program_that_cannot_be_resolved_has_no_key() {
        let (_t, root) = temp();
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(resolve("clang", &linux), None);
        assert_eq!(ToolKey::new("clang", "", &linux), None);
        let unset = Host {
            path: None,
            ..linux
        };
        assert_eq!(resolve("clang", &unset), None);
    }

    #[test]
    fn clang_output_names_more_files() {
        let (_t, root) = temp();
        tool(&root.join("bin/clang"), "launcher");
        tool(&root.join("real/clang"), "the compiler");
        let system = root.join("etc/system.cfg");
        tool(&system, "-O2");
        let user = root.join("home/absent.cfg");
        let path = search(&[&root.join("bin")]);
        let output = clang_output(&root.join("real"), &[&system, &user]);
        let key = ToolKey::new("clang", &output, &host(Os::Linux, &root, &path)).unwrap();
        assert_eq!(
            paths(&key),
            [
                root.join("bin/clang"),
                root.join("real/clang"),
                system,
                user
            ]
        );
        assert!(matches!(
            key.files[1].1,
            FileStamp::Present { size: 12, .. }
        ));
        assert_eq!(key.files[3].1, FileStamp::Missing);
    }

    #[test]
    fn gcc_output_names_nothing_more() {
        let (_t, root) = temp();
        tool(&root.join("gcc"), "");
        let path = search(&[&root]);
        let output = "gcc\ngcc (Ubuntu 13.3.0-6ubuntu2~24.04) 13.3.0\n\
                      Copyright (C) 2023 Free Software Foundation, Inc.\n";
        let key = ToolKey::new("gcc", output, &host(Os::Linux, &root, &path)).unwrap();
        assert_eq!(paths(&key), [root.join("gcc")]);
        assert_eq!(key.xcode, None);
    }

    fn xcode<'a>(base: Host<'a>, developer_dir: &'a str, link: &'a str) -> Host<'a> {
        Host {
            developer_dir: Some(developer_dir),
            xcode_link: Some(Path::new(link)),
            ..base
        }
    }

    #[test]
    fn the_selected_xcode_counts_only_on_macos() {
        let (_t, root) = temp();
        tool(&root.join("cc"), "");
        let path = search(&[&root]);
        for os in [Os::Linux, Os::Windows, Os::Bsd] {
            let before = xcode(host(os, &root, &path), "/a", "/b");
            // `cc` with no extension is found "as given" on Windows too
            let key = ToolKey::new("cc", "", &before).unwrap();
            assert_eq!(key.xcode, None, "{os:?}");
            assert!(key.holds("cc", &xcode(before, "/c", "/d")), "{os:?}");
        }
        let mac = xcode(host(Os::Macos, &root, &path), "/a", "/b");
        let key = ToolKey::new("cc", "", &mac).unwrap();
        assert_eq!(
            key.xcode,
            Some(Xcode {
                developer_dir: Some("/a".into()),
                select_link: Some("/b".into()),
            })
        );
    }

    #[test]
    fn a_changed_xcode_selection_makes_the_key_stale() {
        let (_t, root) = temp();
        tool(&root.join("cc"), "");
        let path = search(&[&root]);
        let mac = xcode(host(Os::Macos, &root, &path), "/a", "/b");
        let key = ToolKey::new("cc", "", &mac).unwrap();
        assert!(key.holds("cc", &mac));
        assert!(!key.holds("cc", &xcode(mac, "/other", "/b")));
        assert!(!key.holds("cc", &xcode(mac, "/a", "/other")));
        let unset = Host {
            developer_dir: None,
            ..mac
        };
        assert!(!key.holds("cc", &unset));
        let unlinked = Host {
            xcode_link: None,
            ..mac
        };
        assert!(!key.holds("cc", &unlinked));
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    #[test]
    fn a_changed_file_makes_the_key_stale() {
        let (_t, root) = temp();
        let binary = root.join("bin/clang");
        let config = root.join("clang.cfg");
        let installed = root.join("real/clang");
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let reset = || {
            for file in [&binary, &config, &installed] {
                tool(file, "old");
                set_mtime(file, then);
            }
        };
        reset();
        let path = search(&[&root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        let output = clang_output(&root.join("real"), &[&config]);
        let key = ToolKey::new("clang", &output, &linux).unwrap();
        assert!(key.holds("clang", &linux));

        for file in [&binary, &config, &installed] {
            // the size, at the same time
            fs::write(file, "longer").unwrap();
            set_mtime(file, then);
            assert!(!key.holds("clang", &linux), "size of {file:?}");
            reset();
            assert!(key.holds("clang", &linux));
            // the time, by a nanosecond-scale step the filesystem keeps
            set_mtime(file, then + Duration::from_micros(1));
            assert!(!key.holds("clang", &linux), "time of {file:?}");
            reset();
            fs::remove_file(file).unwrap();
            assert!(!key.holds("clang", &linux), "removal of {file:?}");
            reset();
        }
    }

    #[test]
    fn a_file_that_appears_makes_the_key_stale() {
        let (_t, root) = temp();
        tool(&root.join("clang"), "");
        let config = root.join("later.cfg");
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        let output = clang_output(&root, &[&config]);
        let key = ToolKey::new("clang", &output, &linux).unwrap();
        assert!(key.holds("clang", &linux));
        fs::write(&config, "").unwrap();
        assert!(!key.holds("clang", &linux));
    }

    #[test]
    fn a_program_found_elsewhere_makes_the_key_stale() {
        let (_t, root) = temp();
        tool(&root.join("new/clang"), "");
        tool(&root.join("old/clang"), "");
        let old = search(&[&root.join("old")]);
        let both = search(&[&root.join("new"), &root.join("old")]);
        let key = ToolKey::new("clang", "", &host(Os::Linux, &root, &old)).unwrap();
        assert!(!key.holds("clang", &host(Os::Linux, &root, &both)));
        let none = search(&[&root.join("none")]);
        assert!(!key.holds("clang", &host(Os::Linux, &root, &none)));
    }
}
