//! `cmake` dependencies built by a real CMake (spec 10.1, 8.1). Skipped when
//! CMake or a C compiler cannot be run.
mod common;

use std::{fs, path::Path, process::Command, sync::Arc, time::Duration};

use common::{Fixture, compile_args_of, exe, jobs};
use forge_build::{
    build::build,
    configure::model::Invocation,
    deps::{Phase, cache::DepsDb, prepare_all},
    executor::{CommandSpec, Executor, Outcome, ProcessExecutor, path_arg},
    graph::Graph,
    project::Project,
    run_log::{RunHeader, RunLog},
};

/// Whether `program` runs: `cl` has no `--version` and answers `/?`.
fn usable(program: &str) -> bool {
    let probe = if program.to_ascii_lowercase().trim_end_matches(".exe") == "cl" {
        "/?"
    } else {
        "--version"
    };
    Command::new(program)
        .arg(probe)
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The first of `$env_var` and `fallbacks` that runs. `cl` is the last
/// fallback on Windows; `CC=cl CXX=cl` selects it explicitly.
fn real_compiler(env_var: &str, fallbacks: [&str; 3]) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    candidates.extend(std::env::var(env_var).ok().filter(|v| !v.is_empty()));
    candidates.extend(fallbacks.map(String::from));
    if cfg!(windows) {
        candidates.push("cl".to_string());
    }
    candidates.into_iter().find(|c| usable(c))
}

fn real_cc() -> Option<String> {
    real_compiler("CC", ["gcc", "clang", "cc"])
}

fn real_cxx() -> Option<String> {
    real_compiler("CXX", ["g++", "clang++", "c++"])
}

const MANIFEST: &str = r#"
[workspace]
name = "t"
version = "1"
c = "17"

[dependency.m]
path = "vendor/m"
kind = "cmake"
expose = { target = "m" }
options = { M_RESULT = 7 }

[bin.app]
sources = ["main.c"]
deps = ["m"]
"#;

fn project_dir(cc: &str, cxx: &str) -> Fixture {
    let f = Fixture::with_toolchain(MANIFEST, cc, cxx);
    f.write(
        "vendor/m/CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.10)\n",
            "project(m C)\n",
            "set(M_RESULT 0 CACHE STRING \"\")\n",
            "add_library(m STATIC m.c)\n",
            "target_compile_definitions(m PRIVATE M_RESULT=${M_RESULT})\n",
            "target_include_directories(m PUBLIC include)\n",
        ),
    );
    f.write(
        "vendor/m/m.c",
        "#include <m.h>\nint m_value(void) { return M_RESULT; }\n",
    );
    f.write("vendor/m/include/m.h", "int m_value(void);\n");
    f.write(
        "main.c",
        "#include <m.h>\nint main(void) { return m_value(); }\n",
    );
    f
}

fn load_and_prepare(f: &Fixture) -> Project {
    let mut p = f
        .load_with(&f.invocation(), &ProcessExecutor)
        .unwrap_or_else(|e| panic!("{e}"));
    prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2).unwrap_or_else(|e| panic!("{e}"));
    p.rebuild_targets().unwrap();
    p
}

fn mtime(path: &Path) -> std::time::SystemTime {
    fs::metadata(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .modified()
        .unwrap()
}

#[test]
fn real_cmake_static_lib_links() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let f = project_dir(&cc, &cxx);

    // Loading only configures forge: nothing is built yet.
    let loaded = f.load_with(&f.invocation(), &ProcessExecutor).unwrap();
    let m = loaded
        .configured
        .units
        .iter()
        .position(|u| u.name == "m")
        .unwrap();
    assert!(loaded.prepared[&m].not_built);
    assert!(!f.root.join("build/debug/deps/m/cmake").exists());

    let p = load_and_prepare(&f);
    assert!(!p.prepared[&m].not_built);
    let g = Graph::from_project(&p).unwrap();
    // The include directory comes from the File API: the dependency has no
    // `include` key of its own.
    let args = compile_args_of(&p, &g, "main.c");
    assert!(
        args.iter().any(|a| a.ends_with("vendor/m/include")),
        "{args:?}"
    );
    build(&p, &g, &ProcessExecutor, jobs(2)).unwrap_or_else(|e| panic!("{e}"));
    let status = Command::new(f.root.join(format!("build/debug/bin/{}", exe("app"))))
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(7));

    // A second build does not configure again.
    let cmake_dir = f.root.join("build/debug/deps/m/cmake");
    let before = (
        mtime(&cmake_dir.join("forge-configure.hash")),
        mtime(&cmake_dir.join("CMakeCache.txt")),
    );
    std::thread::sleep(Duration::from_millis(50));
    load_and_prepare(&f);
    let after = (
        mtime(&cmake_dir.join("forge-configure.hash")),
        mtime(&cmake_dir.join("CMakeCache.txt")),
    );
    assert_eq!(before, after, "the second build configured again");

    // Another option value does.
    let changed = MANIFEST.replace("M_RESULT = 7", "M_RESULT = 9");
    f.write("project.toml", &changed);
    load_and_prepare(&f);
    assert_ne!(
        mtime(&cmake_dir.join("forge-configure.hash")),
        before.0,
        "a changed option did not configure again"
    );
}

