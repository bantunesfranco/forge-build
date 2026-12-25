//! The cache of `system` dependency probes (`deps.db`, design, "Dependency
//! cache"). `pkg-config` and CMake are fakes, and so are the environment and
//! the program search; the library, `.pc` and include files are real files in a
//! temporary directory, so the checks on their size and time are real.
mod common;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use common::{Fixture, VersionStub};
use forge_build::{
    configure::model::Invocation,
    deps::{
        Prepared,
        cache::{DEPS_DB_FILE, DEPS_DB_VERSION, DepCache, DepsDb},
        system::{Env, Host, prepare_system_with},
    },
    executor::path_arg,
    interrupt::Interrupt,
    project::Project,
    run_log::{RunHeader, RunLog},
};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
    "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"zlib\"]\n",
    "[dependency.zlib]\nkind = \"system\"\nfind = \"zlib\"\n",
);

/// `path` as `pkg-config` prints it: a backslash before each space.
fn escaped(path: &Path) -> String {
    path.display().to_string().replace(' ', "\\ ")
}

/// A moment well in the past, and one a minute later.
fn before() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_000_000_000)
}

fn after() -> SystemTime {
    before() + Duration::from_secs(60)
}

/// Sets the modification time of a file or a directory.
fn set_mtime(path: &Path, time: SystemTime) {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // A directory is opened with backup semantics.
        options.write(true).custom_flags(0x0200_0000);
    }
    options
        .open(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .set_modified(time)
        .unwrap();
}

/// The names of the shared and the static library of `z` on the machine the
/// tests run on, as forge looks for them for the clang the fixture uses.
fn host_libraries() -> (&'static str, &'static str) {
    match std::env::consts::OS {
        "macos" => ("libz.dylib", "libz.a"),
        "windows" => ("libz.dll.a", "libz.a"),
        _ => ("libz.so", "libz.a"),
    }
}

/// The package on the fake machine, and what the fake tools say about it.
struct World {
    f: Fixture,
    dir: tempfile::TempDir,
    calls: RefCell<Vec<String>>,
    /// What the fake search finds for any program name.
    program: RefCell<Option<PathBuf>>,
    vars: RefCell<BTreeMap<String, String>>,
    /// `pkg-config` does not know the package, and CMake does.
    only_cmake: Cell<bool>,
    /// Neither knows it.
    missing: Cell<bool>,
    /// What the tools print for `--cflags --libs`, instead of the package's.
    flags: RefCell<Option<String>>,
    /// The packages `pkg-config` says each one requires, one line each, and
    /// the same for the private requirements.
    requires: RefCell<BTreeMap<String, Vec<String>>>,
    requires_private: RefCell<BTreeMap<String, Vec<String>>>,
    /// The directory of the `.pc` file of each package (`pc` by default).
    pc_dirs: RefCell<BTreeMap<String, PathBuf>>,
    /// `--variable=pcfiledir` fails.
    pcfiledir_fails: Cell<bool>,
    /// The directories `pkg-config` looks in by itself (`pc` by default), or
    /// `None` when it cannot say.
    pc_path: RefCell<Option<Vec<PathBuf>>>,
    /// The flag of the next commands.
    interrupt: RefCell<Interrupt>,
    /// A tool command with this in it presses Ctrl-C.
    press_on: Cell<Option<&'static str>>,
}

/// What one probe did.
struct Probed {
    prepared: Result<Prepared, String>,
    said: Vec<String>,
    /// The commands the fake tools ran.
    ran: Vec<String>,
}

