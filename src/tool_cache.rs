//! What the cached answer of a tool program's probe (`--version`, or `cl /Bv`)
//! depends on: the files that running it reads, the other programs of its name
//! on the search path and, on macOS, the selected Xcode and toolchain. While
//! these stay as they were, the probe would print what it printed before, so
//! it need not run. A launcher's answer is never kept: it may run a compiler
//! that none of these show.
//!
//! Nothing here runs a process or reads forge's environment: the caller passes
//! the environment in as a [`Host`].

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{config::vocab::Os, deps::cache::nanos_since_epoch};

/// What `xcode-select -s` changes.
pub const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";

/// The compiler launchers that are programs of their own, not scripts.
const LAUNCHERS: [&str; 5] = ["ccache", "sccache", "distcc", "icecc", "buildcache"];

/// The surroundings a program is run in.
///
/// **[`os`](Host::os) is the system forge runs on** (`platform::host_os_arch`),
/// **never the target** (`project.platform.os`): it decides how programs are
/// looked up and whether an Xcode is selected, and neither changes in a cross
/// build.
#[derive(Debug, Clone, Copy)]
pub struct Host<'a> {
    /// The system forge runs on, not the one it builds for (see above).
    pub os: Os,
    /// The working directory of the commands.
    pub cwd: &'a Path,
    /// Forge's own current directory, only read on Windows.
    pub forge_cwd: &'a Path,
    /// Forge's own `PATH`.
    pub path: Option<&'a OsStr>,
    /// The `PATH` the command sets, if it overrides forge's.
    pub child_path: Option<&'a OsStr>,
    /// The directory of forge's executable, only read on Windows.
    pub app_dir: Option<&'a Path>,
    /// What `GetSystemDirectoryW` gives, only read on Windows.
    pub system_dir: Option<&'a Path>,
    /// What `GetWindowsDirectoryW` gives, only read on Windows.
    pub windows_dir: Option<&'a Path>,
    /// `DEVELOPER_DIR`, only read on macOS.
    pub developer_dir: Option<&'a str>,
    /// `TOOLCHAINS`, only read on macOS.
    pub toolchains: Option<&'a str>,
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
    /// `TOOLCHAINS`, which the `/usr/bin` launchers pick a toolchain by.
    pub toolchains: Option<String>,
    pub select_link: Option<PathBuf>,
}

/// What one program's identity depends on.
///
/// Not seen: a clang configuration file first created in one of the system or
/// user configuration directories clang was built with. Only the files the
/// probe output named are watched there; `forge clean --all` forces a new probe.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct ToolKey {
    /// The resolved binary first, then the files its probe output leads to,
    /// each once, in the output's order.
    pub files: Vec<(PathBuf, FileStamp)>,
    /// The other programs of the name further along the search, in its order:
    /// what runs may be a launcher that runs one of them.
    pub others: Vec<(PathBuf, FileStamp)>,
    /// `Some` exactly on macOS.
    pub xcode: Option<Xcode>,
}

/// The file that running `program` starts, symlinks followed; `None` if there
/// is none.
///
/// The key must stamp the file that runs, so this mirrors how
/// `std::process::Command` picks it, as of std 1.100.1.
pub fn resolve(program: &str, host: &Host) -> Option<PathBuf> {
    canonical_file(search(program, host).first()?)
}

/// What the search for `program` takes, in its order: the first is what runs.
fn search(program: &str, host: &Host) -> Vec<PathBuf> {
    if host.os == Os::Windows {
        find_on_windows(program, host)
    } else {
        find_on_unix(program, host)
    }
}

/// The file behind `path`, symlinks followed.
fn canonical_file(path: &Path) -> Option<PathBuf> {
    let file = fs::canonicalize(path).ok()?;
    file.is_file().then_some(file)
}

/// The file that runs as `program`, then the others that its search finds
/// further along, each once, as they are now. `None` if nothing runs, or if
/// one of them cannot be told.
pub(crate) fn found_programs(program: &str, host: &Host) -> Option<Vec<(PathBuf, FileStamp)>> {
    let found = search(program, host);
    let (first, later) = found.split_first()?;
    let mut files = vec![canonical_file(first)?];
    for file in later.iter().filter_map(|path| canonical_file(path)) {
        if !files.contains(&file) {
            files.push(file);
        }
    }
    stamped(files)
}

