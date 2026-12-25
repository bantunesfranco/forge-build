//! The answers of the tool programs' probes (`--version`, or `cl /Bv`), kept in
//! `build/tools.db` for every command of a project: a program is asked again
//! only when something its answer depends on (see `tool_cache`) has changed.
//!
//! It is a cache of facts about the tools, not a record of a build: a missing,
//! unreadable or outdated file only costs the probes again.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
    thread,
};

use serde::{Deserialize, Serialize};

use crate::{
    config::vocab::Os,
    database::write_atomic,
    executor::{CommandSpec, Executor, Outcome},
    fingerprint,
    interrupt::Interrupt,
    platform,
    tool_cache::{self, FileStamp, Host, ToolKey, XCODE_SELECT_LINK},
};

/// The file's name in the build root.
pub(crate) const FILE: &str = "tools.db";

/// Bump when the layout or what is kept changes. It leads the file, and a file
/// of any other version is not read.
const VERSION: u32 = 4;

/// What of this process's surroundings decides which file a program name runs
/// and what that file says it is. The fields are those of [`Host`].
pub(crate) struct Surroundings {
    pub os: Os,
    pub forge_cwd: PathBuf,
    pub path: Option<OsString>,
    pub app_dir: Option<PathBuf>,
    pub system_dir: Option<PathBuf>,
    pub windows_dir: Option<PathBuf>,
    pub developer_dir: Option<String>,
    pub toolchains: Option<String>,
    pub xcode_link: Option<PathBuf>,
    pub clang_no_default_config: Option<String>,
    pub ccc_override_options: Option<String>,
}

impl Surroundings {
    pub fn of_this_process() -> Surroundings {
        let app = env::current_exe().ok();
        let (system_dir, windows_dir) = system_directories();
        let text = |name| env::var_os(name).map(|value| value.to_string_lossy().into_owned());
        Surroundings {
            // the host, not the target; an unnamed one looks up programs as
            // any Unix does
            os: platform::host_os_arch().map_or(Os::Bsd, |(os, _)| os),
            // only read on Windows, where an empty path means the same
            forge_cwd: env::current_dir().unwrap_or_default(),
            path: env::var_os("PATH"),
            app_dir: app.and_then(|exe| exe.parent().map(Path::to_path_buf)),
            system_dir,
            windows_dir,
            developer_dir: text("DEVELOPER_DIR"),
            toolchains: text("TOOLCHAINS"),
            xcode_link: fs::read_link(XCODE_SELECT_LINK).ok(),
            clang_no_default_config: text("CLANG_NO_DEFAULT_CONFIG"),
            ccc_override_options: text("CCC_OVERRIDE_OPTIONS"),
        }
    }

    /// What `probe` is run in.
    fn host<'a>(&'a self, probe: &'a CommandSpec) -> Host<'a> {
        // Windows does not tell `Path` from `PATH`
        let is_path = |name: &str| {
            if self.os == Os::Windows {
                name.eq_ignore_ascii_case("PATH")
            } else {
                name == "PATH"
            }
        };
        Host {
            os: self.os,
            cwd: &probe.cwd,
            forge_cwd: &self.forge_cwd,
            path: self.path.as_deref(),
            child_path: probe
                .env
                .iter()
                .rfind(|(name, _)| is_path(name))
                .map(|(_, value)| OsStr::new(value)),
            app_dir: self.app_dir.as_deref(),
            system_dir: self.system_dir.as_deref(),
            windows_dir: self.windows_dir.as_deref(),
            developer_dir: self.developer_dir.as_deref(),
            toolchains: self.toolchains.as_deref(),
            xcode_link: self.xcode_link.as_deref(),
            clang_no_default_config: self.clang_no_default_config.as_deref(),
            ccc_override_options: self.ccc_override_options.as_deref(),
        }
    }
}

/// What `GetSystemDirectoryW` and `GetWindowsDirectoryW` give.
#[cfg(windows)]
fn system_directories() -> (Option<PathBuf>, Option<PathBuf>) {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemDirectoryW, GetWindowsDirectoryW,
    };

    let directory = |get: unsafe extern "system" fn(*mut u16, u32) -> u32| {
        let mut buffer = [0u16; 260];
        // SAFETY: the pointer is valid for writes of the length passed with it
        let len = unsafe { get(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        // 0 is a failure; a length beyond the buffer is the one it would need
        (len > 0 && len < buffer.len()).then(|| PathBuf::from(OsString::from_wide(&buffer[..len])))
    };
    (
        directory(GetSystemDirectoryW),
        directory(GetWindowsDirectoryW),
    )
}

#[cfg(not(windows))]
fn system_directories() -> (Option<PathBuf>, Option<PathBuf>) {
    (None, None)
}

/// What one probe answered, and what that answer depended on.
#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    stdout: String,
    stderr: String,
    success: bool,
    /// While this holds, the probe would answer the same again.
    key: ToolKey,
}