impl World {
    fn new() -> World {
        let f = Fixture::new(MANIFEST);
        f.touch("main.c");
        // With a space in its name, as a user's directory may have: `pkg-config`
        // writes such a path with a backslash before the space (`escaped`).
        let dir = tempfile::Builder::new()
            .prefix("forge dep cache ")
            .tempdir()
            .unwrap();
        for sub in ["lib", "include", "pc"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let w = World {
            f,
            dir,
            calls: RefCell::new(Vec::new()),
            program: RefCell::new(Some(PathBuf::from("pkg-config-one"))),
            vars: RefCell::new(BTreeMap::new()),
            only_cmake: Cell::new(false),
            missing: Cell::new(false),
            flags: RefCell::new(None),
            requires: RefCell::new(BTreeMap::new()),
            requires_private: RefCell::new(BTreeMap::new()),
            pc_dirs: RefCell::new(BTreeMap::new()),
            pcfiledir_fails: Cell::new(false),
            pc_path: RefCell::new(None),
            interrupt: RefCell::new(Interrupt::new()),
            press_on: Cell::new(None),
        };
        *w.pc_path.borrow_mut() = Some(vec![w.pc_dir()]);
        fs::write(w.lib(), "the library").unwrap();
        fs::write(w.pc(), "Name: zlib\n").unwrap();
        for path in [
            w.lib(),
            w.pc(),
            w.pc_dir(),
            w.include(),
            w.dir.path().join("lib"),
        ] {
            set_mtime(&path, before());
        }
        w
    }

    /// The directory `pkg-config` finds `.pc` files in.
    fn pc_dir(&self) -> PathBuf {
        self.dir.path().join("pc")
    }

    /// A `.pc` file for `module` in `dir`, as old as the others.
    fn add_pc(&self, dir: &Path, module: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let file = dir.join(format!("{module}.pc"));
        fs::write(&file, format!("Name: {module}\n")).unwrap();
        set_mtime(&file, before());
        set_mtime(dir, before());
        self.pc_dirs
            .borrow_mut()
            .insert(module.to_string(), dir.to_path_buf());
        file
    }

    /// Makes `module` required by `package`, with a `.pc` file of its own.
    fn require(&self, package: &str, module: &str, private: bool) -> PathBuf {
        let list = if private {
            &self.requires_private
        } else {
            &self.requires
        };
        list.borrow_mut()
            .entry(package.to_string())
            .or_default()
            .push(format!("{module} >= 1.0"));
        self.add_pc(&self.pc_dir(), module)
    }

    fn lib(&self) -> PathBuf {
        self.dir.path().join("lib").join(host_libraries().0)
    }

    fn pc(&self) -> PathBuf {
        self.dir.path().join("pc").join("zlib.pc")
    }

    fn include(&self) -> PathBuf {
        self.dir.path().join("include")
    }

    fn flags(&self) -> String {
        if let Some(flags) = self.flags.borrow().clone() {
            return flags;
        }
        format!(
            "-I{} -L{} -lz",
            escaped(&self.include()),
            escaped(&self.dir.path().join("lib"))
        )
    }

    fn project(&self, log: Option<Arc<RunLog>>) -> Project {
        let inv = Invocation {
            log,
            ..self.f.invocation()
        };
        Project::load_unprepared(&self.f.manifest(), &inv, &VersionStub).unwrap()
    }

    fn cache_file(&self, project: &Project) -> PathBuf {
        project.root.join(project.build_dir()).join(DEPS_DB_FILE)
    }

    /// One command's probe, as a new `forge` process would run it: the project
    /// is loaded again and the cache comes from the file.
    fn run(&self) -> Probed {
        self.run_with("clang 17", None, &|_| {})
    }

    fn run_with(
        &self,
        identity: &str,
        log: Option<Arc<RunLog>>,
        tweak: &dyn Fn(&mut Project),
    ) -> Probed {
        let mut project = self.project(log);
        project.interrupt = self.interrupt.borrow().clone();
        tweak(&mut project);
        let unit = project
            .configured
            .units
            .iter()
            .position(|u| u.name == "zlib")
            .unwrap();
        let mut cache = DepCache::open(&project, identity.to_string());
        let before = self.calls.borrow().len();

        let run = |program: &str, args: &[String], _: &Env, out: &mut String| {
            let line = format!("{program} {}", args.join(" "));
            self.calls.borrow_mut().push(line.clone());
            out.push_str(&format!("ran {line}\n"));
            if self.press_on.get().is_some_and(|on| line.contains(on)) {
                self.interrupt.borrow().set();
            }
            let args = args.join(" ");
            if self.missing.get() {
                return Err("not found".to_string());
            }
            if args == "--variable pc_path pkg-config" {
                return match &*self.pc_path.borrow() {
                    Some(dirs) => Ok(format!(
                        "{}\n",
                        std::env::join_paths(dirs).unwrap().display()
                    )),
                    None => Err("no pc_path".to_string()),
                };
            }
            if self.only_cmake.get() && program != "cmake" {
                return Err("not found".to_string());
            }
            if let Some(module) = args.strip_prefix("--variable=pcfiledir ") {
                if self.pcfiledir_fails.get() {
                    return Err("no pcfiledir".to_string());
                }
                let dirs = self.pc_dirs.borrow();
                let dir = dirs.get(module).cloned().unwrap_or_else(|| self.pc_dir());
                return Ok(format!("{}\n", dir.display()));
            }
            for (flag, list) in [
                ("--print-requires ", &self.requires),
                ("--print-requires-private ", &self.requires_private),
            ] {
                if let Some(module) = args.strip_prefix(flag) {
                    let lines = list.borrow().get(module).cloned().unwrap_or_default();
                    return Ok(lines.iter().map(|l| format!("{l}\n")).collect());
                }
            }
            if program == "cmake" || args.contains("--cflags") {
                return Ok(format!("{}\n", self.flags()));
            }
            Ok(String::new())
        };
        let var = |key: &str| self.vars.borrow().get(key).cloned();
        let search = |_: &str| self.program.borrow().clone();
        let host = Host {
            run: &run,
            var: &var,
            program: &search,
        };
        let prepared =
            prepare_system_with(&mut project, unit, &host, &mut cache).map_err(|e| e.to_string());
        cache.save();
        Probed {
            prepared,
            said: cache.said().to_vec(),
            ran: self.calls.borrow()[before..].to_vec(),
        }
    }

    fn set_var(&self, name: &str, value: &str) {
        self.vars
            .borrow_mut()
            .insert(name.to_string(), value.to_string());
    }
}

#[test]
fn the_second_probe_is_reused_and_runs_nothing() {
    let w = World::new();
    let first = w.run();
    let found = first.prepared.unwrap();
    assert!(!first.ran.is_empty());
    assert!(first.said.is_empty(), "no entry, nothing to say");
    assert_eq!(found.libs, ["z"]);
    assert_eq!(found.pkg_config.as_deref(), Some("zlib"));

    let second = w.run();
    assert_eq!(second.ran, Vec::<String>::new());
    let reused = second.prepared.unwrap();
    // The same answer, with what the mode that found it adds.
    assert_eq!(reused.libs, found.libs);
    assert_eq!(reused.include, found.include);
    assert_eq!(reused.lib_dirs, found.lib_dirs);
    assert_eq!(reused.pkg_config.as_deref(), Some("zlib"));
}

#[test]
fn the_probe_asks_for_the_pc_files_and_where_they_are_looked_for_after_a_find() {
    let w = World::new();
    let first = w.run();
    let after_the_find: Vec<&str> = first
        .ran
        .iter()
        .skip_while(|c| !c.contains("--cflags"))
        .skip(1)
        .map(String::as_str)
        .collect();
    assert_eq!(
        after_the_find,
        [
            "pkg-config --variable=pcfiledir zlib",
            "pkg-config --print-requires zlib",
            "pkg-config --variable pc_path pkg-config",
        ]
    );
}

#[test]
fn what_cmake_found_is_reused_as_what_cmake_found() {
    let w = World::new();
    w.only_cmake.set(true);
    let first = w.run().prepared.unwrap();
    assert_eq!(first.pkg_config, None);

    // The `.pc` file is not asked for: `pkg-config` did not find it.
    let second = w.run();
    assert_eq!(second.ran, Vec::<String>::new());
    let reused = second.prepared.unwrap();
    assert_eq!(reused.pkg_config, None);
    assert_eq!(reused.libs, ["z"]);
    // Library file, include directory and the directory of the `.pc` files.
    assert_eq!(
        second.said,
        ["Using cached zlib (inputs and 3 files unchanged)"]
    );
}

#[test]
fn a_reused_probe_says_why_with_verbose() {
    let w = World::new();
    w.run().prepared.unwrap();
    // The library file, the `.pc` file, the directory it is in and the
    // include directory.
    assert_eq!(
        w.run().said,
        ["Using cached zlib (inputs and 4 files unchanged)"]
    );
}

#[test]
fn each_input_of_the_key_invalidates_the_result() {
    for var in [
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
        "CMAKE_PREFIX_PATH",
        "CMAKE_MODULE_PATH",
        "CMAKE_FRAMEWORK_PATH",
        "CMAKE_APPBUNDLE_PATH",
        "PATH",
    ] {
        let w = World::new();
        w.run().prepared.unwrap();
        // Absolute on every host: a relative search directory makes a
        // result uncacheable.
        let elsewhere = w.dir.path().join("somewhere-else");
        w.set_var(var, elsewhere.to_str().unwrap());
        let again = w.run();
        assert!(!again.ran.is_empty(), "{var}");
        assert_eq!(
            again.said,
            [format!("Probing zlib: {var} changed")],
            "{var}"
        );
        // The new result is recorded: with the variable as it is now it is
        // reused, and when the variable is set to nothing it is not.
        assert!(w.run().ran.is_empty(), "{var}");
        w.set_var(var, "");
        assert!(!w.run().ran.is_empty(), "{var} set but empty");
    }
}

#[test]
fn the_compiler_identity_the_pkg_config_program_and_the_sysroot_invalidate_too() {
    let w = World::new();
    w.run().prepared.unwrap();

    let again = w.run_with("clang 18", None, &|_| {});
    assert!(!again.ran.is_empty());
    assert_eq!(again.said, ["Probing zlib: compiler changed"]);
    assert!(w.run_with("clang 18", None, &|_| {}).ran.is_empty());

    *w.program.borrow_mut() = Some(PathBuf::from("pkg-config-two"));
    let again = w.run_with("clang 18", None, &|_| {});
    assert_eq!(again.said, ["Probing zlib: pkg-config changed"]);
    assert!(!again.ran.is_empty());

    // A `pkg-config` that is gone is a change as well.
    *w.program.borrow_mut() = None;
    let again = w.run_with("clang 18", None, &|_| {});
    assert_eq!(again.said, ["Probing zlib: pkg-config changed"]);

    let sysroot = w.dir.path().join("sysroot");
    let with_sysroot = |p: &mut Project| p.toolchains.sysroot = Some(sysroot.clone());
    let again = w.run_with("clang 18", None, &with_sysroot);
    assert_eq!(again.said, ["Probing zlib: sysroot changed"]);
    assert!(!again.ran.is_empty());
    assert!(w.run_with("clang 18", None, &with_sysroot).ran.is_empty());
}

#[test]
fn another_package_name_invalidates() {
    let w = World::new();
    w.run().prepared.unwrap();
    w.f.write(
        "project.toml",
        &MANIFEST.replace("find = \"zlib\"", "find = \"zlib-ng\""),
    );
    let again = w.run();
    assert_eq!(again.said, ["Probing zlib: find changed"]);
    assert!(!again.ran.is_empty());
}

#[test]
fn a_changed_library_file_invalidates() {
    // Its size.
    let w = World::new();
    w.run().prepared.unwrap();
    fs::write(w.lib(), "a longer library").unwrap();
    set_mtime(&w.lib(), before());
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&w.lib()))]
    );
    assert!(!again.ran.is_empty());
    assert!(w.run().ran.is_empty(), "the new file is what is recorded");

    // Only its time.
    set_mtime(&w.lib(), after());
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&w.lib()))]
    );

    // A shared library that appears next to a static one changes what links.
    let w = World::new();
    fs::write(w.dir.path().join("lib").join(host_libraries().1), "static").unwrap();
    fs::remove_file(w.lib()).unwrap();
    w.run().prepared.unwrap();
    assert!(w.run().ran.is_empty());
    fs::write(w.lib(), "shared").unwrap();
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&w.lib()))]
    );
}