fn stamped(files: Vec<PathBuf>) -> Option<Vec<(PathBuf, FileStamp)>> {
    files
        .into_iter()
        .map(|path| FileStamp::of(&path).map(|stamp| (path, stamp)))
        .collect()
}

/// Whether `binary` may run a compiler that no part of a key would show: it is
/// a script or a known launcher. A file that cannot be read may be either.
fn is_launcher(binary: &Path) -> bool {
    let known = binary
        .file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|stem| LAUNCHERS.iter().any(|name| stem.eq_ignore_ascii_case(name)));
    let mut start = [0; 2];
    known
        || match File::open(binary).and_then(|mut file| file.read_exact(&mut start)) {
            Ok(()) => start == *b"#!",
            // too short to be a script
            Err(e) => e.kind() != ErrorKind::UnexpectedEof,
        }
}

/// std's `sys/process/unix/unix.rs` (`Command::posix_spawn` and `do_exec`)
/// changes to the command's directory and leaves the lookup to `posix_spawnp`
/// or `execvp`, which use the command's `PATH` if it sets one.
fn find_on_unix(program: &str, host: &Host) -> Vec<PathBuf> {
    if program.contains('/') {
        let given = Some(host.cwd.join(program));
        return given.into_iter().filter(|file| executable(file)).collect();
    }
    host.child_path
        .or(host.path)
        .into_iter()
        .flat_map(std::env::split_paths)
        // an empty entry is the working directory
        .map(|dir| host.cwd.join(dir).join(program))
        .filter(|file| executable(file))
        .collect()
}

/// Whether `path` is a file that may be executed: the search passes over the
/// others.
fn executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

/// `resolve_exe` and `search_paths` in std's `sys/process/windows.rs`.
/// `PATHEXT` plays no part, and whatever is relative starts at forge's own
/// directory, not the command's.
fn find_on_windows(program: &str, host: &Host) -> Vec<PathBuf> {
    const SEPARATORS: [char; 2] = ['/', '\\'];
    // std asks only whether there is something of that name, link or not
    let exists = |path: &PathBuf| path.symlink_metadata().is_ok();
    if program.is_empty() || program.ends_with(SEPARATORS) {
        return Vec::new();
    }
    if program.contains(SEPARATORS) {
        let given = host.forge_cwd.join(program);
        if program.to_ascii_lowercase().ends_with(".exe") {
            return vec![given];
        }
        let with_exe = host.forge_cwd.join(format!("{program}.exe"));
        return vec![if exists(&with_exe) { with_exe } else { given }];
    }
    let file = if program.contains('.') {
        program.to_string()
    } else {
        format!("{program}.exe")
    };
    let entries = |paths: Option<&OsStr>| {
        paths
            .into_iter()
            .flat_map(std::env::split_paths)
            .filter(|dir| !dir.as_os_str().is_empty())
            .collect::<Vec<_>>()
    };
    let own = [host.app_dir, host.system_dir, host.windows_dir];
    entries(host.child_path)
        .into_iter()
        .chain(own.into_iter().flatten().map(Path::to_path_buf))
        .chain(entries(host.path))
        .map(|dir| host.forge_cwd.join(dir).join(&file))
        .filter(exists)
        .collect()
}