#[test]
fn unknown_expose_target_is_an_error_listing_the_targets() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let f = project_dir(&cc, &cxx);
    f.write(
        "project.toml",
        &MANIFEST.replace("target = \"m\"", "target = \"nope\""),
    );
    let mut p = f.load_with(&f.invocation(), &ProcessExecutor).unwrap();
    let e = prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("dependency.m")
            && e.contains("unknown expose target `nope`")
            && e.contains("available: m"),
        "{e}"
    );
}

#[test]
fn cmake_dependency_without_expose_is_an_error() {
    let f = Fixture::new(&MANIFEST.replace(
        "expose = { target = \"m\" }
",
        "",
    ));
    f.touch("main.c");
    f.touch("vendor/m/CMakeLists.txt");
    let e = f.error();
    assert!(e.contains("dependency.m") && e.contains("expose"), "{e}");
}

/// Runs the built `app` and returns its exit code.
fn run_app(f: &Fixture, profile: &str) -> Option<i32> {
    Command::new(f.root.join(format!("build/{profile}/bin/{}", exe("app"))))
        .status()
        .unwrap()
        .code()
}

fn build_all(f: &Fixture) {
    let p = load_and_prepare(f);
    let g = Graph::from_project(&p).unwrap();
    build(&p, &g, &ProcessExecutor, jobs(2)).unwrap_or_else(|e| panic!("{e}"));
}

#[test]
fn a_removed_option_returns_to_the_project_default() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let f = project_dir(&cc, &cxx);
    build_all(&f);
    assert_eq!(run_app(&f, "debug"), Some(7));

    // Without the entry CMake must use the default of its CMakeLists (0), not
    // the value that the cache remembers.
    f.write(
        "project.toml",
        &MANIFEST.replace("options = { M_RESULT = 7 }\n", ""),
    );
    build_all(&f);
    assert_eq!(run_app(&f, "debug"), Some(0));
}

#[test]
fn a_shared_library_target_is_an_error_with_a_hint() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let f = project_dir(&cc, &cxx);
    f.write(
        "project.toml",
        &MANIFEST.replace("M_RESULT = 7", "M_RESULT = 7, BUILD_SHARED_LIBS = true"),
    );
    f.write(
        "vendor/m/CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.10)\n",
            "project(m C)\n",
            "set(M_RESULT 0 CACHE STRING \"\")\n",
            "add_library(m m.c)\n",
            "target_compile_definitions(m PRIVATE M_RESULT=${M_RESULT})\n",
            "target_include_directories(m PUBLIC include)\n",
        ),
    );
    let mut p = f.load_with(&f.invocation(), &ProcessExecutor).unwrap();
    let e = prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("dependency.m")
            && e.contains("`m`")
            && e.contains("SHARED_LIBRARY")
            && e.contains("set BUILD_SHARED_LIBS=OFF or expose a static target"),
        "{e}"
    );
}

#[test]
fn release_profile_builds_and_links_a_cmake_dependency() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let f = project_dir(&cc, &cxx);
    let inv = Invocation {
        profile: Some("release".to_string()),
        ..f.invocation()
    };
    let mut p = f
        .load_with(&inv, &ProcessExecutor)
        .unwrap_or_else(|e| panic!("{e}"));
    prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2).unwrap_or_else(|e| panic!("{e}"));
    p.rebuild_targets().unwrap();
    let g = Graph::from_project(&p).unwrap();
    build(&p, &g, &ProcessExecutor, jobs(2)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(run_app(&f, "release"), Some(7));
}