#[test]
fn a_changed_pc_file_invalidates() {
    let w = World::new();
    w.run().prepared.unwrap();
    set_mtime(&w.pc(), after());
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&w.pc()))]
    );
    assert!(!again.ran.is_empty());

    fs::write(w.pc(), "Name: zlib\nVersion: 2\n").unwrap();
    assert!(!w.run().ran.is_empty());
    assert!(w.run().ran.is_empty());
}

#[test]
fn a_changed_pc_file_of_a_required_package_invalidates() {
    let w = World::new();
    let child = w.require("zlib", "child", false);
    // A requirement of the requirement.
    let grandchild = w.require("child", "grandchild", false);
    w.run().prepared.unwrap();
    assert!(w.run().ran.is_empty());

    for file in [&child, &grandchild] {
        set_mtime(file, after());
        let again = w.run();
        assert_eq!(
            again.said,
            [format!("Probing zlib: {} changed", path_arg(file))]
        );
        assert!(!again.ran.is_empty());
        assert!(w.run().ran.is_empty(), "the new time is what is recorded");
    }
}

#[test]
fn a_private_requirement_counts_when_the_probe_asked_for_static_libraries() {
    // A shared library: the private requirements are not part of the answer.
    let w = World::new();
    let private = w.require("zlib", "hidden", true);
    let first = w.run();
    first.prepared.unwrap();
    assert!(
        !first
            .ran
            .iter()
            .any(|c| c.contains("--print-requires-private")),
        "{:?}",
        first.ran
    );
    set_mtime(&private, after());
    assert!(w.run().ran.is_empty());

    // A static archive alone: they are.
    let w = World::new();
    let private = w.require("zlib", "hidden", true);
    fs::write(w.dir.path().join("lib").join(host_libraries().1), "static").unwrap();
    fs::remove_file(w.lib()).unwrap();
    let first = w.run();
    first.prepared.unwrap();
    assert!(
        first
            .ran
            .contains(&"pkg-config --print-requires-private zlib".to_string()),
        "{:?}",
        first.ran
    );
    assert!(w.run().ran.is_empty());
    set_mtime(&private, after());
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&private))]
    );
}

