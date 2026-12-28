//! What the cached answer of a tool program's probe (`--version`, or `cl /Bv`)
//! depends on: the files that running it reads, the variables that change what
//! clang prints and, on macOS, the selected Xcode and toolchain. While these
//! stay as they were, the probe would print what it printed before, so it need
//! not run. A launcher's answer is never kept: it may run a compiler that none
//! of these show.
//!
//! Nothing here runs a process or reads forge's environment: the caller passes
//! the environment in as a [`Host`].

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::config::vocab::Os;

/// What `xcode-select -s` changes.
pub const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";

/// The compiler launchers known by name, without extension: the caches and
/// distributors, the MPI wrappers (Open MPI's all link to `opal_wrapper`), and
/// what picks a version of another program (`/snap/bin`, mise's shims and
/// Swiftly's `clang` link to these).
const LAUNCHERS: [&str; 12] = [
    "ccache",
    "sccache",
    "distcc",
    "icecc",
    "buildcache",
    "mpicc",
    "mpicxx",
    "mpic++",
    "opal_wrapper",
    "snap",
    "mise",
    "swiftly",
];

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
    /// `CLANG_NO_DEFAULT_CONFIG`: clang then reads no default configuration
    /// file, and names none.
    pub clang_no_default_config: Option<&'a str>,
    /// `CCC_OVERRIDE_OPTIONS`, edits clang makes to its own arguments.
    pub ccc_override_options: Option<&'a str>,
}

/// What tells a file as it is from what it was, or from what replaces it: its
/// size and times, and which file of which volume it is. Or that there is none.
///
/// The size and modification time alone do not: every file of an OSTree system
/// has the time 0, and `cp -p` and `rsync -a` carry the time over.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub enum FileStamp {
    Missing,
    Present {
        size: u64,
        mtime_ns: i128,
        /// When the file or what is known of it last changed (`ctime`, or
        /// NTFS's change time), which no copy can set.
        ctime_ns: i128,
        /// `st_dev`, or the volume's serial number.
        device: u64,
        /// `st_ino`, or the file's index on the volume.
        inode: u64,
        /// The creation time on Windows; 0 elsewhere.
        created_ns: i128,
    },
}

impl FileStamp {
    /// What `path` is like now; `None` if that cannot be told, as a change
    /// could then not be seen.
    pub fn of(path: &Path) -> Option<FileStamp> {
        match present(path) {
            Ok(stamp) => Some(stamp),
            // `NotADirectory`: a file where a folder of the path should be
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                Some(FileStamp::Missing)
            }
            Err(_) => None,
        }
    }
}

/// The stamp of the file at `path`, links followed.
#[cfg(unix)]
fn present(path: &Path) -> io::Result<FileStamp> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = fs::metadata(path)?;
    let nanos = |seconds: i64, nanos: i64| i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
    Ok(FileStamp::Present {
        size: meta.len(),
        mtime_ns: nanos(meta.mtime(), meta.mtime_nsec()),
        ctime_ns: nanos(meta.ctime(), meta.ctime_nsec()),
        device: meta.dev(),
        inode: meta.ino(),
        created_ns: 0,
    })
}

/// The stamp of the file at `path`, links followed. std gives neither the
/// change time nor the file's index, so the file is asked by a handle that
/// reads its attributes only, which no sharing mode refuses.
#[cfg(windows)]
fn present(path: &Path) -> io::Result<FileStamp> {
    use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FileBasicInfo,
        GetFileInformationByHandle, GetFileInformationByHandleEx,
    };

    let file = fs::OpenOptions::new()
        .access_mode(0)
        // a directory is opened only with this
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut id = BY_HANDLE_FILE_INFORMATION::default();
    let mut times = FILE_BASIC_INFO::default();
    // SAFETY: the handle is open while `file` is, and each pointer is valid for
    // writes of the structure, or of the length passed with it
    let told = unsafe {
        GetFileInformationByHandle(file.as_raw_handle(), &mut id) != 0
            && GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                std::ptr::from_mut(&mut times).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
    };
    if !told {
        return Err(io::Error::last_os_error());
    }
    let wide = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    Ok(FileStamp::Present {
        size: wide(id.nFileSizeHigh, id.nFileSizeLow),
        mtime_ns: unix_nanos(times.LastWriteTime),
        ctime_ns: unix_nanos(times.ChangeTime),
        device: id.dwVolumeSerialNumber.into(),
        inode: wide(id.nFileIndexHigh, id.nFileIndexLow),
        created_ns: unix_nanos(times.CreationTime),
    })
}