/// A CMake dependency whose static library needs one system library of the
/// host, and the source that cannot link without it. The function it defines
/// returns 7.
fn system_lib_dependency() -> (&'static str, &'static str, &'static str) {
    if cfg!(windows) {
        (
            "ws2_32",
            "#include <winsock2.h>\nint m_value(void) { WSASetLastError(7); return WSAGetLastError(); }\n",
            "ws2_32",
        )
    } else if cfg!(target_os = "macos") {
        (
            "\"-framework CoreFoundation\"",
            "#include <CoreFoundation/CoreFoundation.h>\nint m_value(void) { return CFAbsoluteTimeGetCurrent() > 0 ? 7 : 0; }\n",
            "framework CoreFoundation",
        )
    } else {
        (
            "m",
            "#include <math.h>\nint m_value(void) { volatile double x = 49.0; return (int)(sqrt(x) + 0.5); }\n",
            "m",
        )
    }
}

#[test]
fn a_static_library_links_the_system_libraries_it_needs() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let (link, source, shown) = system_lib_dependency();
    // No `system` key anywhere in the manifest. The CMake target is not
    // called `m`: on Linux it links libm, and `target_link_libraries(m PUBLIC
    // m)` would make CMake read it as the target linking to itself.
    let manifest = MANIFEST
        .replace("options = { M_RESULT = 7 }\n", "")
        .replace("target = \"m\"", "target = \"mlib\"");
    assert!(!manifest.contains("system"));
    let f = Fixture::with_toolchain(&manifest, &cc, &cxx);
    f.write(
        "vendor/m/CMakeLists.txt",
        &format!(
            "cmake_minimum_required(VERSION 3.10)\nproject(m C)\nadd_library(mlib STATIC m.c)\ntarget_link_libraries(mlib PUBLIC {link})\n"
        ),
    );
    f.write("vendor/m/m.c", source);
    f.write(
        "main.c",
        "int m_value(void);\nint main(void) { return m_value(); }\n",
    );

    build_all(&f);
    assert_eq!(run_app(&f, "debug"), Some(7));

    // `explain` lists what was detected.
    let p = load_and_prepare(&f);
    let text = forge_build::explain::explain_config(&p, "m").unwrap();
    assert!(
        text.contains("built:") && text.contains(&format!("system    {shown}")),
        "{text}"
    );
}

#[test]
fn compdb_reads_a_built_cmake_dependency_and_names_an_unbuilt_one() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let f = project_dir(&cc, &cxx);
    let forge = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_forge"))
            .current_dir(&f.root)
            .args(["--toolchain", "toolchain.toml"])
            .args(args)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "forge {args:?} failed: {stderr}");
        stderr
    };
    let database = || fs::read_to_string(f.root.join("build/compile_commands.json")).unwrap();
    let include = |text: &str| text.contains("vendor/m/include");
    let note = "cmake dependencies not built yet: m";

    // Before a build: only the info line, and no File API include.
    let stderr = forge(&["compdb"]);
    assert!(stderr.contains(note), "{stderr}");
    assert!(!include(&database()), "{}", database());
    assert!(!f.root.join("build/debug/deps/m/cmake").exists());

    forge(&["build"]);
    let stderr = forge(&["compdb"]);
    assert!(!stderr.contains(note), "{stderr}");
    assert!(include(&database()), "{}", database());

    // Another option value no longer matches what was built.
    f.write(
        "project.toml",
        &MANIFEST.replace("M_RESULT = 7", "M_RESULT = 9"),
    );
    let stderr = forge(&["compdb"]);
    assert!(stderr.contains(note), "{stderr}");
    assert!(!include(&database()), "{}", database());
}

