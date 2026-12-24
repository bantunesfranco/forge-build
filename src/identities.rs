//! The identity of each tool program of a build: the one `forge.db` holds
//! while what it depends on is unchanged, otherwise what the program says now.

use std::{
    collections::{BTreeSet, HashMap},
    env,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    thread,
};

use crate::{
    config::vocab::Os,
    database::{Database, ToolEntry},
    executor::{CommandSpec, Executor},
    fingerprint, platform,
    tool_cache::{self, FileStamp, Host, ToolKey, XCODE_SELECT_LINK},
};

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
    pub xcode_link: Option<PathBuf>,
}

impl Surroundings {
    pub fn of_this_process() -> Surroundings {
        let app = env::current_exe().ok();
        let (system_dir, windows_dir) = system_directories();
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
            developer_dir: env::var_os("DEVELOPER_DIR")
                .map(|dir| dir.to_string_lossy().into_owned()),
            xcode_link: fs::read_link(XCODE_SELECT_LINK).ok(),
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
            xcode_link: self.xcode_link.as_deref(),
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

/// A program whose stored identity cannot be used.
struct Miss<'a> {
    program: &'a str,
    probe: CommandSpec,
    /// The binary as it was before the probe; `None` if that cannot be told.
    binary: Option<(PathBuf, FileStamp)>,
}

/// The identity of each of `programs`, run in `cwd`, and whether what `db`
/// stores changed, so needs saving. Only the programs whose stored identity
/// may be out of date are run, all at once.
pub(crate) fn of<'a>(
    programs: BTreeSet<&'a str>,
    cwd: &Path,
    db: &mut Database,
    exec: &(dyn Executor + Sync),
    surroundings: &Surroundings,
) -> (HashMap<&'a str, String>, bool) {
    let mut identities = HashMap::new();
    let mut misses = Vec::new();
    for program in programs {
        let probe = fingerprint::identity_probe(program, cwd);
        let host = surroundings.host(&probe);
        match db.tool(program) {
            Some(entry) if entry.key.holds(program, &host) => {
                identities.insert(program, entry.identity.clone());
            }
            _ => {
                let binary = tool_cache::resolve(program, &host)
                    .and_then(|path| FileStamp::of(&path).map(|stamp| (path, stamp)));
                misses.push(Miss {
                    program,
                    probe,
                    binary,
                });
            }
        }
    }

    let probed: Vec<String> = thread::scope(|s| {
        let running: Vec<_> = misses
            .iter()
            .map(|miss| {
                let program = miss.program;
                let run = move || fingerprint::compiler_identity(exec, program, cwd);
                (run, thread::Builder::new().spawn_scoped(s, run))
            })
            .collect();
        running
            .into_iter()
            .map(|(run, thread)| match thread {
                Ok(thread) => thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                // no thread to be had
                Err(_) => run(),
            })
            .collect()
    });

    let mut changed = false;
    for (miss, identity) in misses.into_iter().zip(probed) {
        // Stored only if the binary stayed as it was, or the identity might be
        // that of the one it replaced.
        if !fingerprint::probe_failed(miss.program, &identity)
            && let Some(binary) = miss.binary
            && let Some(key) =
                ToolKey::new(miss.program, &identity, &surroundings.host(&miss.probe))
            && key.files.first() == Some(&binary)
        {
            let identity = identity.clone();
            changed |= db.set_tool(miss.program, ToolEntry { identity, key });
        }
        identities.insert(miss.program, identity);
    }
    (identities, changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        build::{BuildOptions, BuildPlan, build_in, db_path, prepare_in},
        configure::model::Invocation,
        executor::{CommandSpec, Outcome},
        explain::explain_arg,
        fingerprint::{command_hash, compiler_identity},
        graph::Graph,
        project::Project,
        run_log::RunLog,
    };
    use std::{
        collections::BTreeMap,
        fs::{self, File},
        io,
        sync::Mutex,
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
        /// `--version` fails.
        broken: bool,
        /// A tool that is replaced while it is probed.
        replaced: Option<&'static str>,
    }

    impl Tools {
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
                    "clang version 17.0.0\nTarget: x86_64-pc-linux-gnu\nInstalledDir: {}\n",
                    self.bin.display()
                );
                if self.replaced == Some(spec.program.as_str()) {
                    tool(&self.bin, &spec.program, "replaced during the probe");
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

    /// A project of one C library and one C++ program, so three tools, which
    /// are fake files in `bin`.
    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        project: Project,
        graph: Graph,
        exec: Tools,
        /// Each tool program the commands name, sorted.
        programs: Vec<String>,
    }

    impl Fixture {
        /// The toolchain names `clang` and `clang++`, or with `absolute` their
        /// full paths, which no `PATH` is needed for.
        fn new(absolute: bool) -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let bin = root.join("bin");
            let (c, cxx) = if absolute {
                (file(&bin, "clang"), file(&bin, "clang++"))
            } else {
                ("clang".into(), "clang++".into())
            };
            fs::write(root.join("project.toml"), MANIFEST).unwrap();
            fs::write(
                root.join("toolchain.toml"),
                format!(
                    "[toolchain]\nc = '{}'\ncxx = '{}'\n",
                    c.display(),
                    cxx.display()
                ),
            )
            .unwrap();
            fs::write(root.join("a.c"), "").unwrap();
            fs::write(root.join("main.cpp"), "").unwrap();
            let exec = Tools {
                bin: bin.clone(),
                ..Tools::default()
            };
            // a target of its own, so the fake commands are the same on any host
            let inv = Invocation {
                toolchain: Some(root.join("toolchain.toml")),
                target: Some("x86_64-linux".into()),
                ..Invocation::default()
            };
            let project = Project::load(&root.join("project.toml"), &inv, &exec).unwrap();
            let graph = Graph::from_project(&project).unwrap();
            let programs: BTreeSet<String> = graph
                .tasks
                .iter()
                .map(|t| crate::build::command_for(t, &project).program)
                .collect();
            assert_eq!(programs.len(), 3, "{programs:?}");
            for program in &programs {
                if !Path::new(program).is_absolute() {
                    tool(&bin, program, "tool");
                } else {
                    let stem = Path::new(program).file_stem().unwrap().to_str().unwrap();
                    tool(&bin, stem, "tool");
                }
            }
            exec.take(); // what loading the project ran
            Fixture {
                _dir: dir,
                root,
                project,
                graph,
                exec,
                programs: programs.into_iter().collect(),
            }
        }

        fn bin(&self) -> PathBuf {
            self.root.join("bin")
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
                xcode_link: None,
            }
        }

        fn prepare(&self, surroundings: &Surroundings) -> BuildPlan {
            prepare_in(&self.graph, &self.project, &self.exec, surroundings)
        }

        fn build(&self, surroundings: &Surroundings) {
            let opts = BuildOptions {
                jobs: 2,
                ..BuildOptions::default()
            };
            let log = RunLog::disabled();
            build_in(
                &self.project,
                &self.graph,
                &self.exec,
                opts,
                &log,
                surroundings,
            )
            .unwrap();
        }

        fn database(&self) -> Database {
            Database::load_or_empty(&db_path(&self.project))
        }

        /// Each of `programs`, probed once.
        fn once(&self, programs: &[&str]) -> Vec<(String, usize)> {
            programs.iter().map(|p| (p.to_string(), 1)).collect()
        }

        fn all_once(&self) -> Vec<(String, usize)> {
            self.programs.iter().map(|p| (p.clone(), 1)).collect()
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_names_the_directories_it_searches() {
        let around = Surroundings::of_this_process();
        assert!(around.system_dir.unwrap().join("kernel32.dll").is_file());
        assert!(around.windows_dir.unwrap().join("System32").is_dir());
        assert!(around.app_dir.unwrap().is_dir());
    }

    #[test]
    fn a_second_build_probes_nothing() {
        let f = Fixture::new(false);
        let around = f.surroundings();
        let first = f.prepare(&around);
        assert_eq!(f.exec.take(), f.all_once());
        assert!(first.tools_changed);

        f.build(&around);
        assert_eq!(f.exec.take(), f.all_once());

        let second = f.prepare(&around);
        assert_eq!(f.exec.take(), []);
        assert!(!second.tools_changed);
        assert!(second.dirty.is_empty(), "{:?}", second.dirty);
        assert_eq!(second.hashes, first.hashes);
    }

    #[test]
    fn a_cached_identity_hashes_as_a_probed_one_does() {
        let f = Fixture::new(false);
        let around = f.surroundings();
        f.build(&around);
        let plan = f.prepare(&around);
        for (spec, hash) in plan.specs.iter().zip(&plan.hashes) {
            let identity = compiler_identity(&f.exec, &spec.program, &f.project.root);
            assert_eq!(*hash, command_hash(spec, &identity), "{}", spec.display());
        }
    }

    #[test]
    fn a_touched_tool_is_probed_again_and_the_up_to_date_build_saves_that() {
        let f = Fixture::new(false);
        let around = f.surroundings();
        f.build(&around);
        f.exec.take();
        let binary = file(&f.bin(), "clang++");

        for touch in ["size", "time"] {
            match touch {
                "size" => tool(&f.bin(), "clang++", "another tool"),
                _ => File::options()
                    .write(true)
                    .open(&binary)
                    .unwrap()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                    .unwrap(),
            }
            let before = f.database().tool("clang++").unwrap().key.clone();
            let plan = f.prepare(&around);
            assert_eq!(f.exec.take(), f.once(&["clang++"]), "{touch}");
            assert!(plan.tools_changed && plan.dirty.is_empty(), "{touch}");

            f.build(&around);
            assert_eq!(f.exec.take(), f.once(&["clang++"]), "{touch}");
            assert_ne!(f.database().tool("clang++").unwrap().key, before);
            f.build(&around);
            assert_eq!(f.exec.take(), [], "{touch}: the new key was saved");
        }
    }

    #[test]
    fn a_new_clang_configuration_file_is_noticed() {
        let f = Fixture::new(false);
        let around = f.surroundings();
        f.build(&around);
        f.exec.take();
        fs::write(f.bin().join("x86_64-pc-linux-gnu.cfg"), "-O2").unwrap();
        f.prepare(&around);
        assert_eq!(f.exec.take(), f.all_once());
    }

    #[test]
    fn a_changed_xcode_selection_probes_again() {
        let f = Fixture::new(false);
        let mac = |developer_dir: &str, link: &str| Surroundings {
            os: Os::Macos,
            developer_dir: Some(developer_dir.into()),
            xcode_link: Some(link.into()),
            ..f.surroundings()
        };
        f.build(&mac("/a", "/b"));
        f.exec.take();
        f.prepare(&mac("/a", "/b"));
        assert_eq!(f.exec.take(), []);
        for around in [mac("/a", "/c"), mac("/d", "/b")] {
            f.prepare(&around);
            assert_eq!(f.exec.take(), f.all_once());
        }
    }

    #[test]
    fn another_path_to_search_probes_again() {
        let f = Fixture::new(false);
        f.build(&f.surroundings());
        f.exec.take();
        let other = f.root.join("other");
        tool(&other, "clang", "tool");
        let around = Surroundings {
            path: Some(std::env::join_paths([other, f.bin()]).unwrap()),
            ..f.surroundings()
        };
        f.prepare(&around);
        assert_eq!(f.exec.take(), f.once(&["clang"]));
    }

    #[test]
    fn a_program_that_cannot_be_resolved_is_probed_every_time() {
        let f = Fixture::new(false);
        let around = Surroundings {
            path: Some(f.root.join("nowhere").into_os_string()),
            ..f.surroundings()
        };
        for _ in 0..2 {
            let plan = f.prepare(&around);
            assert_eq!(f.exec.take(), f.all_once());
            assert!(!plan.tools_changed);
            for program in &f.programs {
                assert_eq!(plan.db.tool(program), None);
            }
        }
    }

    #[test]
    fn a_failed_probe_is_not_stored() {
        let mut f = Fixture::new(false);
        f.exec.broken = true;
        let around = f.surroundings();
        for _ in 0..2 {
            let plan = f.prepare(&around);
            assert_eq!(f.exec.take(), f.all_once());
            assert!(!plan.tools_changed);
            for program in &f.programs {
                assert_eq!(plan.db.tool(program), None);
            }
        }
    }

    #[test]
    fn a_tool_replaced_during_its_probe_is_not_stored() {
        let mut f = Fixture::new(false);
        f.exec.replaced = Some("clang++");
        let plan = f.prepare(&f.surroundings());
        assert_eq!(plan.db.tool("clang++"), None);
        assert!(plan.db.tool("clang").is_some());
    }

    #[test]
    fn neither_prepare_nor_explain_saves() {
        // absolute programs, as `explain` sees this process's own `PATH`
        let f = Fixture::new(true);
        let explain = || explain_arg(&f.project, None, &f.root, &f.exec).unwrap();
        let database = db_path(&f.project);
        explain();
        assert!(!database.exists());

        f.build(&f.surroundings());
        let saved = fs::read(&database).unwrap();
        tool(&f.bin(), "clang", "another tool");
        assert!(f.prepare(&f.surroundings()).tools_changed);
        explain();
        assert_eq!(fs::read(&database).unwrap(), saved);
    }
}