impl Entry {
    fn outcome(&self) -> Outcome {
        Outcome {
            // which error a failed probe ended with is not kept: none is read
            code: Some(if self.success { 0 } else { 1 }),
            signal: None, // no answer of a killed program is kept
            stdout: self.stdout.clone(),
            stderr: self.stderr.clone(),
        }
    }
}

/// By program, as the commands write it, and probe arguments.
type Entries = BTreeMap<(String, Vec<String>), Entry>;

/// The entries of the file's `bytes`, or `None` if they are not this version's.
fn decode(bytes: &[u8]) -> Option<Entries> {
    let (version, entries) = postcard::take_from_bytes::<u32>(bytes).ok()?;
    (version == VERSION)
        .then(|| postcard::from_bytes(entries).ok())
        .flatten()
}

/// Whether every path of `key` is Unicode: the file can hold no other, and
/// writing one would fail the whole save.
fn can_be_written(key: &ToolKey) -> bool {
    let files = key.files.iter().map(|(path, _)| path);
    let xcode = key.xcode.iter().flat_map(|x| &x.select_link);
    files
        .chain(xcode)
        .chain([&key.found])
        .all(|path| path.to_str().is_some())
}

/// Whether `probe` was answered as asked. `cl /Bv` ends with an error, as it
/// is given no source file, so its answer counts if it names the compiler's
/// passes; a negative code is a crash or a library that would not load.
fn succeeded(probe: &CommandSpec, outcome: &Outcome) -> bool {
    outcome.success()
        || probe.args == ["/Bv"]
            && outcome.code.is_some_and(|code| code >= 0)
            && [&outcome.stdout, &outcome.stderr]
                .into_iter()
                .flat_map(|text| text.lines())
                .any(|line| tool_cache::cl_pass(line).is_some())
}

/// Answers any probe with what was kept.
struct Answer(Outcome);

impl Executor for Answer {
    fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
        Ok(self.0.clone())
    }
}

/// The probes of one command's project: loaded once, asked by whatever needs
/// to know what a tool is, and saved when something new was learned.
pub(crate) struct ProbeCache {
    path: PathBuf,
    surroundings: Surroundings,
    state: Mutex<State>,
    /// Once set, no program is asked, and no answer of one that was running is
    /// kept: the Ctrl-C may have ended it.
    pub(crate) interrupt: Interrupt,
}

struct State {
    entries: Entries,
    /// Whether `entries` has something the file does not.
    changed: bool,
}

/// An [`Executor`] for probes, which answers from the cache what it can.
///
/// Only for probes: an answer is kept under the program and its arguments,
/// with no regard to the command's environment or directory.
pub(crate) struct Cached<'a, E: ?Sized> {
    cache: &'a ProbeCache,
    exec: &'a E,
}

impl<E: Executor + ?Sized> Executor for Cached<'_, E> {
    fn run(&self, probe: &CommandSpec) -> io::Result<Outcome> {
        self.cache.run(probe, self.exec)
    }
}