/// The files that decide what `probe_output` says about `binary`, which was
/// run as `program`: the binary, the configuration files the output names and,
/// for clang (the output has an `InstalledDir`), in that directory:
///
/// - the binary of the same name and the clang driver, which is what a launcher
///   runs;
/// - the configuration files clang would read there, present or not. Clang
///   names them after the target and after the way it is run: `clang++` reads
///   `clang++.cfg` even as a link to `clang`, and `cc` reads `clang.cfg` or
///   else `cc.cfg`.
fn files_read(binary: &Path, program: &str, probe_output: &str, host: &Host) -> Vec<PathBuf> {
    let driver = if host.os == Os::Windows {
        "clang.exe"
    } else {
        "clang"
    };
    let triple = probe_output
        .lines()
        .find_map(|line| line.strip_prefix("Target:"))
        .map(str::trim);
    let stem = |path| Path::new(path).file_stem().and_then(OsStr::to_str);
    let names = [
        stem(binary.as_os_str()),
        stem(OsStr::new(program)),
        Some("clang"),
        Some("clang++"),
    ];

    let mut files = vec![binary.to_path_buf()];
    let mut add = |file: PathBuf| {
        if !files.contains(&file) {
            files.push(file);
        }
    };
    for line in probe_output.lines() {
        if let Some(dir) = line.strip_prefix("InstalledDir:") {
            let dir = host.cwd.join(dir.trim());
            if let Some(name) = binary.file_name() {
                add(dir.join(name));
            }
            add(dir.join(driver));
            if let Some(triple) = triple {
                add(dir.join(format!("{triple}.cfg")));
            }
            for name in names.into_iter().flatten() {
                add(dir.join(format!("{name}.cfg")));
                if let Some(triple) = triple {
                    add(dir.join(format!("{triple}-{name}.cfg")));
                }
            }
        } else if let Some(file) = line.strip_prefix("Configuration file:") {
            add(host.cwd.join(file.trim()));
        }
    }
    files
}

fn xcode(host: &Host) -> Option<Xcode> {
    (host.os == Os::Macos).then(|| Xcode {
        developer_dir: host.developer_dir.map(str::to_string),
        toolchains: host.toolchains.map(str::to_string),
        select_link: host.xcode_link.map(Path::to_path_buf),
    })
}

impl ToolKey {
    /// The key of `program`, whose probe printed `probe_output`. `None` if it
    /// cannot be cached, as when it is a launcher.
    pub fn new(program: &str, probe_output: &str, host: &Host) -> Option<ToolKey> {
        let mut found = found_programs(program, host)?;
        let others = found.split_off(1);
        let (binary, _) = found.first()?;
        if is_launcher(binary) {
            return None;
        }
        let files = stamped(files_read(binary, program, probe_output, host))?;
        Some(ToolKey {
            files,
            others,
            xcode: xcode(host),
        })
    }