#[test]
fn a_package_that_requires_itself_or_twice_is_asked_about_once() {
    let w = World::new();
    w.require("zlib", "child", false);
    w.require("zlib", "child", false);
    w.require("child", "zlib", false);
    let first = w.run();
    first.prepared.unwrap();
    let asked = |what: &str| first.ran.iter().filter(|c| c.contains(what)).count();
    assert_eq!(asked("--variable=pcfiledir zlib"), 1, "{:?}", first.ran);
    assert_eq!(asked("--variable=pcfiledir child"), 1, "{:?}", first.ran);
    assert!(w.run().ran.is_empty());
}

#[test]
fn a_result_whose_pc_metadata_cannot_be_listed_is_used_but_not_cached() {
    let cached = |w: &World| {
        DepsDb::load_or_empty(&w.cache_file(&w.project(None)))
            .system
            .contains_key("zlib")
    };

    // `pkg-config` cannot say where the `.pc` file is.
    let w = World::new();
    w.pcfiledir_fails.set(true);
    let first = w.run();
    assert_eq!(first.prepared.unwrap().libs, ["z"]);
    assert!(!cached(&w));
    assert!(!w.run().ran.is_empty());

    // It says a directory that has no such `.pc` file.
    let w = World::new();
    w.pc_dirs
        .borrow_mut()
        .insert("zlib".into(), w.dir.path().join("nowhere"));
    w.run().prepared.unwrap();
    assert!(!cached(&w));

    // A requirement it cannot place.
    let w = World::new();
    w.require("zlib", "child", false);
    w.pc_dirs
        .borrow_mut()
        .insert("child".into(), w.dir.path().join("nowhere"));
    w.run().prepared.unwrap();
    assert!(!cached(&w));

    // The directories it looks in cannot be told.
    let w = World::new();
    *w.pc_path.borrow_mut() = None;
    w.run().prepared.unwrap();
    assert!(!cached(&w));
    assert!(!w.run().ran.is_empty());

    // The same for what CMake found, when there is a `pkg-config` to ask.
    let w = World::new();
    w.only_cmake.set(true);
    *w.pc_path.borrow_mut() = None;
    w.run().prepared.unwrap();
    assert!(!cached(&w));
    // Without one there is nothing to ask.
    *w.program.borrow_mut() = None;
    w.run().prepared.unwrap();
    assert!(cached(&w));
}