impl ProbeCache {
    /// What the file at `path` holds; nothing if it cannot be read.
    pub fn load(path: PathBuf, surroundings: Surroundings) -> ProbeCache {
        let entries = fs::read(&path).ok().and_then(|bytes| decode(&bytes));
        ProbeCache {
            path,
            surroundings,
            state: Mutex::new(State {
                entries: entries.unwrap_or_default(),
                changed: false,
            }),
            interrupt: Interrupt::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // nothing that can panic runs while it is held
        self.state.lock().expect("the tool cache is not poisoned")
    }

    /// The kept answer to `probe`, if it is still what the program would say.
    fn hit(&self, probe: &CommandSpec) -> Option<Outcome> {
        let key = (probe.program.clone(), probe.args.clone());
        // not locked while the files are looked at
        let entry = self.state().entries.get(&key).cloned()?;
        let host = self.surroundings.host(probe);
        entry
            .key
            .holds(&probe.program, &host)
            .then(|| entry.outcome())
    }

    /// The answer to `probe`: the kept one, else what `exec` gives, which is
    /// not asked once forge is interrupted. Only the answer of a probe that
    /// [`succeeded`] is kept: what makes one fail (a licence not accepted, a
    /// library not found) may change while no file of the key does, and the
    /// key, built from what a failure printed, may miss what an upgrade
    /// replaces. A launcher has no key.
    fn run<E: Executor + ?Sized>(&self, probe: &CommandSpec, exec: &E) -> io::Result<Outcome> {
        if let Some(outcome) = self.hit(probe) {
            return Ok(outcome);
        }
        // A program started now would not get the Ctrl-C, and forge would
        // wait for it.
        if self.interrupt.is_set() {
            return Err(io::Error::other("interrupted"));
        }
        let host = self.surroundings.host(probe);
        // taken before anything the probe reads is, to see a file replaced
        // while it runs; the binary is also compared with what it was
        let started = tool_cache::file_time();
        let before = tool_cache::resolve(&probe.program, &host)
            .and_then(|path| FileStamp::of(&path).map(|stamp| (path, stamp)));
        let outcome = exec.run(probe)?;
        if outcome.ended_by_ctrl_c() {
            self.interrupt.set();
        }

        // Ctrl-C can end a program with an exit code too (Windows does).
        if succeeded(probe, &outcome)
            && !self.interrupt.is_set()
            && let Some(before) = before
            && let said = format!("{}\n{}", outcome.stdout, outcome.stderr)
            && let Some(key) = ToolKey::new(&probe.program, &said, &host)
            && key.files.first() == Some(&before)
            && !key.changed_since(started)
            && can_be_written(&key)
        {
            let entry = Entry {
                stdout: outcome.stdout.clone(),
                stderr: outcome.stderr.clone(),
                success: outcome.success(),
                key,
            };
            let mut state = self.state();
            let probed = (probe.program.clone(), probe.args.clone());
            state.entries.insert(probed, entry);
            state.changed = true;
        }
        Ok(outcome)
    }

    /// `exec` behind the cache.
    pub fn through<'a, E: Executor + ?Sized>(&'a self, exec: &'a E) -> Cached<'a, E> {
        Cached { cache: self, exec }
    }

    /// The identity (`fingerprint::compiler_identity`) of each of `programs`,
    /// run in `cwd`. Those that have to be asked are all asked at once, and
    /// what they answer is saved.
    pub fn identities<'a, E: Executor + Sync + ?Sized>(
        &self,
        programs: BTreeSet<&'a str>,
        cwd: &Path,
        exec: &E,
    ) -> HashMap<&'a str, String> {
        let mut identities = HashMap::new();
        let mut misses = Vec::new();
        for program in programs {
            match self.hit(&fingerprint::identity_probe(program, cwd)) {
                Some(kept) => {
                    let identity = fingerprint::compiler_identity(&Answer(kept), program, cwd);
                    identities.insert(program, identity);
                }
                None => misses.push(program),
            }
        }