#[test]
fn a_cmake_dependency_inside_a_shared_library_is_position_independent() {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return;
    };
    let manifest = MANIFEST.replace(
        "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"m\"]\n",
        concat!(
            "[lib.engine]\nkind = \"shared\"\nsources = [\"engine.c\"]\ninclude.public = [\"inc\"]\ndeps = [\"m\"]\n",
            "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"engine\"]\n",
        ),
    );
    let f = project_dir(&cc, &cxx);
    f.write("project.toml", &manifest);
    f.write(
        "inc/engine.h",
        concat!(
            "#if defined(ENGINE_SHARED) && defined(_WIN32)\n",
            "#  if defined(ENGINE_BUILDING)\n#    define ENGINE_API __declspec(dllexport)\n",
            "#  else\n#    define ENGINE_API __declspec(dllimport)\n#  endif\n",
            "#elif defined(ENGINE_SHARED)\n#  define ENGINE_API __attribute__((visibility(\"default\")))\n",
            "#else\n#  define ENGINE_API\n#endif\n",
            "ENGINE_API int engine_value(void);\n",
        ),
    );
    f.write(
        "engine.c",
        "#include <engine.h>\n#include <m.h>\nint engine_value(void) { return m_value(); }\n",
    );
    f.write(
        "main.c",
        "#include <engine.h>\nint main(void) { return engine_value(); }\n",
    );
    let p = load_and_prepare(&f);
    let cache = fs::read_to_string(f.root.join("build/debug/deps/m/cmake/CMakeCache.txt")).unwrap();
    let asked = cache
        .lines()
        .any(|l| l.starts_with("CMAKE_POSITION_INDEPENDENT_CODE:") && l.ends_with("=ON"));
    assert_eq!(asked, !cfg!(windows), "{cache}");
    // The consumer of the shared library does not link the dependency's library.
    let g = Graph::from_project(&p).unwrap();
    let app = p.targets.iter().find(|t| t.name == "app").unwrap();
    assert!(app.link_inputs.is_empty(), "{app:?}");
    build(&p, &g, &ProcessExecutor, jobs(2)).unwrap_or_else(|e| panic!("{e}"));
    let status = Command::new(f.root.join(format!("build/debug/bin/{}", exe("app"))))
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(7));
}

// ------------------------------------------------------------------- logs

/// A loaded project whose run log is in a temporary directory.
fn logged_project(f: &Fixture, logs: &Path) -> (Project, Arc<RunLog>) {
    let log = Arc::new(RunLog::start(
        logs,
        RunHeader::new("forge build", "debug", "host"),
    ));
    let inv = Invocation {
        log: Some(log.clone()),
        ..f.invocation()
    };
    let p = f.load_with(&inv, &ProcessExecutor).unwrap();
    (p, log)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .replace("\r\n", "\n")
}

/// Skips the test (returns `None`) without CMake or a compiler.
fn logged_fixture() -> Option<Fixture> {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return None;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return None;
    };
    Some(project_dir(&cc, &cxx))
}

#[test]
fn the_cmake_steps_are_logged_and_a_configure_that_is_skipped_is_not() {
    let Some(f) = logged_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    let (mut p, log) = logged_project(&f, logs.path());
    prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2).unwrap_or_else(|e| panic!("{e}"));

    let dir = log.dir().unwrap();
    let configure = read(&dir.join("deps").join("m-configure.log"));
    assert!(configure.starts_with("$ cmake "), "{configure}");
    let build = read(&dir.join("deps").join("m-build.log"));
    assert!(build.starts_with("$ cmake --build "), "{build}");

    let text = read(&dir.join("build.log"));
    assert!(
        text.lines().any(|l| l.starts_with("== cmake configure m (")
            && l.ends_with("s, ok) -> deps/m-configure.log")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|l| l.starts_with("== cmake build m (")
                && l.ends_with("s, ok) -> deps/m-build.log")),
        "{text}"
    );
    let rows = read(&dir.join("timings.tsv"));
    assert!(rows.contains("\tcmake-configure\tm\tok\n"), "{rows}");
    assert!(rows.contains("\tcmake-build\tm\tok\n"), "{rows}");

    // Nothing changed: the configure is skipped, and so is its line and row;
    // the build runs again.
    let (mut p, log) = logged_project(&f, logs.path());
    prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2).unwrap_or_else(|e| panic!("{e}"));
    let dir = log.dir().unwrap();
    let text = read(&dir.join("build.log"));
    assert!(!text.contains("== cmake configure"), "{text}");
    assert!(text.contains("== cmake build m ("), "{text}");
    assert!(!dir.join("deps").join("m-configure.log").exists());
    assert!(dir.join("deps").join("m-build.log").is_file());
    let rows = read(&dir.join("timings.tsv"));
    assert!(!rows.contains("cmake-configure"), "{rows}");
    assert!(rows.contains("\tcmake-build\tm\tok\n"), "{rows}");
}