#[test]
fn a_pc_file_installed_later_invalidates_what_cmake_found() {
    let w = World::new();
    w.only_cmake.set(true);
    w.run().prepared.unwrap();
    assert!(w.run().ran.is_empty());

    // `pkg-config` would now find the package.
    let installed = w.add_pc(&w.pc_dir(), "other");
    set_mtime(&w.pc_dir(), after());
    assert!(installed.is_file());
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&w.pc_dir()))]
    );
    assert!(!again.ran.is_empty());
    assert!(w.run().ran.is_empty());

    // The same in a directory of PKG_CONFIG_PATH, even one that did not exist.
    let extra = w.dir.path().join("extra");
    w.set_var("PKG_CONFIG_PATH", extra.to_str().unwrap());
    w.run().prepared.unwrap();
    assert!(w.run().ran.is_empty());
    w.add_pc(&extra, "thing");
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&extra))]
    );
    assert!(w.run().ran.is_empty());
    fs::write(extra.join("another.pc"), "").unwrap();
    set_mtime(&extra, after());
    assert!(!w.run().ran.is_empty());
}

#[test]
fn a_pc_file_installed_later_invalidates_what_pkg_config_found() {
    let w = World::new();
    w.run().prepared.unwrap();
    w.add_pc(&w.pc_dir(), "earlier");
    set_mtime(&w.pc_dir(), after());
    assert_eq!(
        w.run().said,
        [format!("Probing zlib: {} changed", path_arg(&w.pc_dir()))]
    );
}