/// A Windows file time (100 ns since 1601) as nanoseconds from the Unix epoch.
#[cfg(windows)]
fn unix_nanos(ticks: i64) -> i128 {
    (i128::from(ticks) - 116_444_736_000_000_000) * 100
}

/// Now, by the clock that files are stamped by: a file changed from now on has
/// no time before it. Linux and Windows stamp files by a clock that lags the
/// precise one by up to a tick.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn file_time() -> i128 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the pointer is valid for writes of a `timespec`. A failure leaves
    // 0, which every file counts as changed since.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME_COARSE, &mut now) };
    i128::from(now.tv_sec) * 1_000_000_000 + i128::from(now.tv_nsec)
}

#[cfg(windows)]
pub(crate) fn file_time() -> i128 {
    use windows_sys::Win32::{
        Foundation::FILETIME, System::SystemInformation::GetSystemTimeAsFileTime,
    };
    let mut now = FILETIME::default();
    // SAFETY: the pointer is valid for writes of a `FILETIME`
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    unix_nanos(i64::from(now.dwHighDateTime) << 32 | i64::from(now.dwLowDateTime))
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
pub(crate) fn file_time() -> i128 {
    crate::deps::cache::nanos_since_epoch(std::time::SystemTime::now())
}

/// The time from which on a file with these `stamps` (its modification time,
/// and whatever other times are compared with it) counts as changed since
/// `time`, a [`file_time`]. Some filesystems keep whole seconds only and cut
/// off the rest, so if no stamp has a part of a second, `time` loses its own.
pub(crate) fn as_stamped(time: i128, stamps: &[i128]) -> i128 {
    const SECOND: i128 = 1_000_000_000;
    if stamps.iter().all(|stamp| stamp % SECOND == 0) {
        time - time.rem_euclid(SECOND)
    } else {
        time
    }
}

/// Waits until [`file_time`] has passed now, a tick at most, so that what was
/// written before counts as older than what is started after.
pub(crate) fn settle() {
    let written = crate::deps::cache::nanos_since_epoch(std::time::SystemTime::now());
    // Longer than any tick: the clock was set back, and may take hours.
    let give_up = std::time::Instant::now() + std::time::Duration::from_millis(100);
    while file_time() <= written && std::time::Instant::now() < give_up {
        std::thread::sleep(std::time::Duration::from_millis(1));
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
    /// The path the program was found by, links not followed: clang names its
    /// directory as `InstalledDir`, and looks there for its tools.
    pub found: PathBuf,
    /// The resolved binary first, then the files its probe output leads to,
    /// each once, in the output's order.
    pub files: Vec<(PathBuf, FileStamp)>,
    /// `Some` exactly on macOS.
    pub xcode: Option<Xcode>,
    /// `CLANG_NO_DEFAULT_CONFIG`.
    pub clang_no_default_config: Option<String>,
    /// `CCC_OVERRIDE_OPTIONS`.
    pub ccc_override_options: Option<String>,
}

/// The file that running `program` starts, symlinks followed; `None` if there
/// is none.
///
/// The key must stamp the file that runs, so this mirrors how
/// `std::process::Command` picks it, as of std 1.100.1.
pub fn resolve(program: &str, host: &Host) -> Option<PathBuf> {
    followed(&find(program, host)?)
}

/// The path that running `program` starts it by.
fn find(program: &str, host: &Host) -> Option<PathBuf> {
    if host.os == Os::Windows {
        find_on_windows(program, host)
    } else {
        find_on_unix(program, host)
    }
}

/// The file that `found` leads to.
fn followed(found: &Path) -> Option<PathBuf> {
    let binary = fs::canonicalize(found).ok()?;
    binary.is_file().then_some(binary)
}

/// std's `sys/process/unix/unix.rs` (`Command::posix_spawn` and `do_exec`)
/// changes to the command's directory and leaves the lookup to `posix_spawnp`
/// or `execvp`, which use the command's `PATH` if it sets one.
fn find_on_unix(program: &str, host: &Host) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(host.cwd.join(program)).filter(|file| executable(file));
    }
    std::env::split_paths(host.child_path.or(host.path)?)
        // an empty entry is the working directory
        .map(|dir| host.cwd.join(dir).join(program))
        .find(|file| executable(file))
}