#[test]
fn a_failed_configure_names_the_full_log_and_is_the_failed_step() {
    let Some(f) = logged_fixture() else { return };
    f.write(
        "vendor/m/CMakeLists.txt",
        concat!(
            "cmake_minimum_required(VERSION 3.10)\n",
            "project(m C)\n",
            "message(FATAL_ERROR \"boom from the dependency\")\n",
        ),
    );
    let logs = tempfile::tempdir().unwrap();
    let (mut p, log) = logged_project(&f, logs.path());
    let e = prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2)
        .unwrap_err()
        .to_string();

    let path = log.dir().unwrap().join("deps").join("m-configure.log");
    assert!(e.contains("boom from the dependency"), "{e}");
    assert!(
        e.trim_end()
            .ends_with(&format!("(full output: {})", path_arg(&path))),
        "{e}"
    );
    let full = read(&path);
    assert!(full.contains("boom from the dependency"), "{full}");
    assert!(full.contains("exit status: "), "{full}");
    assert_eq!(log.failed_step_log(), Some(path));
    let text = read(&log.build_log_path().unwrap());
    assert!(
        text.contains("FAILED (exit ") && text.contains(") -> deps/m-configure.log"),
        "{text}"
    );
    assert!(read(&log.dir().unwrap().join("timings.tsv")).contains("\tcmake-configure\tm\tfailed"));
}

#[test]
fn a_failed_cmake_build_points_at_its_log() {
    let Some(f) = logged_fixture() else { return };
    f.write("vendor/m/m.c", "this is not C\n");
    let logs = tempfile::tempdir().unwrap();
    let (mut p, log) = logged_project(&f, logs.path());
    let e = prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2)
        .unwrap_err()
        .to_string();
    let path = log.dir().unwrap().join("deps").join("m-build.log");
    assert!(e.contains("(full output: "), "{e}");
    assert!(e.contains(&path.display().to_string()), "{e}");
    // Whichever stream the generator used, the compiler's words are in the log.
    assert!(read(&path).contains("m.c"), "{}", read(&path));
    assert_eq!(log.failed_step_log(), Some(path));
}

#[test]
fn without_a_log_a_failure_has_no_pointer_to_one() {
    let Some(f) = logged_fixture() else { return };
    f.write("vendor/m/m.c", "this is not C\n");
    let mut p = f.load_with(&f.invocation(), &ProcessExecutor).unwrap();
    let e = prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2)
        .unwrap_err()
        .to_string();
    assert!(e.contains("failed"), "{e}");
    assert!(!e.contains("full output"), "{e}");
}

#[test]
fn the_last_line_of_a_failed_build_is_the_dependency_log() {
    let Some(f) = logged_fixture() else { return };
    f.write(
        "vendor/m/CMakeLists.txt",
        "cmake_minimum_required(VERSION 3.10)\nproject(m C)\nmessage(FATAL_ERROR \"boom\")\n",
    );
    let out = f.forge(&["build"]);
    let stderr = String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n");
    assert_eq!(out.status.code(), Some(1), "{stderr}");

    let logs = f.root.join("build").join("debug").join("logs");
    let runs: Vec<_> = fs::read_dir(&logs).unwrap().collect();
    assert_eq!(runs.len(), 1);
    let run = runs.into_iter().next().unwrap().unwrap().path();
    let dep_log = run.join("deps").join("m-configure.log");
    assert!(dep_log.is_file());
    assert_eq!(
        stderr.lines().last().unwrap(),
        format!("note: full output in {}", path_arg(&dep_log))
    );
    assert!(stderr.contains("(full output: "), "{stderr}");
}

// ------------------------------------------------------------- the cache