#[test]
fn pkg_config_libdir_replaces_what_pkg_config_looks_in_by_itself() {
    let w = World::new();
    let libdir = w.dir.path().join("libdir");
    fs::create_dir_all(&libdir).unwrap();
    set_mtime(&libdir, before());
    w.set_var("PKG_CONFIG_LIBDIR", libdir.to_str().unwrap());
    let first = w.run();
    first.prepared.unwrap();
    assert!(
        !first.ran.iter().any(|c| c.contains("pc_path")),
        "{:?}",
        first.ran
    );
    assert!(w.run().ran.is_empty());

    // Its directories are the ones that count, not `pc_path`'s.
    set_mtime(&w.pc_dir(), after());
    assert!(w.run().ran.is_empty());
    set_mtime(&libdir, after());
    assert_eq!(
        w.run().said,
        [format!("Probing zlib: {} changed", path_arg(&libdir))]
    );
}

#[test]
fn a_relative_search_directory_cannot_be_checked() {
    let w = World::new();
    w.set_var("PKG_CONFIG_PATH", "relative/dir");
    w.run().prepared.unwrap();
    assert!(!w.run().ran.is_empty());
}

#[test]
fn a_changed_include_directory_invalidates() {
    let w = World::new();
    w.run().prepared.unwrap();
    // A header added to it.
    fs::write(w.include().join("zlib.h"), "").unwrap();
    set_mtime(&w.include(), after());
    let again = w.run();
    assert_eq!(
        again.said,
        [format!("Probing zlib: {} changed", path_arg(&w.include()))]
    );
    assert!(!again.ran.is_empty());
}

#[test]
fn a_package_that_is_not_found_is_an_error_and_is_not_cached() {
    let w = World::new();
    w.missing.set(true);
    let first = w.run();
    let error = first.prepared.unwrap_err();
    assert!(
        error.contains("cannot find system package `zlib`"),
        "{error}"
    );
    assert!(
        !w.cache_file(&w.project(None)).exists(),
        "nothing to save for a failure"
    );

    // Installing it is noticed at once.
    w.missing.set(false);
    let second = w.run();
    assert!(!second.ran.is_empty());
    second.prepared.unwrap();

    // And a package that goes away is not served from the cache, and the
    // failure removes its entry.
    w.missing.set(true);
    fs::remove_file(w.lib()).unwrap();
    assert!(w.run().prepared.is_err());
    w.missing.set(false);
    fs::write(w.lib(), "the library").unwrap();
    set_mtime(&w.lib(), before());
    let back = w.run();
    assert!(!back.ran.is_empty(), "the failure removed the entry");
    assert!(back.said.is_empty(), "no entry, nothing to say");
}

#[test]
fn a_result_with_nothing_to_validate_is_not_cached() {
    let w = World::new();
    // No library file, no `.pc` file, no include directory.
    fs::remove_file(w.lib()).unwrap();
    fs::remove_file(w.pc()).unwrap();
    fs::remove_dir(w.include()).unwrap();
    w.run().prepared.unwrap();
    let project = w.project(None);
    assert!(
        DepsDb::load_or_empty(&w.cache_file(&project))
            .system
            .is_empty()
    );
    let again = w.run();
    assert!(!again.ran.is_empty());
    assert!(again.said.is_empty());

    // A library that is only named (`-lz`, no directory) and no `.pc` file
    // either: nothing validates it. (With a `pkg-config` there are the
    // directories it looks in.)
    let w = World::new();
    w.only_cmake.set(true);
    *w.program.borrow_mut() = None;
    fs::remove_file(w.lib()).unwrap();
    fs::remove_dir(w.include()).unwrap();
    w.run().prepared.unwrap();
    assert!(!w.run().ran.is_empty());

    // Relative paths do not count either: they depend on where the tool ran.
    let w = World::new();
    w.only_cmake.set(true);
    *w.program.borrow_mut() = None;
    *w.flags.borrow_mut() = Some("-Irel/include -Lrel/lib -lz rel/libz.a".to_string());
    w.run().prepared.unwrap();
    assert!(!w.run().ran.is_empty());
}