    /// Whether everything is still as it was: `program` resolves to the same
    /// binary, the same others of its name follow it, no file has changed and,
    /// on macOS, the same Xcode and toolchain are selected.
    pub fn holds(&self, program: &str, host: &Host) -> bool {
        let Some(found) = found_programs(program, host) else {
            return false;
        };
        let Some((binary, others)) = found.split_first() else {
            return false;
        };
        self.files.first() == Some(binary)
            && self.others == others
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
            forge_cwd: cwd,
            path: Some(path),
            child_path: None,
            app_dir: None,
            system_dir: None,
            windows_dir: None,
            developer_dir: None,
            toolchains: None,
            xcode_link: None,
        }
    }

    fn paths(key: &ToolKey) -> Vec<&Path> {
        key.files.iter().map(|(path, _)| path.as_path()).collect()
    }

    /// The files stamped for `InstalledDir: <dir>`: the binary's name, the
    /// driver and the configuration files of each of `cfg_names`.
    fn beside(dir: &Path, driver: &str, name: &str, cfg_names: &[&str]) -> Vec<PathBuf> {
        let triple = "x86_64-pc-linux-gnu";
        let mut files = vec![dir.join(name)];
        if driver != name {
            files.push(dir.join(driver));
        }
        files.push(dir.join(format!("{triple}.cfg")));
        for cfg in cfg_names {
            files.push(dir.join(format!("{cfg}.cfg")));
            files.push(dir.join(format!("{triple}-{cfg}.cfg")));
        }
        files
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
    fn windows_searches_in_the_order_of_std() {
        let (_t, root) = temp();
        let dirs = ["child", "app", "system", "windows", "parent"].map(|d| root.join(d));
        for dir in &dirs {
            tool(&dir.join("clang.exe"), "");
        }
        let [child, app, system, windows, parent] = &dirs;
        let child_path = search(&[child]);
        let path = search(&[parent]);
        let all = Host {
            child_path: Some(&child_path),
            app_dir: Some(app),
            system_dir: Some(system),
            windows_dir: Some(windows),
            ..host(Os::Windows, &root, &path)
        };
        for dir in &dirs {
            let next = dir.join("clang.exe");
            assert_eq!(resolve("clang", &all), Some(next.clone()));
            fs::remove_file(next).unwrap();
        }
        assert_eq!(resolve("clang", &all), None);
    }

    #[test]
    fn windows_appends_only_exe_and_only_to_a_name_without_a_dot() {
        let (_t, root) = temp();
        for file in ["a/clang", "a/clang.cmd", "a/gcc-13.2.exe"] {
            tool(&root.join(file), "");
        }
        for file in ["b/clang.exe", "b/gcc-13.2", "b/cl.exe"] {
            tool(&root.join(file), "");
        }
        let path = search(&[&root.join("a"), &root.join("b")]);
        let windows = host(Os::Windows, &root, &path);
        assert_eq!(resolve("clang", &windows), Some(root.join("b/clang.exe")));
        assert_eq!(
            resolve("clang.cmd", &windows),
            Some(root.join("a/clang.cmd"))
        );
        assert_eq!(resolve("gcc-13.2", &windows), Some(root.join("b/gcc-13.2")));
        assert_eq!(resolve("cl.exe", &windows), Some(root.join("b/cl.exe")));
    }

    /// std looks only for something of that name, and then fails to run it.
    #[test]
    fn windows_stops_at_a_directory_of_that_name() {
        let (_t, root) = temp();
        fs::create_dir_all(root.join("a/clang.exe")).unwrap();
        tool(&root.join("b/clang.exe"), "");
        let path = search(&[&root.join("a"), &root.join("b")]);
        assert_eq!(resolve("clang", &host(Os::Windows, &root, &path)), None);
    }

    #[test]
    fn windows_paths_start_at_the_directory_forge_is_in() {
        let (_t, root) = temp();
        for dir in ["project", "shell"] {
            for file in ["tools/cc.exe", "tools/bare", "tools/both", "tools/both.exe"] {
                tool(&root.join(dir).join(file), "");
            }
            tool(&root.join(dir).join("bin/clang.exe"), "");
        }
        let project = root.join("project");
        let shell = root.join("shell");
        let path = search(&[Path::new("bin")]);
        let windows = Host {
            forge_cwd: &shell,
            ..host(Os::Windows, &project, &path)
        };
        for (program, file) in [
            ("tools/cc", "tools/cc.exe"),
            ("tools/cc.EXE", "tools/cc.EXE"),
            ("tools/bare", "tools/bare"),
            ("tools/both", "tools/both.exe"),
            ("clang", "bin/clang.exe"),
        ] {
            // `.EXE` names the file only where case does not count
            if program.ends_with("EXE") && !shell.join(file).exists() {
                assert_eq!(resolve(program, &windows), None);
                continue;
            }
            let found = resolve(program, &windows).unwrap();
            assert!(found.starts_with(&shell), "{program}: {found:?}");
            assert_eq!(found, shell.join(file).canonicalize().unwrap(), "{program}");
        }
        assert_eq!(resolve("tools/", &windows), None);
    }

    #[test]
    fn an_empty_path_entry_is_the_working_directory_except_on_windows() {
        let (_t, root) = temp();
        tool(&root.join("clang"), "");
        tool(&root.join("clang.exe"), "");
        tool(&root.join("bin/clang"), "");
        tool(&root.join("bin/clang.exe"), "");
        let path = search(&[Path::new(""), &root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(resolve("clang", &linux), Some(root.join("clang")));
        let windows = host(Os::Windows, &root, &path);
        assert_eq!(resolve("clang", &windows), Some(root.join("bin/clang.exe")));
    }

    #[test]
    fn the_path_of_the_command_replaces_forges_own() {
        let (_t, root) = temp();
        tool(&root.join("own/clang"), "");
        tool(&root.join("set/clang"), "");
        let own = search(&[&root.join("own")]);
        let set = search(&[&root.join("set")]);
        let linux = Host {
            child_path: Some(&set),
            ..host(Os::Linux, &root, &own)
        };
        assert_eq!(resolve("clang", &linux), Some(root.join("set/clang")));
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
        let mut expected = vec![root.join("llvm/clang")];
        expected.extend(beside(&installed, "clang", "clang", &["clang", "clang++"]));
        assert_eq!(paths(&key), expected);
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
        let mut expected = vec![root.join("bin/clang")];
        let real = root.join("real");
        expected.extend(beside(&real, "clang", "clang", &["clang", "clang++"]));
        expected.extend([system, user]);
        assert_eq!(paths(&key), expected);
        assert!(matches!(
            key.files[1].1,
            FileStamp::Present { size: 12, .. }
        ));
        assert_eq!(key.files.last().unwrap().1, FileStamp::Missing);
    }

    #[test]
    fn the_clang_behind_another_name_is_stamped_too() {
        let (_t, root) = temp();
        tool(&root.join("bin/cc"), "");
        tool(&root.join("real/clang"), "old");
        let path = search(&[&root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        let real = root.join("real");
        let key = ToolKey::new("cc", &clang_output(&real, &[]), &linux).unwrap();
        let mut expected = vec![root.join("bin/cc")];
        expected.extend(beside(&real, "clang", "cc", &["cc", "clang", "clang++"]));
        assert_eq!(paths(&key), expected);
        assert!(key.holds("cc", &linux));
        tool(&root.join("real/clang"), "newer");
        assert!(!key.holds("cc", &linux));
    }

    #[test]
    fn on_windows_the_driver_is_clang_exe() {
        let (_t, root) = temp();
        tool(&root.join("bin/clang.exe"), "");
        let path = search(&[&root.join("bin")]);
        let windows = host(Os::Windows, &root, &path);
        let dir = root.join("bin");
        let key = ToolKey::new("clang", &clang_output(&dir, &[]), &windows).unwrap();
        // the binary, the one in `InstalledDir` and the driver are one file
        let mut expected = vec![dir.join("clang.exe")];
        expected.extend(beside(&dir, "x", "x", &["clang", "clang++"]).split_off(1));
        assert_eq!(paths(&key), expected);
    }

    #[test]
    fn a_configuration_file_beside_the_compiler_makes_the_key_stale_when_created() {
        let (_t, root) = temp();
        tool(&root.join("llvm/clang"), "");
        // run by another name, as `clang++` and `c++` are
        tool(&root.join("bin/c++"), "");
        let path = search(&[&root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        let dir = root.join("llvm");
        let key = ToolKey::new("c++", &clang_output(&dir, &[]), &linux).unwrap();
        let triple = "x86_64-pc-linux-gnu";
        for name in ["c++", "clang", "clang++"] {
            for cfg in [format!("{name}.cfg"), format!("{triple}-{name}.cfg")] {
                assert!(key.holds("c++", &linux));
                fs::write(dir.join(&cfg), "").unwrap();
                assert!(!key.holds("c++", &linux), "{cfg}");
                fs::remove_file(dir.join(&cfg)).unwrap();
            }
        }
        fs::write(dir.join(format!("{triple}.cfg")), "").unwrap();
        assert!(!key.holds("c++", &linux));
    }

    #[test]
    fn without_a_target_line_no_file_is_named_after_the_target() {
        let (_t, root) = temp();
        tool(&root.join("clang"), "");
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        let output = format!(
            "InstalledDir: {}
",
            root.display()
        );
        let key = ToolKey::new("clang", &output, &linux).unwrap();
        assert_eq!(
            paths(&key),
            ["clang", "clang.cfg", "clang++.cfg"].map(|f| root.join(f))
        );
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
        tool(&root.join("cc.exe"), "");
        let path = search(&[&root]);
        for os in [Os::Linux, Os::Windows, Os::Bsd] {
            let before = xcode(host(os, &root, &path), "/a", "/b");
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
                toolchains: None,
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
        let chosen = Host {
            toolchains: Some("swift-latest"),
            ..mac
        };
        assert!(!key.holds("cc", &chosen));
        let with = ToolKey::new("cc", "", &chosen).unwrap();
        assert!(with.holds("cc", &chosen));
        assert!(!with.holds("cc", &mac), "unset is not the same");
        let other = Host {
            toolchains: Some("other"),
            ..mac
        };
        assert!(!with.holds("cc", &other));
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
    fn a_script_has_no_key() {
        let (_t, root) = temp();
        tool(&root.join("gcc"), "#!/bin/sh\nexec /opt/gcc \"$@\"\n");
        tool(&root.join("short"), "#");
        tool(&root.join("comment"), "# not one");
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(ToolKey::new("gcc", "", &linux), None);
        assert!(ToolKey::new("short", "", &linux).is_some());
        assert!(ToolKey::new("comment", "", &linux).is_some());
    }

    #[test]
    fn a_known_launcher_has_no_key() {
        let (_t, root) = temp();
        for name in [
            "ccache",
            "sccache",
            "distcc",
            "icecc",
            "buildcache",
            "CCache",
        ] {
            let file = format!("{name}.exe");
            tool(&root.join(&file), "a program");
            let path = search(&[&root]);
            let windows = host(Os::Windows, &root, &path);
            assert!(resolve(&file, &windows).is_some(), "{name}");
            assert_eq!(ToolKey::new(&file, "", &windows), None, "{name}");
        }
        tool(&root.join("ccache"), "a program");
        tool(&root.join("ccache-gcc"), "a program");
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(ToolKey::new("ccache", "", &linux), None);
        assert!(ToolKey::new("ccache-gcc", "", &linux).is_some());
    }

    /// As `/usr/lib/ccache/gcc` is.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_launcher_has_no_key() {
        let (_t, root) = temp();
        tool(&root.join("bin/ccache"), "a program");
        fs::create_dir_all(root.join("lib")).unwrap();
        std::os::unix::fs::symlink(root.join("bin/ccache"), root.join("lib/gcc")).unwrap();
        let path = search(&[&root.join("lib")]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(resolve("gcc", &linux), Some(root.join("bin/ccache")));
        assert_eq!(ToolKey::new("gcc", "", &linux), None);
    }

    /// A launcher may run the next program of its name on the search path.
    #[test]
    fn a_program_of_the_same_name_further_along_is_part_of_the_key() {
        let (_t, root) = temp();
        let dirs = ["a", "b", "c"].map(|d| root.join(d));
        let [a, b, c] = &dirs;
        tool(&a.join("gcc"), "launcher");
        tool(&b.join("gcc"), "compiler");
        let path = search(&[a, b, c]);
        let linux = host(Os::Linux, &root, &path);
        let key = ToolKey::new("gcc", "", &linux).unwrap();
        assert!(key.holds("gcc", &linux));
        tool(&b.join("gcc"), "a newer compiler");
        assert!(!key.holds("gcc", &linux), "changed");

        let key = ToolKey::new("gcc", "", &linux).unwrap();
        tool(&c.join("gcc"), "another");
        assert!(!key.holds("gcc", &linux), "appeared");

        let key = ToolKey::new("gcc", "", &linux).unwrap();
        fs::remove_file(b.join("gcc")).unwrap();
        assert!(!key.holds("gcc", &linux), "gone");
    }

    #[test]
    fn windows_looks_further_along_every_place_std_searches() {
        let (_t, root) = temp();
        let dirs = ["child", "app", "system", "windows", "parent"].map(|d| root.join(d));
        for dir in &dirs {
            tool(&dir.join("clang.exe"), "");
        }
        let [child, app, system, windows, parent] = &dirs;
        let child_path = search(&[child]);
        let path = search(&[parent]);
        let all = Host {
            child_path: Some(&child_path),
            app_dir: Some(app),
            system_dir: Some(system),
            windows_dir: Some(windows),
            ..host(Os::Windows, &root, &path)
        };
        for dir in &dirs[1..] {
            let key = ToolKey::new("clang", "", &all).unwrap();
            assert!(key.holds("clang", &all));
            tool(&dir.join("clang.exe"), "changed");
            assert!(!key.holds("clang", &all), "{dir:?}");
        }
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