/// Whether `path` is a file that this process may execute: the search passes
/// over the others. `execvp` goes on past `EACCES`, which the mode alone does
/// not foretell: execution may be for another user only, or the filesystem
/// mounted `noexec`.
fn executable(path: &Path) -> bool {
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        std::ffi::CString::new(path.as_os_str().as_bytes())
            // SAFETY: the pointer is to a string that ends in a NUL
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
    }
    #[cfg(not(unix))]
    true
}

/// `resolve_exe` and `search_paths` in std's `sys/process/windows.rs`.
/// `PATHEXT` plays no part, and whatever is relative starts at forge's own
/// directory, not the command's.
fn find_on_windows(program: &str, host: &Host) -> Option<PathBuf> {
    const SEPARATORS: [char; 2] = ['/', '\\'];
    // std asks only whether there is something of that name, link or not
    let exists = |path: &PathBuf| path.symlink_metadata().is_ok();
    if program.is_empty() || program.ends_with(SEPARATORS) {
        return None;
    }
    if program.contains(SEPARATORS) {
        let given = host.forge_cwd.join(program);
        if program.to_ascii_lowercase().ends_with(".exe") {
            return Some(given);
        }
        let with_exe = host.forge_cwd.join(format!("{program}.exe"));
        return Some(if exists(&with_exe) { with_exe } else { given });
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
        .find(exists)
}

/// Whether `binary` may run a compiler that no part of a key would show: it is
/// a script, a known launcher or, on Windows, a shim. A file that cannot be
/// read may be any of these.
fn is_launcher(binary: &Path, os: Os) -> bool {
    // names and extensions count without case, so `mpiCC` is `mpicc`
    let is_one_of = |part: Option<&OsStr>, names: &[&str]| {
        part.and_then(OsStr::to_str)
            .is_some_and(|part| names.iter().any(|name| part.eq_ignore_ascii_case(name)))
    };
    if is_one_of(binary.file_stem(), &LAUNCHERS)
        // Windows scripts have no `#!`
        || is_one_of(binary.extension(), &["bat", "cmd"])
    {
        return true;
    }
    if os == Os::Windows && is_one_of(binary.extension(), &["exe"]) {
        let directory = binary.parent();
        // Scoop: `gcc.exe` reads where to go from `gcc.shim` beside it
        if !matches!(binary.with_extension("shim").try_exists(), Ok(false))
            // Chocolatey makes its shims in its `bin` directory, with no file
            // beside them to tell them by
            || is_one_of(directory.and_then(Path::file_name), &["bin"])
                && is_one_of(
                    directory.and_then(Path::parent).and_then(Path::file_name),
                    &["chocolatey"],
                )
        {
            return true;
        }
    }
    let mut start = [0; 2];
    match File::open(binary).and_then(|mut file| file.read_exact(&mut start)) {
        Ok(()) => start == *b"#!",
        // too short to be a script
        Err(e) => e.kind() != ErrorKind::UnexpectedEof,
    }
}

/// The file that a line of `cl /Bv`'s banner names with its version, as in
/// `C:\...\c2.dll:        Version 19.40.33811.0`. The word before the version
/// is in the compiler's language.
pub(crate) fn cl_pass(line: &str) -> Option<&str> {
    let (file, rest) = line.trim().split_once(": ")?;
    let extension = Path::new(file).extension()?;
    let version = rest.split_whitespace().last()?;
    ((extension.eq_ignore_ascii_case("exe") || extension.eq_ignore_ascii_case("dll"))
        && version.contains('.')
        && version.chars().all(|c| c.is_ascii_digit() || c == '.'))
    .then_some(file)
}

/// `name` without the version it ends with, as `c++` of `c++-18`; `None` if it
/// ends with none.
fn unversioned(name: &str) -> Option<&str> {
    let (base, version) = name.rsplit_once('-')?;
    (!base.is_empty() && !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .then_some(base)
}

/// The files that decide what `probe_output` says about `binary`, which was
/// run as `program`: the binary, the configuration files the output names, the
/// compiler passes `cl /Bv` names and, for clang (the output has an
/// `InstalledDir`):
///
/// - in that directory, the binary of the same name and the clang driver, which
///   is what a launcher runs;
/// - there and beside `binary`, the configuration files clang would read,
///   present or not. Clang looks beside its real executable, which need not be
///   in `InstalledDir` (that of a symlink it is run through), and names the
///   files after the target and after the way it is run: `clang++` reads
///   `clang++.cfg` even as a link to `clang`, `cc` reads `clang.cfg` or else
///   `cc.cfg`, and `c++-18` reads `c++.cfg`.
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
        stem(OsStr::new(program)).and_then(unversioned),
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
            for dir in [Some(dir.as_path()), binary.parent()].into_iter().flatten() {
                if let Some(triple) = triple {
                    add(dir.join(format!("{triple}.cfg")));
                }
                for name in names.into_iter().flatten() {
                    add(dir.join(format!("{name}.cfg")));
                    if let Some(triple) = triple {
                        add(dir.join(format!("{triple}-{name}.cfg")));
                    }
                }
            }
        } else if let Some(file) = line.strip_prefix("Configuration file:") {
            add(host.cwd.join(file.trim()));
        } else if let Some(file) = cl_pass(line) {
            add(host.cwd.join(file));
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
        let found = find(program, host)?;
        let binary = followed(&found)?;
        if is_launcher(&binary, host.os) {
            return None;
        }
        let files = files_read(&binary, program, probe_output, host)
            .into_iter()
            .map(|path| FileStamp::of(&path).map(|stamp| (path, stamp)))
            .collect::<Option<_>>()?;
        Some(ToolKey {
            found,
            files,
            xcode: xcode(host),
            clang_no_default_config: host.clang_no_default_config.map(str::to_string),
            ccc_override_options: host.ccc_override_options.map(str::to_string),
        })
    }

    /// Whether a file of the key was written or changed at or after `time`, a
    /// [`file_time`]: what was read of it may then be of what it was before,
    /// while its stamp is of what it is now.
    pub(crate) fn changed_since(&self, time: i128) -> bool {
        self.files.iter().any(|(_, stamp)| match stamp {
            FileStamp::Missing => false,
            FileStamp::Present {
                mtime_ns, ctime_ns, ..
            } => {
                let time = as_stamped(time, &[*mtime_ns, *ctime_ns]);
                *mtime_ns >= time || *ctime_ns >= time
            }
        })
    }

    /// Whether everything is still as it was: `program` is found by the same
    /// path and resolves to the same binary, no file has changed, the variables
    /// clang reads are the same and, on macOS, the same Xcode and toolchain are
    /// selected.
    pub fn holds(&self, program: &str, host: &Host) -> bool {
        let Some(found) = find(program, host) else {
            return false;
        };
        let Some(binary) = followed(&found) else {
            return false;
        };
        self.found == found
            && self.files.first().is_some_and(|(path, _)| *path == binary)
            && self.xcode == xcode(host)
            && self.clang_no_default_config.as_deref() == host.clang_no_default_config
            && self.ccc_override_options.as_deref() == host.ccc_override_options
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
            clang_no_default_config: None,
            ccc_override_options: None,
        }
    }

    fn paths(key: &ToolKey) -> Vec<&Path> {
        key.files.iter().map(|(path, _)| path.as_path()).collect()
    }

    /// The files stamped for `InstalledDir: <dir>`: the binary's name, the
    /// driver and the configuration files of each of `cfg_names`.
    fn beside(dir: &Path, driver: &str, name: &str, cfg_names: &[&str]) -> Vec<PathBuf> {
        let mut files = vec![dir.join(name)];
        if driver != name {
            files.push(dir.join(driver));
        }
        files.extend(configs(dir, cfg_names));
        files
    }

    /// The configuration files of each of `cfg_names` stamped in `dir`.
    fn configs(dir: &Path, cfg_names: &[&str]) -> Vec<PathBuf> {
        let triple = "x86_64-pc-linux-gnu";
        let mut files = vec![dir.join(format!("{triple}.cfg"))];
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

    /// `execvp` asks whether *this* process may execute the file, not whether
    /// anyone may, and goes on to the next entry if not.
    #[cfg(unix)]
    #[test]
    fn a_file_that_only_others_may_execute_is_passed_over_as_exec_does() {
        // root may execute whatever anyone may
        // SAFETY: always succeeds
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let (_t, root) = temp();
        for dir in ["a", "b"] {
            tool(
                &root.join(dir).join("cc"),
                &format!("#!/bin/sh\necho {dir}\n"),
            );
        }
        set_mode(&root.join("a/cc"), 0o601);
        let path = search(&[&root.join("a"), &root.join("b")]);
        let ran = std::process::Command::new("cc")
            .env("PATH", &path)
            .output()
            .unwrap();
        assert_eq!(ran.stdout, b"b\n");
        let found = resolve("cc", &host(Os::Linux, &root, &path));
        assert_eq!(found, Some(root.join("b/cc")));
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
        expected.extend(configs(&root.join("llvm"), &["clang", "clang++"]));
        assert_eq!(paths(&key), expected);
    }

    /// As clang 18 run as `/usr/bin/clang` does: `InstalledDir` is the link's
    /// directory, but the configuration files are looked for beside the file
    /// the link leads to.
    #[cfg(unix)]
    #[test]
    fn a_configuration_file_beside_the_real_clang_makes_the_key_stale() {
        let (_t, root) = temp();
        tool(&root.join("llvm/clang"), "");
        fs::create_dir_all(root.join("bin")).unwrap();
        std::os::unix::fs::symlink(root.join("llvm/clang"), root.join("bin/clang")).unwrap();
        let path = search(&[&root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        let output = clang_output(&root.join("bin"), &[]);
        let key = ToolKey::new("clang", &output, &linux).unwrap();
        for cfg in [
            "clang.cfg",
            "clang++.cfg",
            "x86_64-pc-linux-gnu.cfg",
            "x86_64-pc-linux-gnu-clang.cfg",
        ] {
            assert!(key.holds("clang", &linux));
            fs::write(root.join("llvm").join(cfg), "").unwrap();
            assert!(!key.holds("clang", &linux), "{cfg}");
            fs::remove_file(root.join("llvm").join(cfg)).unwrap();
        }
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

    /// Clang 18 names the directory it was run from as `InstalledDir`, and
    /// looks there for tools such as `ld.lld`.
    #[cfg(unix)]
    #[test]
    fn another_link_to_the_same_binary_makes_the_key_stale() {
        let (_t, root) = temp();
        tool(&root.join("llvm/clang"), "");
        for dir in ["a", "b"] {
            fs::create_dir_all(root.join(dir)).unwrap();
            std::os::unix::fs::symlink(root.join("llvm/clang"), root.join(dir).join("clang"))
                .unwrap();
        }
        let a = search(&[&root.join("a")]);
        let b = search(&[&root.join("b")]);
        let key = ToolKey::new("clang", "", &host(Os::Linux, &root, &a)).unwrap();
        assert!(key.holds("clang", &host(Os::Linux, &root, &a)));
        assert!(!key.holds("clang", &host(Os::Linux, &root, &b)));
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
        expected.extend(configs(&root.join("bin"), &["clang", "clang++"]));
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
        expected.extend(configs(&root.join("bin"), &["cc", "clang", "clang++"]));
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

    /// Clang names a default file after its mode, without the version the
    /// program's name ends with.
    #[test]
    fn a_versioned_name_watches_the_configuration_files_of_the_name_without_it() {
        for (program, mode) in [
            ("c++-18", "c++"),
            ("clang-cl-18", "clang-cl"),
            ("clang-cpp-21", "clang-cpp"),
        ] {
            let (_t, root) = temp();
            tool(&root.join("bin").join(program), "");
            let path = search(&[&root.join("bin")]);
            let linux = host(Os::Linux, &root, &path);
            let dir = root.join("llvm");
            fs::create_dir_all(&dir).unwrap();
            let key = ToolKey::new(program, &clang_output(&dir, &[]), &linux).unwrap();
            for cfg in [
                format!("{mode}.cfg"),
                format!("x86_64-pc-linux-gnu-{mode}.cfg"),
            ] {
                assert!(key.holds(program, &linux));
                fs::write(dir.join(&cfg), "").unwrap();
                assert!(!key.holds(program, &linux), "{program}: {cfg}");
                fs::remove_file(dir.join(&cfg)).unwrap();
            }
        }
    }

    #[test]
    fn only_a_trailing_number_is_a_version() {
        assert_eq!(unversioned("c++-18"), Some("c++"));
        assert_eq!(unversioned("clang-cl-18"), Some("clang-cl"));
        for name in ["clang-cl", "clang++", "c++", "gcc-", "-18", "x-1a"] {
            assert_eq!(unversioned(name), None, "{name}");
        }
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
    fn the_passes_cl_names_are_stamped() {
        let (_t, root) = temp();
        let bin = root.join("bin");
        let passes = ["cl.exe", "c1.dll", "c1xx.dll", "c2.dll"];
        let path = search(&[&bin]);
        let windows = host(Os::Windows, &root, &path);
        // the word before the version is in the compiler's language
        for word in ["Version", "バージョン"] {
            // For each word anew: written over with the same content again, a
            // file can keep its size and its time.
            for file in passes {
                tool(&bin.join(file), "old");
            }
            let mut banner = "Microsoft (R) C/C++ Optimizing Compiler Version 19.40 for x64\r\n\
                              \r\nCompiler Passes:\r\n"
                .to_string();
            for file in passes {
                let file = bin.join(file);
                banner += &format!(" {}:        {word} 19.40.33811.0\r\n", file.display());
            }
            banner += "cl : Command line error D8003 : missing source filename\r\n";
            let key = ToolKey::new("cl", &banner, &windows).unwrap();
            assert_eq!(paths(&key), passes.map(|file| bin.join(file)), "{word}");
            assert!(key.holds("cl", &windows));
            tool(&bin.join("c2.dll"), "a new back end");
            assert!(!key.holds("cl", &windows), "{word}");
        }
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

    #[test]
    fn the_variables_that_change_what_clang_prints_are_part_of_the_key() {
        let (_t, root) = temp();
        tool(&root.join("cc"), "");
        let path = search(&[&root]);
        let unset = host(Os::Linux, &root, &path);
        let no_config = Host {
            clang_no_default_config: Some("1"),
            ..unset
        };
        let overridden = Host {
            ccc_override_options: Some("+-v"),
            ..unset
        };
        let empty = Host {
            ccc_override_options: Some(""),
            ..unset
        };
        let all = [unset, no_config, overridden, empty];
        for (i, before) in all.iter().enumerate() {
            let key = ToolKey::new("cc", "", before).unwrap();
            for (j, now) in all.iter().enumerate() {
                assert_eq!(key.holds("cc", now), i == j, "{i} {j}");
            }
        }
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
        let path = search(&[&root.join("bin")]);
        let linux = host(Os::Linux, &root, &path);
        let output = clang_output(&root.join("real"), &[&config]);
        // the files as they were, and the key taken of them
        let reset = || {
            for file in [&binary, &config, &installed] {
                tool(file, "old");
                set_mtime(file, then);
            }
            let key = ToolKey::new("clang", &output, &linux).unwrap();
            assert!(key.holds("clang", &linux));
            key
        };

        for file in [&binary, &config, &installed] {
            // the size, at the same time
            let key = reset();
            fs::write(file, "longer").unwrap();
            set_mtime(file, then);
            assert!(!key.holds("clang", &linux), "size of {file:?}");
            // the time, by a nanosecond-scale step the filesystem keeps
            let key = reset();
            set_mtime(file, then + Duration::from_micros(1));
            assert!(!key.holds("clang", &linux), "time of {file:?}");
            let key = reset();
            fs::remove_file(file).unwrap();
            assert!(!key.holds("clang", &linux), "removal of {file:?}");
        }
    }

    /// As an OSTree update (every time is 0) or `cp -p` may: neither the size
    /// nor the modification time tells.
    #[test]
    fn a_replacement_with_the_same_size_and_time_makes_the_key_stale() {
        let (_t, root) = temp();
        let binary = root.join("gcc");
        let then = SystemTime::UNIX_EPOCH;
        tool(&binary, "14.2.1");
        set_mtime(&binary, then);
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);

        // another file moved over it
        let key = ToolKey::new("gcc", "", &linux).unwrap();
        let new = root.join("new");
        tool(&new, "14.2.2");
        set_mtime(&new, then);
        fs::rename(&new, &binary).unwrap();
        assert!(!key.holds("gcc", &linux), "another file");

        // written over, a clock tick or more later
        let key = ToolKey::new("gcc", "", &linux).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        fs::write(&binary, "14.2.3").unwrap();
        set_mtime(&binary, then);
        assert!(!key.holds("gcc", &linux), "the same file");
    }

    #[test]
    fn a_file_changed_at_or_after_a_time_is_told() {
        const SECOND: i128 = 1_000_000_000;
        let key = |mtime_ns, ctime_ns| ToolKey {
            found: "tool".into(),
            files: vec![
                ("gone".into(), FileStamp::Missing),
                (
                    "tool".into(),
                    FileStamp::Present {
                        size: 1,
                        mtime_ns,
                        ctime_ns,
                        device: 0,
                        inode: 0,
                        created_ns: 0,
                    },
                ),
            ],
            xcode: None,
            clang_no_default_config: None,
            ccc_override_options: None,
        };
        let start = 7 * SECOND + 500;
        for (mtime, ctime, changed) in [
            (start - 1, start - 1, false),
            (start, start - 1, true),
            (start - 1, start, true),
            (start + 1, 1, true),
            // a filesystem that keeps whole seconds cuts off the rest
            (7 * SECOND, 7 * SECOND, true),
            (6 * SECOND, 6 * SECOND, false),
            // one time of zero, as on OSTree, says nothing of the other
            (0, 7 * SECOND + 1, false),
        ] {
            assert_eq!(
                key(mtime, ctime).changed_since(start),
                changed,
                "{mtime} {ctime}"
            );
        }
    }

    #[test]
    fn a_written_file_is_not_older_than_a_time_taken_before() {
        let (_t, root) = temp();
        let file = root.join("clang");
        for round in 0..50 {
            let start = file_time();
            tool(&file, "new");
            let stamp = FileStamp::of(&file).unwrap();
            let key = ToolKey {
                found: file.clone(),
                files: vec![(file.clone(), stamp)],
                xcode: None,
                clang_no_default_config: None,
                ccc_override_options: None,
            };
            assert!(key.changed_since(start), "{round}");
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
            "mpicc",
            "mpicxx",
            "mpic++",
            "mpiCC",
            "opal_wrapper",
            // what `/snap/bin`, mise's shims and Swiftly's `clang` link to
            "snap",
            "mise",
            "swiftly",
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

    /// Scoop's shims read where to go from the `.shim` file beside them, and
    /// Chocolatey makes its shims in its `bin` directory.
    #[test]
    fn a_windows_shim_has_no_key() {
        let (_t, root) = temp();
        for file in [
            "scoop/shims/gcc.exe",
            "scoop/shims/gcc-13.2.exe",
            "Chocolatey/bin/gcc.exe",
            "chocolatey/lib/gcc.exe",
            "plain/bin/gcc.exe",
        ] {
            tool(&root.join(file), "a program");
        }
        for file in ["scoop/shims/gcc.shim", "scoop/shims/gcc-13.2.shim"] {
            fs::write(root.join(file), "path = \"C:/gcc.exe\"").unwrap();
        }
        let path = search(&[&root]);
        let windows = host(Os::Windows, &root, &path);
        let linux = host(Os::Linux, &root, &path);
        for (file, shim) in [
            ("scoop/shims/gcc.exe", true),
            ("scoop/shims/gcc-13.2.exe", true),
            ("Chocolatey/bin/gcc.exe", true),
            ("chocolatey/lib/gcc.exe", false),
            ("plain/bin/gcc.exe", false),
        ] {
            let program = root.join(file);
            let program = program.to_str().unwrap();
            assert!(resolve(program, &windows).is_some(), "{file}");
            assert_eq!(
                ToolKey::new(program, "", &windows).is_none(),
                shim,
                "{file}"
            );
            // only Windows has them
            assert!(ToolKey::new(program, "", &linux).is_some(), "{file}");
        }
    }

    #[test]
    fn a_batch_file_has_no_key() {
        let (_t, root) = temp();
        let path = search(&[&root]);
        let windows = host(Os::Windows, &root, &path);
        for file in ["a.bat", "b.cmd", "c.BAT", "d.Cmd"] {
            tool(&root.join(file), "@echo off");
            assert!(resolve(file, &windows).is_some(), "{file}");
            assert_eq!(ToolKey::new(file, "", &windows), None, "{file}");
        }
    }

    /// As Open MPI's `mpicc` is: it resolves to the name of its launcher.
    #[cfg(unix)]
    #[test]
    fn a_link_to_opal_wrapper_has_no_key() {
        let (_t, root) = temp();
        tool(&root.join("opal_wrapper"), "a program");
        std::os::unix::fs::symlink(root.join("opal_wrapper"), root.join("mpicc")).unwrap();
        let path = search(&[&root]);
        let linux = host(Os::Linux, &root, &path);
        assert_eq!(ToolKey::new("mpicc", "", &linux), None);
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