        let cached = &self.through(exec);
        thread::scope(|s| {
            let running: Vec<_> = misses
                .into_iter()
                .map(|program| {
                    let run = move || fingerprint::compiler_identity(cached, program, cwd);
                    (program, run, thread::Builder::new().spawn_scoped(s, run))
                })
                .collect();
            for (program, run, thread) in running {
                let identity = match thread {
                    Ok(thread) => thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                    // no thread to be had
                    Err(_) => run(),
                };
                identities.insert(program, identity);
            }
        });
        self.save();
        identities
    }

    /// Writes the file if something new was learned. Failing is only worth a
    /// warning: the next command then probes again.
    pub fn save(&self) {
        // held while writing, so an older state never replaces a newer one
        let mut state = self.state();
        if !std::mem::take(&mut state.changed) {
            return;
        }
        let written = postcard::to_allocvec(&(VERSION, &state.entries))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
            .and_then(|bytes| {
                if let Some(parent) = self.path.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_atomic(&self.path, &bytes)
            });
        if let Err(e) = written {
            eprintln!(
                "warning: cannot save the tool cache {}: {e}",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        build::{BuildOptions, BuildPlan, build, db_path, prepare},
        config::vocab::Compiler,
        configure::model::Invocation,
        deps::compilers_identity,
        explain::explain_arg,
        fingerprint::{command_hash, compiler_identity},
        graph::Graph,
        platform::detect_compiler,
        project::Project,
    };
    use std::{
        fs::File,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, SystemTime},
    };

    /// Writes an executable fake tool, under the name it has on every host.
    fn tool(dir: &Path, name: &str, content: &str) {
        fs::create_dir_all(dir).unwrap();
        for name in [name.to_string(), format!("{name}.exe")] {
            let path = dir.join(name);
            fs::write(&path, content).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        // a probe started from here on may keep what it says about them
        tool_cache::settle();
    }

    /// The fake tool that `resolve` picks on this host.
    fn file(dir: &Path, name: &str) -> PathBuf {
        if cfg!(windows) {
            dir.join(format!("{name}.exe"))
        } else {
            dir.join(name)
        }
    }

    /// Fake tools: counts the probes of each program, and writes what compiles,
    /// archives and links would.
    #[derive(Default)]
    struct Tools {
        /// Where the tools are, named as their `InstalledDir`.
        bin: PathBuf,
        probes: Mutex<BTreeMap<String, usize>>,
        /// `--version` exits with an error, saying what it says anyway.
        broken: bool,
        /// A tool that is replaced each time it is probed.
        replaced: Option<&'static str>,
        replacements: AtomicUsize,
        /// Added to the version the tools say they are.
        upgrades: usize,
    }

    impl Tools {
        fn at(bin: &Path) -> Tools {
            Tools {
                bin: bin.to_path_buf(),
                ..Tools::default()
            }
        }

        /// The probes since the last call, by program.
        fn take(&self) -> Vec<(String, usize)> {
            std::mem::take(&mut *self.probes.lock().unwrap())
                .into_iter()
                .collect()
        }
    }

    impl Executor for Tools {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            let args = &spec.args;
            let after = |flag: &str| {
                let i = args.iter().position(|a| a == flag)?;
                Some(args[i + 1].clone())
            };
            let mut outcome = Outcome {
                signal: None,
                code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            };
            if args == &["--version"] {
                *self
                    .probes
                    .lock()
                    .unwrap()
                    .entry(spec.program.clone())
                    .or_default() += 1;
                outcome.stdout = format!(
                    "clang version {}.0.0 ({})\nTarget: x86_64-pc-linux-gnu\nInstalledDir: {}\n",
                    17 + self.upgrades,
                    spec.program,
                    self.bin.display()
                );
                outcome.stderr = "a note on stderr\n".into();
                if self.replaced == Some(spec.program.as_str()) {
                    let size = 10 + self.replacements.fetch_add(1, Ordering::Relaxed);
                    tool(&self.bin, &spec.program, &"x".repeat(size));
                }
                if self.broken {
                    outcome.code = Some(1);
                }
            } else if let Some(source) = after("-c") {
                let (out, depfile) = (after("-o").unwrap(), after("-MF").unwrap());
                fs::write(spec.cwd.join(depfile), format!("{out}: {source}\n"))?;
                fs::write(spec.cwd.join(out), "object")?;
            } else {
                let out = after("-o").unwrap_or_else(|| args[1].clone());
                fs::write(spec.cwd.join(out), "binary")?;
            }
            Ok(outcome)
        }
    }

    const MANIFEST: &str = concat!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\ncxx = \"20\"\n",
        "[lib.l]\nsources = [\"a.c\"]\n",
        "[bin.app]\nsources = [\"main.cpp\"]\ndeps = [\"l\"]\n",
    );

    /// A project of one C library and one C++ program, so three tools (`ar`,
    /// `clang` and `clang++`), which are fake files in `bin`.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        exec: Tools,
    }

    /// The project as one command loads it.
    struct Command {
        project: Project,
        graph: Graph,
    }

    impl Fixture {
        fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            fs::write(root.join("project.toml"), MANIFEST).unwrap();
            fs::write(
                root.join("toolchain.toml"),
                "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\nar = \"ar\"\n",
            )
            .unwrap();
            fs::write(root.join("a.c"), "").unwrap();
            fs::write(root.join("main.cpp"), "").unwrap();
            let bin = root.join("bin");
            for program in ["ar", "clang", "clang++"] {
                tool(&bin, program, "tool");
            }
            Fixture {
                _dir: dir,
                root,
                exec: Tools::at(&bin),
            }
        }

        fn bin(&self) -> PathBuf {
            self.root.join("bin")
        }

        fn database(&self) -> PathBuf {
            self.root.join("build").join(FILE)
        }

        fn surroundings(&self) -> Surroundings {
            Surroundings {
                os: platform::host_os_arch().unwrap().0,
                forge_cwd: self.root.clone(),
                path: Some(self.bin().into_os_string()),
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

        fn load(&self, surroundings: Surroundings) -> Command {
            // a target of its own, so the fake commands are the same on any host
            let inv = Invocation {
                toolchain: Some(self.root.join("toolchain.toml")),
                target: Some("x86_64-linux".into()),
                ..Invocation::default()
            };
            let manifest = self.root.join("project.toml");
            let project = Project::load_in(&manifest, &inv, &self.exec, surroundings).unwrap();
            let graph = Graph::from_project(&project).unwrap();
            Command { project, graph }
        }

        fn prepare(&self, command: &Command) -> BuildPlan {
            prepare(&command.graph, &command.project, &self.exec)
        }

        fn build_in(&self, command: &Command) {
            let opts = BuildOptions {
                jobs: 2,
                ..BuildOptions::default()
            };
            build(&command.project, &command.graph, &self.exec, opts).unwrap();
        }

        /// What `forge build` does, as a command of its own.
        fn build(&self, surroundings: Surroundings) -> Command {
            let command = self.load(surroundings);
            self.build_in(&command);
            command
        }
    }

    fn counts(of: &[(&str, usize)]) -> Vec<(String, usize)> {
        of.iter().map(|&(p, n)| (p.to_string(), n)).collect()
    }

    fn all_once() -> Vec<(String, usize)> {
        counts(&[("ar", 1), ("clang", 1), ("clang++", 1)])
    }

    #[test]
    fn a_second_command_probes_nothing() {
        let f = Fixture::new();
        let first = f.build(f.surroundings());
        // detection and the build's identities share the answers
        assert_eq!(f.exec.take(), all_once());
        let hashes = f.prepare(&first).hashes;

        let second = f.load(f.surroundings());
        let plan = f.prepare(&second);
        assert!(plan.dirty.is_empty(), "{:?}", plan.dirty);
        assert_eq!(plan.hashes, hashes);
        f.build_in(&second);
        assert_eq!(f.exec.take(), []);
    }

    #[test]
    fn a_cached_answer_reads_as_a_fresh_one_does() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();
        let command = f.load(f.surroundings());
        let project = &command.project;
        let fresh = Tools::at(&f.bin());
        let cached = project.probes.through(&f.exec);
        for program in ["ar", "clang", "clang++"] {
            assert_eq!(
                compiler_identity(&cached, program, &project.root),
                compiler_identity(&fresh, program, &project.root),
            );
        }
        assert_eq!(
            detect_compiler(&cached, "clang", &project.root).unwrap(),
            detect_compiler(&fresh, "clang", &project.root).unwrap(),
        );
        assert_eq!(project.platform.compiler, Compiler::Clang);
        let plan = f.prepare(&command);
        for (spec, hash) in plan.specs.iter().zip(&plan.hashes) {
            let identity = compiler_identity(&fresh, &spec.program, &project.root);
            assert_eq!(*hash, command_hash(spec, &identity), "{}", spec.display());
        }
        assert_eq!(f.exec.take(), []);
    }

    /// Answers any probe with `code` and `text` on stderr, and counts them.
    struct Banner {
        code: i32,
        text: String,
        asked: AtomicUsize,
    }

    impl Banner {
        fn new(code: i32, text: &str) -> Banner {
            Banner {
                code,
                text: text.into(),
                asked: AtomicUsize::new(0),
            }
        }

        /// What `cl /Bv` answers: its passes, and an error for want of a
        /// source file.
        fn cl() -> Banner {
            Banner::new(
                2,
                "Compiler Passes:\n C:\\VC\\cl.exe:        Version 19.40.33811.0\n\
                 \x20C:\\VC\\c2.dll:        Version 19.40.33811.0\n\
                 cl : Command line error D8003 : missing source filename\n",
            )
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::Relaxed)
        }
    }

    impl Executor for Banner {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            self.asked.fetch_add(1, Ordering::Relaxed);
            Ok(Outcome {
                signal: None,
                code: Some(self.code),
                stdout: String::new(),
                stderr: self.text.clone(),
            })
        }
    }

    /// The identity of `program` as a command of its own finds it, asking
    /// `exec` for what was not kept.
    fn identity_in_a_command(f: &Fixture, program: &str, exec: &dyn Executor) -> String {
        let cache = ProbeCache::load(f.database(), f.surroundings());
        let identity = compiler_identity(&cache.through(exec), program, &f.root);
        cache.save();
        identity
    }

    #[test]
    fn the_banner_of_cl_is_kept_though_it_exits_with_an_error() {
        let f = Fixture::new();
        tool(&f.bin(), "cl", "tool");
        let banner = Banner::cl();
        let fresh = compiler_identity(&banner, "cl", &f.root);
        assert!(!fresh.contains("unavailable"), "{fresh}");
        banner.asked.store(0, Ordering::Relaxed);
        assert_eq!(identity_in_a_command(&f, "cl", &banner), fresh);
        assert_eq!(identity_in_a_command(&f, "cl", &banner), fresh);
        assert_eq!(banner.asked(), 1);
    }

    /// A loader or a crash gives an exit code on Windows, not a signal.
    #[test]
    fn a_probe_that_failed_is_not_kept() {
        const DLL_NOT_FOUND: i32 = 0xC000_0135_u32 as i32;
        let f = Fixture::new();
        tool(&f.bin(), "cl", "tool");
        let passes = Banner::cl().text;
        for (program, code, text) in [
            ("clang", 1, "clang version 17.0.0"),
            ("clang", 69, "You have not agreed to the licence"),
            ("clang", 127, "error while loading shared libraries"),
            ("clang", DLL_NOT_FOUND, ""),
            // only `cl /Bv` fails as a matter of course
            ("clang", 2, passes.as_str()),
            ("cl", 2, ""),
            ("cl", 1, "cl : something is wrong"),
            ("cl", DLL_NOT_FOUND, passes.as_str()),
        ] {
            let banner = Banner::new(code, text);
            let fresh = compiler_identity(&banner, program, &f.root);
            banner.asked.store(0, Ordering::Relaxed);
            assert_eq!(identity_in_a_command(&f, program, &banner), fresh);
            assert_eq!(identity_in_a_command(&f, program, &banner), fresh);
            assert_eq!(banner.asked(), 2, "{program} {code} {text:?}");
            assert!(!f.database().exists(), "{program} {code} {text:?}");
        }
    }

    /// A shim that runs the compiler in its `InstalledDir`, unless it refuses
    /// to, as `/usr/bin/clang` does until Xcode's licence is accepted.
    struct Shim {
        compiler: Tools,
        refuses: bool,
    }

    impl Executor for Shim {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            if self.refuses {
                return Banner::new(69, "You have not agreed to the licence").run(spec);
            }
            self.compiler.run(spec)
        }
    }

    #[test]
    fn a_refusal_that_is_lifted_does_not_hide_later_upgrades() {
        let f = Fixture::new();
        let real = f.root.join("real");
        let mut shim = Shim {
            compiler: Tools::at(&real),
            refuses: false,
        };
        let version = |shim: &Shim| identity_in_a_command(&f, "clang", shim);

        tool(&real, "clang", "17");
        assert!(version(&shim).contains("17.0.0"));
        tool(&real, "clang", "updated");
        shim.refuses = true;
        assert!(version(&shim).contains("unavailable"));
        // nothing changes but the shim's mind
        shim.refuses = false;
        assert!(version(&shim).contains("17.0.0"));
        tool(&real, "clang", "upgraded to 18");
        shim.compiler.upgrades = 1;
        assert!(version(&shim).contains("18.0.0"));
    }

    /// Answers as its [`Banner`] does, with a Ctrl-C while it runs.
    struct Pressed<'a>(Interrupt, &'a Banner);
    impl Executor for Pressed<'_> {
        fn run(&self, probe: &CommandSpec) -> io::Result<Outcome> {
            self.0.set();
            self.1.run(probe)
        }
    }

    #[test]
    fn what_a_probe_answers_once_interrupted_is_not_kept() {
        let f = Fixture::new();
        tool(&f.bin(), "cl", "tool");
        let banner = Banner::cl();
        let mut cache = ProbeCache::load(f.database(), f.surroundings());
        cache.interrupt = Interrupt::new();
        // A probe that Ctrl-C ended may look like any other answer.
        let pressed = Pressed(cache.interrupt.clone(), &banner);
        compiler_identity(&cache.through(&pressed), "cl", &f.root);
        assert_eq!(banner.asked(), 1);
        cache.save();
        assert!(!f.database().exists());
    }

    #[test]
    fn once_interrupted_no_program_is_asked_and_what_is_kept_is_given() {
        let f = Fixture::new();
        tool(&f.bin(), "cl", "tool");
        tool(&f.bin(), "clang", "another tool");
        let banner = Banner::cl();
        let mut cache = ProbeCache::load(f.database(), f.surroundings());
        cache.interrupt = Interrupt::new();
        let kept = compiler_identity(&cache.through(&banner), "cl", &f.root);
        cache.interrupt.set();

        let again = compiler_identity(&cache.through(&banner), "cl", &f.root);
        assert_eq!(again, kept);
        let unasked = compiler_identity(&cache.through(&banner), "clang", &f.root);
        assert_eq!(unasked, "clang\n<version unavailable>");
        assert_eq!(banner.asked(), 1);
    }

    /// A probe that `SIGINT` ended.
    struct Cut;
    impl Executor for Cut {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            Ok(Outcome {
                code: None,
                signal: Some(2),
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn a_probe_that_ctrl_c_ended_sets_the_flag() {
        let f = Fixture::new();
        let mut cache = ProbeCache::load(f.database(), f.surroundings());
        cache.interrupt = Interrupt::new();
        compiler_identity(&cache.through(&Cut), "cl", &f.root);
        assert!(cache.interrupt.is_set());
    }

    #[test]
    fn a_touched_tool_is_probed_again_and_that_is_saved() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();

        for touch in ["size", "time"] {
            match touch {
                "size" => tool(&f.bin(), "clang++", "another tool"),
                _ => File::options()
                    .write(true)
                    .open(file(&f.bin(), "clang++"))
                    .unwrap()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                    .unwrap(),
            }
            tool_cache::settle();
            let before = fs::read(f.database()).unwrap();
            // the answer is the same, so nothing is to be built
            let command = f.build(f.surroundings());
            assert_eq!(f.exec.take(), counts(&[("clang++", 1)]), "{touch}");
            assert!(f.prepare(&command).dirty.is_empty(), "{touch}");
            assert_ne!(fs::read(f.database()).unwrap(), before, "{touch}");
            f.build(f.surroundings());
            assert_eq!(f.exec.take(), [], "{touch}: the new key was saved");
        }
    }

    #[test]
    fn a_new_clang_configuration_file_is_noticed() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();
        fs::write(f.bin().join("x86_64-pc-linux-gnu.cfg"), "-O2").unwrap();
        tool_cache::settle();
        f.build(f.surroundings());
        assert_eq!(f.exec.take(), all_once());
    }

    #[test]
    fn a_changed_xcode_selection_probes_again() {
        let f = Fixture::new();
        let mac = |developer_dir: &str, toolchains: Option<&str>, link: &str| Surroundings {
            os: Os::Macos,
            developer_dir: Some(developer_dir.into()),
            toolchains: toolchains.map(str::to_string),
            xcode_link: Some(link.into()),
            ..f.surroundings()
        };
        f.build(mac("/a", None, "/b"));
        f.exec.take();
        f.build(mac("/a", None, "/b"));
        assert_eq!(f.exec.take(), []);
        for around in [
            mac("/a", None, "/c"),
            mac("/d", None, "/b"),
            mac("/d", Some("swift-latest"), "/b"),
            mac("/d", Some(""), "/b"),
            mac("/d", None, "/b"),
        ] {
            f.build(around);
            assert_eq!(f.exec.take(), all_once());
        }
    }

    #[test]
    fn a_changed_clang_variable_probes_again() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();
        for around in [
            Surroundings {
                clang_no_default_config: Some("1".into()),
                ..f.surroundings()
            },
            Surroundings {
                ccc_override_options: Some("+-v".into()),
                ..f.surroundings()
            },
            f.surroundings(),
        ] {
            f.build(around);
            assert_eq!(f.exec.take(), all_once());
        }
    }

    #[test]
    fn another_path_to_search_probes_again() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();
        let other = f.root.join("other");
        tool(&other, "clang", "tool");
        f.build(Surroundings {
            path: Some(env::join_paths([other, f.bin()]).unwrap()),
            ..f.surroundings()
        });
        assert_eq!(f.exec.take(), counts(&[("clang", 1)]));
    }

    /// Detection and the build both ask the compilers, `ar` only the build.
    fn nothing_kept() -> Vec<(String, usize)> {
        counts(&[("ar", 1), ("clang", 2), ("clang++", 2)])
    }

    #[test]
    fn a_program_that_cannot_be_resolved_is_probed_every_time() {
        let f = Fixture::new();
        for _ in 0..2 {
            let command = f.load(Surroundings {
                path: Some(f.root.join("nowhere").into_os_string()),
                ..f.surroundings()
            });
            f.prepare(&command);
            assert_eq!(f.exec.take(), nothing_kept());
            assert!(!f.database().exists());
        }
    }

    /// As Apple's `ar` does with `--version`.
    #[test]
    fn a_tool_whose_probe_fails_is_asked_by_every_command() {
        let mut f = Fixture::new();
        f.exec.broken = true;
        let first = f.build(f.surroundings());
        // nothing was kept, so detection and the identities each ask
        assert_eq!(f.exec.take(), nothing_kept());
        let hashes = f.prepare(&first).hashes;
        f.exec.take();

        let second = f.load(f.surroundings());
        let plan = f.prepare(&second);
        assert!(plan.dirty.is_empty(), "{:?}", plan.dirty);
        assert_eq!(plan.hashes, hashes);
        assert_eq!(f.exec.take(), nothing_kept());
        assert!(!f.database().exists());
    }

    #[test]
    fn a_kept_answer_that_tells_no_compiler_gives_the_same_error() {
        let f = Fixture::new();
        tool(&f.bin(), "tc", "tool");
        let banner = Banner::new(0, "tc: no such option");
        let fresh = detect_compiler(&banner, "tc", &f.root).unwrap_err();
        banner.asked.store(0, Ordering::Relaxed);
        let cache = ProbeCache::load(f.database(), f.surroundings());
        for _ in 0..2 {
            let error = detect_compiler(&cache.through(&banner), "tc", &f.root).unwrap_err();
            assert_eq!(error.to_string(), fresh.to_string());
        }
        assert_eq!(banner.asked(), 1);
    }

    /// Cannot start any program, and counts the attempts.
    struct NoSpawn(AtomicUsize);
    impl Executor for NoSpawn {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }

    #[test]
    fn a_probe_that_cannot_be_started_is_not_kept() {
        let f = Fixture::new();
        let none = NoSpawn(AtomicUsize::new(0));
        for _ in 0..2 {
            let cache = ProbeCache::load(f.database(), f.surroundings());
            let identity = compiler_identity(&cache.through(&none), "clang", &f.root);
            assert_eq!(identity, "clang\n<version unavailable>");
            cache.save();
        }
        assert_eq!(none.0.load(Ordering::Relaxed), 2);
        assert!(!f.database().exists());
    }

    /// A launcher stays as it is while the compiler behind it is upgraded.
    #[test]
    fn an_upgrade_behind_a_script_is_built_again() {
        let mut f = Fixture::new();
        tool(&f.bin(), "clang++", "#!/bin/sh\nexec /opt/g++ \"$@\"\n");
        // detection and the identity each ask, as without a cache
        let asked = counts(&[("clang++", 2)]);
        f.build(f.surroundings());
        assert_eq!(
            f.exec.take(),
            counts(&[("ar", 1), ("clang", 1), ("clang++", 2)])
        );
        let same = f.load(f.surroundings());
        assert!(f.prepare(&same).dirty.is_empty());
        assert_eq!(f.exec.take(), asked);

        f.exec.upgrades = 1;
        let upgraded = f.load(f.surroundings());
        assert!(!f.prepare(&upgraded).dirty.is_empty());
        assert_eq!(f.exec.take(), asked);
    }

    /// Answers as a probe that a signal ended.
    struct Killed(AtomicUsize);
    impl Executor for Killed {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Outcome {
                signal: None,
                code: None,
                stdout: "clang version 17".into(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn a_probe_that_a_signal_ended_is_not_kept() {
        let f = Fixture::new();
        let killed = Killed(AtomicUsize::new(0));
        for _ in 0..2 {
            let cache = ProbeCache::load(f.database(), f.surroundings());
            compiler_identity(&cache.through(&killed), "clang", &f.root);
            cache.save();
        }
        assert_eq!(killed.0.load(Ordering::Relaxed), 2);
        assert!(!f.database().exists());
    }

    #[test]
    fn a_tool_replaced_during_its_probe_is_not_kept() {
        let mut f = Fixture::new();
        f.exec.replaced = Some("clang++");
        f.build(f.surroundings());
        assert_eq!(
            f.exec.take(),
            counts(&[("ar", 1), ("clang", 1), ("clang++", 2)])
        );
        f.exec.replaced = None;
        f.build(f.surroundings());
        assert_eq!(f.exec.take(), counts(&[("clang++", 1)]));
    }

    /// The binary is compared before and after; the other files of the key are
    /// only looked at after the probe.
    #[test]
    fn a_file_of_installed_dir_replaced_during_its_probe_is_not_kept() {
        let f = Fixture::new();
        let mut real = Tools::at(&f.root.join("real"));
        tool(&real.bin, "clang", "old");
        real.replaced = Some("clang");
        identity_in_a_command(&f, "clang", &real);
        real.replaced = None;
        identity_in_a_command(&f, "clang", &real);
        identity_in_a_command(&f, "clang", &real);
        assert_eq!(real.take(), counts(&[("clang", 2)]));
    }

    #[test]
    fn an_unreadable_or_other_versions_file_counts_as_empty() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();
        let good = fs::read(f.database()).unwrap();
        assert_eq!(u32::from(good[0]), VERSION);
        let mut other = good.clone();
        other[0] += 1;
        // version 3 kept the answers of probes that failed
        let mut old = good.clone();
        old[0] = 3;
        for bytes in [
            &b"not a tool cache"[..],
            &[],
            &good[..good.len() / 2],
            &other,
            &old,
        ] {
            fs::write(f.database(), bytes).unwrap();
            f.build(f.surroundings());
            assert_eq!(f.exec.take(), all_once());
            f.build(f.surroundings());
            assert_eq!(f.exec.take(), []);
        }
    }

    #[test]
    fn a_failed_save_does_not_fail_the_command() {
        let f = Fixture::new();
        fs::create_dir_all(f.database()).unwrap();
        for _ in 0..2 {
            f.build(f.surroundings());
            assert_eq!(f.exec.take(), all_once());
        }
    }

    #[test]
    fn loading_alone_makes_no_build_directory() {
        let f = Fixture::new();
        f.load(f.surroundings());
        assert!(!f.root.join("build").exists());

        fs::create_dir(f.root.join("build")).unwrap();
        f.load(f.surroundings());
        f.exec.take();
        f.load(f.surroundings());
        assert_eq!(f.exec.take(), []);
    }

    #[test]
    fn the_dependencies_are_told_the_same_compilers_without_a_probe() {
        let f = Fixture::new();
        f.build(f.surroundings());
        f.exec.take();
        let project = f.load(f.surroundings()).project;
        let fresh = Tools::at(&f.bin());
        let expected = ["clang", "clang++"]
            .map(|program| compiler_identity(&fresh, program, &project.root))
            .join("\n--\n");
        assert_eq!(compilers_identity(&project, &f.exec), expected);
        assert_eq!(f.exec.take(), []);
    }

    #[test]
    fn explain_saves_no_build_record() {
        let f = Fixture::new();
        let explain = |command: &Command| {
            explain_arg(&command.project, None, &f.root, &f.exec).unwrap();
        };
        let command = f.load(f.surroundings());
        explain(&command);
        assert!(!db_path(&command.project).exists());
        // what it learned about the tools is kept
        assert!(f.database().exists());

        let saved = fs::read(db_path(&f.build(f.surroundings()).project)).unwrap();
        tool(&f.bin(), "clang", "another tool");
        let command = f.load(f.surroundings());
        explain(&command);
        assert_eq!(fs::read(db_path(&command.project)).unwrap(), saved);
    }

    #[cfg(windows)]
    #[test]
    fn windows_names_the_directories_it_searches() {
        let around = Surroundings::of_this_process();
        assert!(around.system_dir.unwrap().join("kernel32.dll").is_file());
        assert!(around.windows_dir.unwrap().join("System32").is_dir());
        assert!(around.app_dir.unwrap().is_dir());
    }
}