#[test]
fn a_library_named_by_its_path_validates_the_result() {
    let w = World::new();
    w.only_cmake.set(true);
    fs::remove_dir(w.include()).unwrap();
    *w.flags.borrow_mut() = Some(escaped(&w.lib()));
    w.run().prepared.unwrap();
    assert!(w.run().ran.is_empty());
    set_mtime(&w.lib(), after());
    assert_eq!(
        w.run().said,
        [format!("Probing zlib: {} changed", path_arg(&w.lib()))]
    );
}

#[test]
fn an_entry_that_stopped_validating_is_dropped_from_the_file() {
    let w = World::new();
    w.run().prepared.unwrap();
    let project = w.project(None);
    let file = w.cache_file(&project);
    assert!(DepsDb::load_or_empty(&file).system.contains_key("zlib"));

    // Everything it names is gone: it is probed again and cannot be recorded.
    fs::remove_file(w.lib()).unwrap();
    fs::remove_file(w.pc()).unwrap();
    fs::remove_dir(w.include()).unwrap();
    w.run().prepared.unwrap();
    assert!(!DepsDb::load_or_empty(&file).system.contains_key("zlib"));
}

#[test]
fn refresh_probes_again_and_records_the_new_result() {
    let w = World::new();
    w.run().prepared.unwrap();
    assert!(w.run().ran.is_empty());

    let refresh = |p: &mut Project| p.refresh_deps = true;
    let forced = w.run_with("clang 17", None, &refresh);
    assert!(!forced.ran.is_empty());
    assert_eq!(forced.said, ["Probing zlib: --refresh-deps given"]);

    // What it found is what the next run uses.
    fs::write(w.lib(), "changed").unwrap();
    set_mtime(&w.lib(), before());
    let forced = w.run_with("clang 17", None, &refresh);
    assert!(!forced.ran.is_empty());
    let next = w.run();
    assert!(next.ran.is_empty(), "{:?}", next.said);
}

#[test]
fn a_corrupt_or_older_file_is_ignored_and_replaced() {
    let w = World::new();
    w.run().prepared.unwrap();
    let file = w.cache_file(&w.project(None));

    fs::write(&file, b"not a cache at all").unwrap();
    let again = w.run();
    assert!(!again.ran.is_empty());
    again.prepared.unwrap();
    assert!(w.run().ran.is_empty(), "a good file was written over it");

    // The same entries, in a file of an older version.
    let mut db = DepsDb::load_or_empty(&file);
    assert!(db.system.contains_key("zlib"));
    db.version = DEPS_DB_VERSION - 1;
    db.save(&file).unwrap();
    let again = w.run();
    assert!(!again.ran.is_empty());
    assert!(w.run().ran.is_empty());
    assert_eq!(DepsDb::load_or_empty(&file).version, DEPS_DB_VERSION);
}

#[test]
fn a_version_1_cache_is_ignored_and_the_package_probed_again() {
    let w = World::new();
    w.run().prepared.unwrap();
    let file = w.cache_file(&w.project(None));

    // What forge 0.3.0 left behind: its answers split flags from their values.
    let mut db = DepsDb::load_or_empty(&file);
    let entry = db.system.get_mut("zlib").unwrap();
    entry.found.cflags = vec!["-include".to_string()];
    entry.found.ldflags = vec!["config.h".to_string()];
    db.version = 1;
    db.save(&file).unwrap();

    let again = w.run();
    assert!(!again.ran.is_empty(), "probed again");
    let found = again.prepared.unwrap();
    assert!(found.extra.flags.is_empty() && found.extra.link_flags.iter().all(|f| f != "config.h"));
    let rebuilt = DepsDb::load_or_empty(&file);
    assert_eq!(rebuilt.version, DEPS_DB_VERSION);
    assert!(rebuilt.system["zlib"].found.ldflags.is_empty());
    assert!(w.run().ran.is_empty(), "and only once");
}

#[test]
fn the_cache_is_per_build_directory() {
    let w = World::new();
    w.run().prepared.unwrap();
    let project = w.project(None);
    let file = w.cache_file(&project);
    assert_eq!(file, w.f.root.join("build/debug").join("deps.db"));
    assert!(file.is_file());
}

