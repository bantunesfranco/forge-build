//! Compilers, archivers and linkers are told to leave out timestamps, so the
//! same inputs give the same bytes (early cutoff compares them). Nothing is
//! run: `--target` and the stubbed `--version` pick the toolchain on any host.
mod common;

use std::io;

use common::Fixture;
use forge_build::{
    build::command_for,
    configure::model::Invocation,
    executor::{CommandSpec, Executor, Outcome},
    explain::explain_arg,
    graph::{Graph, TaskKind},
    project::Project,
};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"0.1.0\"\nc = \"17\"\n",
    "[lib.core]\nsources = [\"core.c\"]\n",
    "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"core\"]\n",
);

/// Answers every `--version` with fixed text.
struct Version(&'static str);

impl Executor for Version {
    fn run(&self, _spec: &CommandSpec) -> io::Result<Outcome> {
        Ok(Outcome {
            signal: None,
            code: Some(0),
            stdout: format!("{}\n", self.0),
            stderr: String::new(),
        })
    }
}

const CLANG: &str = "clang version 17.0.0";
#[cfg(all(windows, target_arch = "x86_64"))]
const MINGW_CLANG: &str = "clang version 23.1.3\nTarget: x86_64-w64-windows-gnu";
const APPLE_CLANG: &str = "Apple clang version 15.0.0";
const GCC: &str = "gcc (GCC) 13.2.0";

struct Case {
    project: Project,
    graph: Graph,
    fixture: Fixture,
}

impl Case {
    fn new(program: &str, version: &'static str, target: &str, profile: &str) -> Case {
        let fixture = Fixture::with_toolchain(MANIFEST, program, program);
        fixture.touch("core.c");
        fixture.touch("main.c");
        let inv = Invocation {
            target: Some(target.to_string()),
            profile: Some(profile.to_string()),
            ..fixture.invocation()
        };
        let project = fixture.load_with(&inv, &Version(version)).unwrap();
        let graph = Graph::from_project(&project).unwrap();
        Case {
            project,
            graph,
            fixture,
        }
    }

    fn command(&self, kind: TaskKind, input: &str) -> CommandSpec {
        let task = self
            .graph
            .tasks
            .iter()
            .find(|t| t.kind == kind && t.inputs[0].to_string_lossy().contains(input))
            .unwrap_or_else(|| panic!("no {kind:?} task for {input}"));
        command_for(task, &self.project)
    }

    fn compile(&self) -> CommandSpec {
        self.command(TaskKind::Compile, "main.c")
    }
    fn archive(&self) -> CommandSpec {
        self.command(TaskKind::Archive, "core.c")
    }
    fn link(&self) -> CommandSpec {
        self.command(TaskKind::Link, "main.c")
    }
}

fn has(spec: &CommandSpec, arg: &str) -> bool {
    spec.args.iter().any(|a| a == arg)
}

fn position(spec: &CommandSpec, arg: &str) -> usize {
    spec.args
        .iter()
        .position(|a| a == arg)
        .unwrap_or_else(|| panic!("no {arg} in {spec:?}"))
}

/// Every flag and variable this task adds, so "no change" cases can say so.
const DETERMINISM: [&str; 4] = [
    "/Brepro",
    "-mno-incremental-linker-compatible",
    "-Wl,/Brepro",
    "-Wl,--no-insert-timestamp",
];

fn assert_plain(spec: &CommandSpec) {
    for flag in DETERMINISM {
        assert!(!has(spec, flag), "{flag} in {spec:?}");
    }
    assert!(spec.env.is_empty(), "{spec:?}");
}

#[test]
fn msvc_asks_cl_lib_and_link_for_reproducible_output() {
    let c = Case::new("cl", CLANG, "x86_64-windows", "debug");
    assert!(has(&c.compile(), "/Brepro"), "{:?}", c.compile());

    let archive = c.archive();
    assert_eq!(archive.program, "lib.exe");
    assert!(has(&archive, "/Brepro"), "{archive:?}");

    // linker options follow /link
    let link = c.link();
    assert!(
        position(&link, "/link") < position(&link, "/Brepro"),
        "{link:?}"
    );
    assert_eq!(link.args.iter().filter(|a| *a == "/Brepro").count(), 1);
    for spec in [c.compile(), archive, link] {
        assert!(spec.env.is_empty(), "{spec:?}");
    }
}

#[test]
fn clang_cl_without_lto_asks_every_tool_for_reproducible_output() {
    let c = Case::new("clang-cl", CLANG, "x86_64-windows", "debug");
    assert!(has(&c.compile(), "/Brepro"), "{:?}", c.compile());
    let archive = c.archive();
    assert_eq!(archive.program, "lib.exe");
    assert!(has(&archive, "/Brepro"), "{archive:?}");
    let link = c.link();
    assert!(
        position(&link, "/link") < position(&link, "/Brepro"),
        "{link:?}"
    );
}

#[test]
fn llvm_lib_gets_no_brepro_because_it_rejects_it() {
    // llvm-lib answers `/Brepro: no such file or directory` and is
    // deterministic anyway; clang-cl and lld-link still take the flag.
    let c = Case::new("clang-cl", CLANG, "x86_64-windows", "release");
    let archive = c.archive();
    assert_eq!(archive.program, "llvm-lib");
    assert!(!has(&archive, "/Brepro"), "{archive:?}");
    assert!(has(&c.compile(), "/Brepro"), "{:?}", c.compile());
    let link = c.link();
    assert!(
        position(&link, "/link") < position(&link, "/Brepro"),
        "{link:?}"
    );
    assert!(has(&link, "-fuse-ld=lld"), "{link:?}");
}

#[test]
fn a_named_llvm_lib_archiver_gets_no_brepro_either() {
    let f = Fixture::with_toolchain(MANIFEST, "cl", "cl");
    f.write(
        "toolchain.toml",
        "[toolchain]\nc = \"cl\"\ncxx = \"cl\"\nar = \"C:/llvm/bin/llvm-lib.exe\"\n",
    );
    f.touch("core.c");
    f.touch("main.c");
    let inv = Invocation {
        target: Some("x86_64-windows".to_string()),
        ..f.invocation()
    };
    let project = f.load_with(&inv, &Version(CLANG)).unwrap();
    let graph = Graph::from_project(&project).unwrap();
    let task = graph
        .tasks
        .iter()
        .find(|t| t.kind == TaskKind::Archive)
        .unwrap();
    let archive = command_for(task, &project);
    assert_eq!(archive.program, "C:/llvm/bin/llvm-lib.exe");
    assert!(!has(&archive, "/Brepro"), "{archive:?}");
}

#[test]
fn clang_targeting_windows_marks_objects_and_asks_the_linker() {
    let c = Case::new("clang", CLANG, "x86_64-windows", "debug");
    let compile = c.compile();
    assert!(
        has(&compile, "-mno-incremental-linker-compatible"),
        "{compile:?}"
    );
    assert!(!has(&compile, "/Brepro"), "{compile:?}");

    let link = c.link();
    assert!(has(&link, "-Wl,/Brepro"), "{link:?}");
    assert!(!has(&link, "/Brepro"), "{link:?}");

    // llvm-ar writes the same bytes every time
    let archive = c.archive();
    assert_eq!(archive.program, "llvm-ar");
    assert_plain(&archive);
}

#[test]
fn mingw_gcc_links_without_a_timestamp() {
    let c = Case::new("gcc", GCC, "x86_64-windows", "debug");
    let link = c.link();
    assert!(has(&link, "-Wl,--no-insert-timestamp"), "{link:?}");
    assert!(!has(&link, "-Wl,/Brepro"), "{link:?}");
    assert_plain(&c.compile());
    assert_plain(&c.archive());
}

/// Only without a cross build, where forge names the target itself.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn a_clang_that_targets_mingw_gets_the_options_of_its_linker() {
    let c = Case::new("clang", MINGW_CLANG, "x86_64-windows", "debug");
    let link = c.link();
    assert!(has(&link, "-Wl,--no-insert-timestamp"), "{link:?}");
    assert!(!has(&link, "-Wl,/Brepro"), "{link:?}");
    assert_plain(&c.compile());
    let archive = c.archive();
    assert_eq!(archive.program, "llvm-ar");
    assert_plain(&archive);

    let cross = Case::new("clang", MINGW_CLANG, "x86-windows", "debug").link();
    assert!(has(&cross, "--target=i686-pc-windows-msvc"), "{cross:?}");
    assert!(has(&cross, "-Wl,/Brepro"), "{cross:?}");
}