/// A compiler that says it is `version` when asked, and is not run otherwise.
struct Compiler(&'static str);

impl Executor for Compiler {
    fn run(&self, spec: &CommandSpec) -> std::io::Result<Outcome> {
        assert!(
            spec.args == ["--version"] || spec.args == ["/Bv"],
            "{spec:?}"
        );
        Ok(Outcome {
            signal: None,
            code: Some(0),
            stdout: format!("{} {}\n", spec.program, self.0),
            stderr: String::new(),
        })
    }
}

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Where the dependency's repository is. It is a git dependency of the
/// project: only those are cached.
struct GitProject {
    f: Fixture,
    _upstream: tempfile::TempDir,
}

const GIT_MANIFEST: &str = r#"
[workspace]
name = "t"
version = "1"
c = "17"

[dependency.m]
git = "URL"
rev = "master"
kind = "cmake"
expose = { target = "m" }
options = { M_RESULT = 7 }

[bin.app]
sources = ["main.c"]
deps = ["m"]
"#;

/// Skips the test (returns `None`) without CMake, git or a compiler.
fn git_fixture() -> Option<GitProject> {
    let (cc, cxx) = tools()?;
    if !Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipped: git is not installed");
        return None;
    }
    let upstream = tempfile::tempdir().unwrap();
    let repo = upstream.path().join("repo");
    for (name, text) in [
        (
            "CMakeLists.txt",
            concat!(
                "cmake_minimum_required(VERSION 3.10)\n",
                "project(m C)\n",
                "set(M_RESULT 0 CACHE STRING \"\")\n",
                "set(M_FAIL OFF CACHE BOOL \"\")\n",
                "if(M_FAIL)\nmessage(FATAL_ERROR \"asked to fail\")\nendif()\n",
                "add_library(m STATIC m.c)\n",
                "target_compile_definitions(m PRIVATE M_RESULT=${M_RESULT})\n",
                "target_include_directories(m PUBLIC include)\n",
            ),
        ),
        (
            "m.c",
            "#include <m.h>\nint m_value(void) { return M_RESULT; }\n",
        ),
        ("include/m.h", "int m_value(void);\n"),
    ] {
        let file = repo.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    git_in(&repo, &["init", "-b", "master", "."]);
    git_in(&repo, &["config", "user.email", "forge@example.com"]);
    git_in(&repo, &["config", "user.name", "Forge Test"]);
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "-m", "m"]);

    let url = repo.to_string_lossy().replace('\\', "/");
    let f = Fixture::with_toolchain(&GIT_MANIFEST.replace("URL", &url), &cc, &cxx);
    f.write(
        "main.c",
        "#include <m.h>\nint main(void) { return m_value(); }\n",
    );
    Some(GitProject {
        f,
        _upstream: upstream,
    })
}

/// The C and C++ compilers to use, if CMake and they can be run.
fn tools() -> Option<(String, String)> {
    if !usable("cmake") {
        eprintln!("skipped: cmake is not installed");
        return None;
    }
    let (Some(cc), Some(cxx)) = (real_cc(), real_cxx()) else {
        eprintln!("skipped: no C and C++ compiler can be run");
        return None;
    };
    Some((cc, cxx))
}

/// One `forge build` as far as the dependencies go: the project is loaded
/// again, its log is a new run directory, and the dependencies are prepared
/// with `exec` as the compiler.
fn prepare_run(
    f: &Fixture,
    logs: &Path,
    exec: &dyn Executor,
    refresh_deps: bool,
) -> (Project, Arc<RunLog>) {
    let log = Arc::new(RunLog::start(
        logs,
        RunHeader::new("forge build", "debug", "host"),
    ));
    let inv = Invocation {
        log: Some(log.clone()),
        refresh_deps,
        ..f.invocation()
    };
    let mut p = f.load_with(&inv, exec).unwrap();
    prepare_all(&mut p, Phase::Build, exec, 2).unwrap_or_else(|e| panic!("{e}"));
    (p, log)
}

/// The `build.log` and `timings.tsv` of a run.
fn run_texts(log: &RunLog) -> (String, String) {
    let dir = log.dir().unwrap();
    (read(&dir.join("build.log")), read(&dir.join("timings.tsv")))
}

fn built(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("== cmake build m (") && l.ends_with("s, ok) -> deps/m-build.log"))
}

fn cached(text: &str) -> bool {
    text.lines().any(|l| l == "== cmake build m (cached)")
}

fn unit_of(p: &Project, name: &str) -> usize {
    p.configured
        .units
        .iter()
        .position(|u| u.name == name)
        .unwrap()
}