fn logged(logs: &Path) -> (Arc<RunLog>, PathBuf) {
    let log = Arc::new(RunLog::start(
        logs,
        RunHeader::new("forge build", "debug", "x86_64-linux"),
    ));
    let dir = log.dir().unwrap().to_path_buf();
    (log, dir)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn a_reused_probe_is_a_cached_line_and_row_without_a_log_file() {
    let w = World::new();
    let logs = tempfile::tempdir().unwrap();
    let (first_log, first_dir) = logged(&logs.path().join("one"));
    w.run_with("clang 17", Some(first_log), &|_| {})
        .prepared
        .unwrap();
    let text = read(&first_dir.join("build.log"));
    assert!(text.contains("== probe zlib ("), "{text}");
    assert!(!text.contains("(cached)"), "{text}");
    assert!(first_dir.join("deps").join("zlib-probe.log").is_file());

    let (log, dir) = logged(&logs.path().join("two"));
    let second = w.run_with("clang 17", Some(log), &|_| {});
    assert!(second.ran.is_empty());
    let text = read(&dir.join("build.log"));
    assert!(
        text.lines().any(|l| l == "== probe zlib (cached)"),
        "{text}"
    );
    assert!(!text.contains("-> deps/zlib-probe.log"), "{text}");
    assert!(!dir.join("deps").join("zlib-probe.log").exists());

    let rows: Vec<Vec<String>> = read(&dir.join("timings.tsv"))
        .lines()
        .skip(1)
        .map(|l| l.split('\t').map(String::from).collect())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][1..], ["0", "probe", "zlib", "cached"]);
    rows[0][0].parse::<u64>().unwrap();
}

#[test]
fn the_queries_for_the_pc_metadata_are_in_the_probe_log() {
    let w = World::new();
    w.require("zlib", "child", false);
    let logs = tempfile::tempdir().unwrap();
    let (log, dir) = logged(logs.path());
    w.run_with("clang 17", Some(log), &|_| {}).prepared.unwrap();
    let text = read(&dir.join("deps").join("zlib-probe.log"));
    let commands: Vec<&str> = text.lines().filter(|l| l.starts_with("$ ")).collect();
    for expected in [
        "$ pkg-config --variable=pcfiledir zlib",
        "$ pkg-config --print-requires zlib",
        "$ pkg-config --variable=pcfiledir child",
        "$ pkg-config --print-requires child",
        "$ pkg-config --variable pc_path pkg-config",
    ] {
        assert!(commands.contains(&expected), "{expected}: {commands:?}");
    }
}

/// A run log in a directory of its own.
fn a_log() -> (tempfile::TempDir, Arc<RunLog>) {
    let logs = tempfile::tempdir().unwrap();
    let header = RunHeader::new("forge build", "debug", "x86_64-linux");
    let log = Arc::new(RunLog::start(logs.path(), header));
    (logs, log)
}

const INTERRUPTED: &str = "Build interrupted: kept 0 finished task(s)";

#[test]
fn a_probe_that_ends_after_ctrl_c_is_not_cached_and_is_not_a_failure() {
    let w = World::new();
    w.press_on.set(Some("--cflags"));
    let (_logs, log) = a_log();
    let probed = w.run_with("clang 17", Some(log.clone()), &|_| {});
    assert_eq!(probed.prepared.unwrap_err(), INTERRUPTED);
    let last = probed.ran.last().unwrap();
    assert!(last.contains("--cflags"), "nothing starts after it: {last}");

    assert_eq!(log.failed_step_log(), None);
    let build = fs::read_to_string(log.build_log_path().unwrap()).unwrap();
    assert!(
        build.contains("s, interrupted) -> deps/zlib-probe.log"),
        "{build}"
    );
    assert!(!build.contains("FAILED"), "{build}");

    // Nothing was recorded, so the next command probes again.
    w.press_on.set(None);
    *w.interrupt.borrow_mut() = Interrupt::new();
    let next = w.run();
    assert!(!next.ran.is_empty());
    assert!(next.said.is_empty(), "{:?}", next.said);
    next.prepared.unwrap();
}

#[test]
fn a_probe_killed_by_ctrl_c_does_not_go_on_to_cmake() {
    let w = World::new();
    w.missing.set(true);
    w.press_on.set(Some("--exists"));
    let probed = w.run();
    assert_eq!(probed.ran, ["pkg-config --exists zlib"]);
    assert_eq!(probed.prepared.unwrap_err(), INTERRUPTED);
}