/// The manifest can name another target than clang's own.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn a_target_in_the_flags_decides_over_the_default_of_clang() {
    for (version, target, wanted, implib) in [
        (
            MINGW_CLANG,
            "x86_64-pc-windows-msvc",
            "-Wl,/Brepro",
            "-Wl,/IMPLIB:",
        ),
        (
            CLANG,
            "x86_64-w64-windows-gnu",
            "-Wl,--no-insert-timestamp",
            "-Wl,--out-implib,",
        ),
    ] {
        let flags =
            format!("flags = [\"--target={target}\"]\nlink_flags = [\"--target={target}\"]\n");
        let f = Fixture::with_toolchain(
            &format!(
                "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n[lib.core]\nkind = \"shared\"\nsources = [\"core.c\"]\n{flags}"
            ),
            "clang",
            "clang",
        );
        f.touch("core.c");
        let project = f.load_with(&f.invocation(), &Version(version)).unwrap();
        let graph = Graph::from_project(&project).unwrap();
        let command = |kind| {
            let task = graph.tasks.iter().find(|t| t.kind == kind).unwrap();
            command_for(task, &project)
        };
        let link = command(TaskKind::Link);
        assert!(has(&link, wanted), "{link:?}");
        assert!(link.args.iter().any(|a| a.starts_with(implib)), "{link:?}");
        let marked = has(
            &command(TaskKind::Compile),
            "-mno-incremental-linker-compatible",
        );
        assert_eq!(marked, target.ends_with("msvc"));
    }
}