#[test]
fn the_build_of_a_git_dependency_is_skipped_when_nothing_changed() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    let (first, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (text, rows) = run_texts(&log);
    assert!(built(&text), "{text}");
    assert!(rows.contains("\tcmake-build\tm\tok\n"), "{rows}");
    let m = unit_of(&first, "m");

    let (second, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (text, rows) = run_texts(&log);
    assert!(cached(&text), "{text}");
    assert!(!built(&text), "{text}");
    assert!(!text.contains("== cmake configure"), "{text}");
    assert!(!log.dir().unwrap().join("deps").join("m-build.log").exists());
    let row = rows
        .lines()
        .find(|l| l.contains("\tcmake-build\t"))
        .unwrap_or_else(|| panic!("{rows}"));
    assert!(row.ends_with("\t0\tcmake-build\tm\tcached"), "{row}");
    assert!(
        row.starts_with(|c: char| c.is_ascii_digit()),
        "start_ms first: {row}"
    );

    // The reply is read as before: the same library and headers.
    let before = &first.prepared[&m];
    let after = &second.prepared[&m];
    assert!(!after.not_built);
    assert_eq!(after.lib_files, before.lib_files);
    assert_eq!(after.include, before.include);
    assert!(!after.lib_files.is_empty());
    for lib in &after.lib_files {
        assert!(g.f.root.join(lib).is_file(), "{}", lib.display());
    }
    assert!(!second.configured.units[m].public.include.is_empty());
}

#[test]
fn a_changed_library_builds_again() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    let (first, _) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let lib = first.prepared[&unit_of(&first, "m")].lib_files[0].clone();

    // Its content (the file is as new as it was).
    let path = g.f.root.join(&lib);
    let mut content = fs::read(&path).unwrap();
    content.push(0);
    fs::write(&path, content).unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (text, _) = run_texts(&log);
    assert!(built(&text), "{text}");
    // What the build left is recorded.
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(cached(&run_texts(&log).0));

    // The file itself.
    fs::remove_file(&path).unwrap();
    let (p, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(built(&run_texts(&log).0));
    assert!(path.is_file(), "the build made it again");
    assert!(!p.prepared[&unit_of(&p, "m")].lib_files.is_empty());
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(cached(&run_texts(&log).0));
}

#[test]
fn an_edit_to_the_checkout_builds_again() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(cached(&run_texts(&log).0));

    // The commit is the locked one, the file is not.
    let source = forge_build::deps::git::source_dir(&g.f.root, "m").join("m.c");
    fs::write(&source, "#include <m.h>\nint m_value(void) { return 3; }\n").unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (text, _) = run_texts(&log);
    assert!(built(&text), "{text}");
    assert!(!text.contains("== cmake configure"), "{text}");
    // The edited checkout is what was recorded.
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(cached(&run_texts(&log).0));

    // The same file edited once more: it is modified before and after.
    fs::write(&source, "#include <m.h>\nint m_value(void) { return 4; }\n").unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(built(&run_texts(&log).0));
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(cached(&run_texts(&log).0));

    // A new file, and then its removal.
    fs::write(source.with_file_name("extra.c"), "").unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(built(&run_texts(&log).0));
    fs::remove_file(source.with_file_name("extra.c")).unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(built(&run_texts(&log).0));
}

#[test]
fn another_compiler_builds_again() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &Compiler("1.0"), false);
    assert!(built(&run_texts(&log).0));
    let (_, log) = prepare_run(&g.f, logs.path(), &Compiler("1.0"), false);
    assert!(cached(&run_texts(&log).0));

    // The same program, upgraded: the configure arguments did not change. An
    // upgrade is seen by the program's files; this one only changes what the
    // fake says, so forget what was kept of its answers.
    let kept = g.f.root.join("build/tools.db");
    if kept.exists() {
        fs::remove_file(kept).unwrap();
    }
    let (_, log) = prepare_run(&g.f, logs.path(), &Compiler("2.0"), false);
    let (text, _) = run_texts(&log);
    assert!(built(&text), "{text}");
    assert!(!text.contains("== cmake configure"), "{text}");
    let (_, log) = prepare_run(&g.f, logs.path(), &Compiler("2.0"), false);
    assert!(cached(&run_texts(&log).0));
}

#[test]
fn a_configure_that_ran_again_builds_again() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    // The same configuration, in a build directory that lost its cache: CMake
    // configures it again, and whatever it left is not what was recorded.
    fs::remove_file(g.f.root.join("build/debug/deps/m/cmake/CMakeCache.txt")).unwrap();
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (text, _) = run_texts(&log);
    assert!(text.contains("== cmake configure m ("), "{text}");
    assert!(built(&text), "{text}");
    assert!(!cached(&text), "{text}");
}

#[test]
fn refresh_builds_again_and_records_the_result() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, true);
    assert!(built(&run_texts(&log).0));
    let (_, log) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    assert!(cached(&run_texts(&log).0));
}

#[test]
fn a_path_dependency_always_builds() {
    let Some(f) = logged_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    for _ in 0..3 {
        let (p, log) = prepare_run(&f, logs.path(), &ProcessExecutor, false);
        let (text, rows) = run_texts(&log);
        assert!(built(&text), "{text}");
        assert!(!text.contains("(cached)"), "{text}");
        assert!(!rows.contains("cached"), "{rows}");
        let file = p.root.join(p.build_dir()).join("deps.db");
        assert!(DepsDb::load_or_empty(&file).cmake.is_empty());
    }
}

#[test]
fn a_failure_removes_the_entry() {
    let Some(g) = git_fixture() else { return };
    let logs = tempfile::tempdir().unwrap();
    let (p, _) = prepare_run(&g.f, logs.path(), &ProcessExecutor, false);
    let file = p.root.join(p.build_dir()).join("deps.db");
    assert!(DepsDb::load_or_empty(&file).cmake.contains_key("m"));

    g.f.write(
        "project.toml",
        &fs::read_to_string(g.f.manifest())
            .unwrap()
            .replace("options = { ", "options = { M_FAIL = true, "),
    );
    let log = Arc::new(RunLog::start(
        logs.path(),
        RunHeader::new("forge build", "debug", "host"),
    ));
    let inv = Invocation {
        log: Some(log),
        ..g.f.invocation()
    };
    let mut p = g.f.load_with(&inv, &ProcessExecutor).unwrap();
    let e = prepare_all(&mut p, Phase::Build, &ProcessExecutor, 2)
        .unwrap_err()
        .to_string();
    assert!(e.contains("asked to fail"), "{e}");
    assert!(!DepsDb::load_or_empty(&file).cmake.contains_key("m"));
}

fn forge_out(f: &Fixture, args: &[&str]) -> (String, String, Option<i32>) {
    let out = f.forge(args);
    (
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
        out.status.code(),
    )
}

#[test]
fn verbose_says_why_a_git_dependency_is_or_is_not_built() {
    let Some(g) = git_fixture() else { return };
    let f = &g.f;

    // No entry yet: nothing to say, with or without --verbose.
    let (out, err, code) = forge_out(f, &["build", "--verbose"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        !out.contains("cached") && !out.contains("Building m"),
        "{out}"
    );
    assert!(f.root.join("build/debug/deps.db").is_file());

    // Reused: said only with --verbose, on the progress stream of `build`.
    let (out, err, _) = forge_out(f, &["build"]);
    assert!(
        !out.contains("Using cached") && !err.contains("Using cached"),
        "{out}{err}"
    );
    let (out, err, _) = forge_out(f, &["build", "--verbose"]);
    assert!(
        out.lines()
            .any(|l| l == "Using cached m (configuration, compiler and 2 files unchanged)"),
        "{out}"
    );
    assert!(!err.contains("Using cached"), "{err}");

    // Forced.
    let (out, err, code) = forge_out(f, &["build", "--refresh-deps", "--verbose"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.lines().any(|l| l == "Building m: --refresh-deps given"),
        "{out}"
    );
    // Without --verbose it is not said.
    let (out, _, _) = forge_out(f, &["build", "--refresh-deps"]);
    assert!(!out.contains("Building m"), "{out}");

    // A changed option configures again.
    f.write(
        "project.toml",
        &fs::read_to_string(f.manifest())
            .unwrap()
            .replace("M_RESULT = 7", "M_RESULT = 9"),
    );
    let (out, _, _) = forge_out(f, &["build", "--verbose"]);
    assert!(
        out.lines().any(|l| l == "Building m: configured again"),
        "{out}"
    );

    // `run` says it on stderr, which is where its progress goes.
    let (out, err, code) = forge_out(f, &["run", "--verbose"]);
    assert_eq!(code, Some(9), "{err}");
    assert!(
        err.lines().any(|l| l.starts_with("Using cached m (")),
        "{err}"
    );
    assert!(!out.contains("Using cached"), "{out}");
}

#[test]
fn the_cache_file_goes_with_the_build_directory() {
    let Some(g) = git_fixture() else { return };
    let (_, err, code) = forge_out(&g.f, &["build"]);
    assert_eq!(code, Some(0), "{err}");
    let file = g.f.root.join("build/debug/deps.db");
    assert!(file.is_file());
    let (_, err, code) = forge_out(&g.f, &["clean"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(!file.exists());
}