/// `clang` and `clang++` can have different targets; the one that links counts.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn the_target_is_that_of_the_program_that_links() {
    struct ByProgram;
    impl Executor for ByProgram {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            let mingw = spec.program.contains("++");
            Version(if mingw { MINGW_CLANG } else { CLANG }).run(spec)
        }
    }
    // One project: C++ elsewhere in it does not count for what C links.
    let f = Fixture::new(concat!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\ncxx = \"17\"\n",
        "[lib.c_only]\nkind = \"shared\"\nsources = [\"c_only.c\"]\n",
        "[lib.core]\nsources = [\"core.cpp\"]\n",
        "[lib.mixed]\nkind = \"shared\"\nsources = [\"mixed.c\"]\ndeps = [\"core\"]\n",
    ));
    for source in ["c_only.c", "core.cpp", "mixed.c"] {
        f.touch(source);
    }
    let project = f.load_with(&f.invocation(), &ByProgram).unwrap();
    let graph = Graph::from_project(&project).unwrap();
    for (object, program, wanted) in [
        ("c_only", "clang", ["-Wl,/Brepro", "-Wl,/IMPLIB:"]),
        (
            "mixed",
            "clang++",
            ["-Wl,--no-insert-timestamp", "-Wl,--out-implib,"],
        ),
    ] {
        let task = graph
            .tasks
            .iter()
            .find(|t| t.kind == TaskKind::Link && t.inputs[0].to_string_lossy().contains(object));
        let link = command_for(task.unwrap(), &project);
        assert_eq!(link.program, program);
        for option in wanted {
            assert!(link.args.iter().any(|a| a.starts_with(option)), "{link:?}");
        }
    }

    for (source, wanted) in [
        ("main.c", "-Wl,/Brepro"),
        ("main.cpp", "-Wl,--no-insert-timestamp"),
    ] {
        let f = Fixture::new(&format!(
            "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\ncxx = \"17\"\n[bin.app]\nsources = [\"{source}\"]\n"
        ));
        f.touch(source);
        let project = f.load_with(&f.invocation(), &ByProgram).unwrap();
        let graph = Graph::from_project(&project).unwrap();
        let task = graph.tasks.iter().find(|t| t.kind == TaskKind::Link);
        let link = command_for(task.unwrap(), &project);
        assert!(has(&link, wanted), "{source}: {link:?}");
    }
}

#[test]
fn macos_zeroes_the_archive_date_for_archives_and_links_only() {
    // Apple clang, a Homebrew LLVM clang and a Homebrew gcc all target macOS.
    for (program, version) in [("clang", APPLE_CLANG), ("clang", CLANG), ("gcc", GCC)] {
        let c = Case::new(program, version, "arm64-macos", "debug");
        let want = vec![("ZERO_AR_DATE".to_string(), "1".to_string())];
        assert_eq!(c.archive().env, want, "{version}");
        assert_eq!(c.link().env, want, "{version}");
        assert_plain(&c.compile());
        // nothing is added to the argument lists
        for spec in [c.archive(), c.link()] {
            for flag in DETERMINISM {
                assert!(!has(&spec, flag), "{flag} in {spec:?}");
            }
        }
    }
}

#[test]
fn linux_commands_are_unchanged() {
    for (program, version) in [("gcc", GCC), ("clang", CLANG)] {
        let c = Case::new(program, version, "x86_64-linux", "debug");
        assert_plain(&c.compile());
        assert_plain(&c.archive());
        assert_plain(&c.link());
    }
}

#[test]
fn the_target_picks_the_flags_not_the_host() {
    // The same compiler program: Windows target gets the Windows flag,
    // Linux target does not.
    let win = Case::new("clang", CLANG, "x86_64-windows", "debug");
    let linux = Case::new("clang", CLANG, "x86_64-linux", "debug");
    assert!(has(&win.link(), "-Wl,/Brepro"));
    assert!(!has(&linux.link(), "-Wl,/Brepro"));
    assert!(!has(&linux.compile(), "-mno-incremental-linker-compatible"));
}

#[test]
fn explain_shows_the_flags_and_the_environment() {
    let c = Case::new("cl", CLANG, "x86_64-windows", "debug");
    let cwd = c.fixture.root.clone();
    let text = explain_arg(
        &c.project,
        Some(std::path::Path::new("bin.app")),
        &cwd,
        &Version(CLANG),
    )
    .unwrap();
    let commands: Vec<&str> = text.lines().filter(|l| l.contains("command:")).collect();
    assert!(!commands.is_empty(), "{text}");
    assert!(
        commands.iter().any(|l| l.contains("/link /Brepro")),
        "{text}"
    );

    let c = Case::new("clang", APPLE_CLANG, "arm64-macos", "debug");
    let cwd = c.fixture.root.clone();
    let text = explain_arg(
        &c.project,
        Some(std::path::Path::new("lib.core")),
        &cwd,
        &Version(APPLE_CLANG),
    )
    .unwrap();
    assert!(
        text.lines()
            .any(|l| l.contains("command:  ZERO_AR_DATE=1 ar crs")),
        "{text}"
    );
}
