//! Test tables as build targets (`forge test` design, "Building"): graph
//! tasks, output paths, run paths, `explain`, `compile_commands.json`, and a
//! real build of tests that call library-internal functions.
mod common;

use std::{
    io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

use common::{Fixture, VersionStub};
use forge_build::{
    build::command_for,
    compdb,
    configure::model::Invocation,
    executor::{CommandSpec, Executor, Outcome},
    explain::{explain_arg, explain_config},
    graph::{Graph, GraphError, Task, TaskKind},
    project::{BuildTargetKind, Project},
};

const MANIFEST: &str = r#"[workspace]
name = "t"
version = "1"
cxx = "17"

[lib.engine]
sources = ["engine/src/*.cpp"]
include.public = ["engine/include"]
include = ["engine/src"]
defines = ["ENGINE_INTERNAL"]
warnings = "high"
warnings_as_errors = true

[lib.util]
kind = "shared"
sources = ["util/util.cpp"]
include.public = ["util"]

[lib.engine.test.unit]
programs = ["engine/tests/*.cpp"]
sources = ["engine/tests/support/*.cpp"]
deps = ["util"]

[lib.engine.test.solo]
sources = ["engine/tests/solo/*.cpp"]

[lib.util.test.unit]
sources = ["util/tests/*.cpp"]

[test.scenes]
sources = ["tests/scenes/*.cpp"]
deps = ["engine", "util"]

[test.smoke]
sources = ["tests/smoke.cpp"]

[bin.app]
sources = ["app.cpp"]
deps = ["engine"]
"#;

const FILES: &[&str] = &[
    "engine/src/a.cpp",
    "engine/src/b.cpp",
    "engine/include/engine.hpp",
    "engine/tests/pool.cpp",
    "engine/tests/vec.cpp",
    "engine/tests/support/helper.cpp",
    "engine/tests/solo/solo.cpp",
    "util/util.cpp",
    "util/util.hpp",
    "util/tests/u.cpp",
    "tests/scenes/a.cpp",
    "tests/scenes/b.cpp",
    "tests/smoke.cpp",
    "app.cpp",
];

fn fixture(manifest: &str, files: &[&str]) -> Fixture {
    let f = Fixture::new(manifest);
    for file in files {
        f.touch(file);
    }
    f
}

/// A path below the build directory of the pinned Linux target. The graph
/// tests pin the target (the compiler is a stub, so any host can plan for it)
/// so that file names, library names and run paths do not depend on the host.
macro_rules! d {
    ($rest:literal) => {
        concat!("build/x86_64-linux/debug/", $rest)
    };
}

fn load_for(f: &Fixture, target: Option<&str>) -> Project {
    let inv = Invocation {
        target: target.map(String::from),
        ..f.invocation()
    };
    f.load_with(&inv, &VersionStub).unwrap()
}

/// The project as planned for `x86_64-linux`, whatever the host is.
fn linux(f: &Fixture) -> Project {
    load_for(f, Some("x86_64-linux"))
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `text` with `/` between path components, as on Unix.
fn unix(text: String) -> String {
    text.replace('\\', "/")
}

fn paths(list: &[PathBuf]) -> Vec<String> {
    list.iter().map(|p| slashed(p)).collect()
}

fn link<'g>(graph: &'g Graph, output: &str) -> &'g Task {
    graph
        .tasks
        .iter()
        .find(|t| slashed(&t.outputs[0]) == output)
        .unwrap_or_else(|| panic!("no task writes {output}"))
}

fn compiles_of<'g>(graph: &'g Graph, src: &str) -> Vec<&'g Task> {
    graph
        .tasks
        .iter()
        .filter(|t| t.kind == TaskKind::Compile && t.inputs[0] == Path::new(src))
        .collect()
}

fn outputs(graph: &Graph) -> Vec<String> {
    graph.tasks.iter().map(|t| slashed(&t.outputs[0])).collect()
}

// ------------------------------------------------------------------- graph

#[test]
fn a_plain_build_has_no_test_tasks() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::from_project(&p).unwrap();
    let all = outputs(&graph);
    assert!(
        all.iter().all(|o| !o.contains("/test/")),
        "no test output in the default graph: {all:?}"
    );
    assert!(all.iter().any(|o| o.ends_with("bin/app")), "{all:?}");
    assert!(
        graph
            .tasks
            .iter()
            .all(|t| p.targets[t.target].kind != BuildTargetKind::Test)
    );
    // The tests are there for whoever asks for them.
    let with = Graph::with_tests(&p).unwrap();
    assert!(outputs(&with).iter().any(|o| o.contains("/test/")));
}

#[test]
fn shared_sources_are_compiled_once_per_table() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    for src in [
        "engine/tests/support/helper.cpp",
        "engine/tests/pool.cpp",
        "engine/tests/vec.cpp",
    ] {
        assert_eq!(compiles_of(&graph, src).len(), 1, "{src}");
    }
    let helper = &compiles_of(&graph, "engine/tests/support/helper.cpp")[0].outputs[0];
    assert_eq!(
        slashed(helper),
        d!("obj/test/engine/unit/engine/tests/support/helper.cpp.o")
    );
    // Both programs link that one object; the entry object is the program's own.
    let pool = link(&graph, d!("test/engine/unit/pool"));
    let vec = link(&graph, d!("test/engine/unit/vec"));
    assert!(pool.inputs.contains(helper) && vec.inputs.contains(helper));
    let own = |t: &Task| -> Vec<String> {
        paths(&t.inputs)
            .into_iter()
            .filter(|i| i.contains("/obj/test/engine/unit/engine/tests/") && !i.contains("support"))
            .collect()
    };
    assert_eq!(
        own(pool),
        [d!("obj/test/engine/unit/engine/tests/pool.cpp.o")]
    );
    assert_eq!(
        own(vec),
        [d!("obj/test/engine/unit/engine/tests/vec.cpp.o")]
    );
}

#[test]
fn a_table_without_programs_is_one_program_named_after_it() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let scenes = link(&graph, d!("test/scenes"));
    assert_eq!(scenes.kind, TaskKind::Link);
    assert_eq!(
        paths(&scenes.inputs),
        [
            d!("obj/test/scenes/tests/scenes/a.cpp.o"),
            d!("obj/test/scenes/tests/scenes/b.cpp.o")
        ]
    );
    let solo = link(&graph, d!("test/engine/solo"));
    assert!(
        paths(&solo.inputs)
            .iter()
            .any(|i| i.ends_with("obj/test/engine/solo/engine/tests/solo/solo.cpp.o"))
    );
}

#[test]
fn a_scoped_test_links_the_library_objects_not_its_archive() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let pool = link(&graph, d!("test/engine/unit/pool"));
    let inputs = paths(&pool.inputs);
    for object in [
        d!("obj/engine/engine/src/a.cpp.o"),
        d!("obj/engine/engine/src/b.cpp.o"),
    ] {
        assert!(inputs.contains(&object.to_string()), "{inputs:?}");
    }
    // The library's objects are compiled once, by the library's own tasks.
    assert_eq!(compiles_of(&graph, "engine/src/a.cpp").len(), 1);
    let implicit = paths(&pool.implicit_inputs);
    assert!(
        !implicit.iter().any(|i| i.ends_with("libengine.a")),
        "{implicit:?}"
    );
    // What the test depends on itself is linked as a library.
    assert!(
        implicit.iter().any(|i| i.ends_with("libutil.so")),
        "{implicit:?}"
    );
    let line = command_for(pool, &p).args;
    assert!(!line.iter().any(|a| a.contains("libengine")), "{line:?}");
    assert!(line.iter().any(|a| a.ends_with("libutil.so")), "{line:?}");
    // The program waits for the library's compiles, but there is no archive task.
    let engine_archive = p
        .targets
        .iter()
        .find(|t| t.name == "engine")
        .map(|t| p.target_output_path(t))
        .unwrap();
    let only = Graph::for_programs(&p, &["engine/unit/pool"]).unwrap();
    assert!(only.tasks.iter().all(|t| t.outputs[0] != engine_archive));
    assert!(compiles_of(&only, "engine/src/a.cpp").len() == 1);
}

#[test]
fn a_scoped_test_of_a_shared_library_links_its_objects_too() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let unit = link(&graph, d!("test/util/unit"));
    assert_eq!(
        paths(&unit.inputs),
        [
            d!("obj/test/util/unit/util/tests/u.cpp.o"),
            d!("obj/util/util/util.cpp.o")
        ]
    );
    assert!(
        unit.implicit_inputs.is_empty(),
        "{:?}",
        unit.implicit_inputs
    );
    let line = command_for(unit, &p).args;
    assert!(!line.iter().any(|a| a.contains("libutil")), "{line:?}");
    assert!(!line.iter().any(|a| a.contains("rpath")), "{line:?}");
}

#[test]
fn a_top_level_test_links_the_archive() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let scenes = link(&graph, d!("test/scenes"));
    let implicit = paths(&scenes.implicit_inputs);
    assert!(
        implicit.iter().any(|i| i.ends_with("lib/libengine.a")),
        "{implicit:?}"
    );
    assert!(
        !paths(&scenes.inputs)
            .iter()
            .any(|i| i.contains("obj/engine/")),
        "{:?}",
        scenes.inputs
    );
}

#[test]
fn a_test_compiles_with_the_library_settings_but_not_its_warnings() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let scoped = common::compile_args_of(&p, &graph, "engine/tests/pool.cpp");
    assert!(
        scoped.contains(&"-DENGINE_INTERNAL".to_string()),
        "{scoped:?}"
    );
    assert!(scoped.contains(&"-Iengine/src".to_string()), "{scoped:?}");
    assert!(
        scoped.contains(&"-Iengine/include".to_string()),
        "{scoped:?}"
    );
    assert!(!scoped.contains(&"-Werror".to_string()), "{scoped:?}");
    assert!(!scoped.contains(&"-Wall".to_string()), "{scoped:?}");
    // The table's shared sources get the very same arguments.
    let flags = |args: Vec<String>| -> Vec<String> {
        args.into_iter().take_while(|a| a != "-MD").collect()
    };
    assert_eq!(
        flags(scoped.clone()),
        flags(common::compile_args_of(
            &p,
            &graph,
            "engine/tests/support/helper.cpp"
        ))
    );
    let top = common::compile_args_of(&p, &graph, "tests/scenes/a.cpp");
    assert!(!top.contains(&"-DENGINE_INTERNAL".to_string()), "{top:?}");
    assert!(!top.contains(&"-Iengine/src".to_string()), "{top:?}");
    assert!(top.contains(&"-Iengine/include".to_string()), "{top:?}");
}

#[test]
fn building_a_test_builds_that_table_and_what_it_needs() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let all = Graph::with_tests(&p).unwrap();
    let unit = outputs(&all.select_target(&p, "engine/unit").unwrap());
    for want in [
        d!("test/engine/unit/pool"),
        d!("test/engine/unit/vec"),
        d!("lib/libutil.so"),
        d!("obj/engine/engine/src/a.cpp.o"),
    ] {
        assert!(unit.contains(&want.to_string()), "{want} in {unit:?}");
    }
    for not in [
        d!("test/scenes"),
        d!("test/engine/solo"),
        d!("bin/app"),
        d!("lib/libengine.a"),
    ] {
        assert!(!unit.contains(&not.to_string()), "{not} in {unit:?}");
    }
    let scenes = outputs(&all.select_target(&p, "scenes").unwrap());
    assert!(scenes.contains(&d!("lib/libengine.a").to_string()));
    assert!(scenes.contains(&d!("test/scenes").to_string()));
    assert!(
        !scenes.iter().any(|o| o.contains("test/engine")),
        "{scenes:?}"
    );
    // The default graph has no test to select.
    let plain = Graph::from_project(&p).unwrap();
    assert!(matches!(
        plain.select_target(&p, "scenes"),
        Err(GraphError::UnknownTarget(_))
    ));
}

#[test]
fn selected_programs_build_alone() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let graph = Graph::for_programs(&p, &["engine/unit/pool", "scenes"]).unwrap();
    let out = outputs(&graph);
    assert!(out.contains(&d!("test/engine/unit/pool").to_string()));
    assert!(out.contains(&d!("test/scenes").to_string()));
    assert!(!out.contains(&d!("test/engine/unit/vec").to_string()));
    assert!(
        !out.iter().any(|o| o.contains("vec.cpp")),
        "the other program's object is not built: {out:?}"
    );
    // The table's shared objects are, once.
    assert_eq!(
        out.iter().filter(|o| o.ends_with("helper.cpp.o")).count(),
        1,
        "{out:?}"
    );
    assert!(matches!(
        Graph::for_programs(&p, &["engine/nope"]),
        Err(GraphError::UnknownTarget(name)) if name == "engine/nope"
    ));
}

#[test]
fn two_tables_may_share_a_helper_without_sharing_objects() {
    let manifest = format!(
        "{}[test.one]\nsources = [\"one.cpp\", \"shared/h.cpp\"]\n[test.two]\nsources = [\"two.cpp\", \"shared/h.cpp\"]\n",
        MANIFEST.split("[lib.engine]").next().unwrap()
    );
    let f = fixture(&manifest, &["one.cpp", "two.cpp", "shared/h.cpp"]);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let objects: Vec<String> = compiles_of(&graph, "shared/h.cpp")
        .iter()
        .map(|t| slashed(&t.outputs[0]))
        .collect();
    assert_eq!(
        objects,
        [
            d!("obj/test/one/shared/h.cpp.o"),
            d!("obj/test/two/shared/h.cpp.o")
        ]
    );
}

// ----------------------------------------------------------------- outputs

#[test]
fn programs_go_below_the_test_directory() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    for (name, want) in [
        ("scenes", d!("test/scenes")),
        ("engine/unit/pool", d!("test/engine/unit/pool")),
        ("engine/solo", d!("test/engine/solo")),
    ] {
        assert_eq!(slashed(&p.program_output_path(name)), want);
    }
    let targets: Vec<&str> = p
        .targets
        .iter()
        .filter(|t| t.kind == BuildTargetKind::Test)
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(
        targets,
        ["engine/solo", "engine/unit", "scenes", "smoke", "util/unit"]
    );
}

#[test]
fn windows_programs_get_an_exe_suffix_and_the_target_directory() {
    let f = fixture(MANIFEST, FILES);
    let p = load_for(&f, Some("x86_64-windows"));
    assert_eq!(
        slashed(&p.program_output_path("engine/unit/pool")),
        "build/x86_64-windows/debug/test/engine/unit/pool.exe"
    );
    let graph = Graph::with_tests(&p).unwrap();
    let out = outputs(&graph);
    assert!(
        out.contains(&"build/x86_64-windows/debug/test/scenes.exe".to_string()),
        "{out:?}"
    );
    // A different target never shares a file with the host build.
    let host = load_for(&f, None);
    assert_ne!(
        p.program_output_path("scenes"),
        host.program_output_path("scenes")
    );
}

// ------------------------------------------------------------- run paths

fn rpaths(args: &[String]) -> Vec<&str> {
    args.iter()
        .filter_map(|a| a.strip_prefix("-Wl,-rpath,"))
        .collect()
}

#[test]
fn run_paths_climb_from_the_programs_directory_to_lib() {
    let f = fixture(MANIFEST, FILES);
    for (target, here, up) in [
        (Some("x86_64-linux"), "$ORIGIN", "$ORIGIN"),
        (Some("arm64-macos"), "@loader_path", "@loader_path"),
    ] {
        let p = load_for(&f, target);
        let graph = Graph::with_tests(&p).unwrap();
        let args = |name: &str| {
            let out = p.program_output_path(name);
            command_for(link(&graph, &slashed(&out)), &p).args
        };
        // <build>/test/scenes: lib is one directory up
        assert_eq!(
            rpaths(&args("scenes")),
            [format!("{up}/../lib"), here.to_string()]
        );
        // <build>/test/engine/unit/pool: three up
        assert_eq!(
            rpaths(&args("engine/unit/pool")),
            [format!("{up}/../../../lib"), here.to_string()]
        );
        // a table without programs, in test/engine/: two up
        // (this one has no shared library, so no run path at all)
        assert!(rpaths(&args("engine/solo")).is_empty());
    }
    // A bin is unchanged.
    let p = linux(&f);
    let graph = Graph::from_project(&p).unwrap();
    let app = command_for(link(&graph, d!("bin/app")), &p).args;
    assert!(rpaths(&app).is_empty(), "no shared library: {app:?}");
}

#[test]
fn the_run_path_of_a_table_without_programs_counts_its_name() {
    let manifest = MANIFEST.replace(
        "[lib.engine.test.solo]\nsources = [\"engine/tests/solo/*.cpp\"]\n",
        "[lib.engine.test.solo]\nsources = [\"engine/tests/solo/*.cpp\"]\ndeps = [\"util\"]\n",
    );
    let f = fixture(&manifest, FILES);
    let p = linux(&f);
    let graph = Graph::with_tests(&p).unwrap();
    let args = command_for(link(&graph, d!("test/engine/solo")), &p).args;
    assert_eq!(
        rpaths(&args),
        ["$ORIGIN/../../lib".to_string(), "$ORIGIN".to_string()]
    );
}

#[test]
fn windows_programs_get_the_dlls_they_load_next_to_them() {
    let f = fixture(MANIFEST, FILES);
    let p = load_for(&f, Some("x86_64-windows"));
    let graph = Graph::with_tests(&p).unwrap();
    let dir = "build/x86_64-windows/debug";
    let copies: Vec<(String, String)> = graph
        .tasks
        .iter()
        .filter(|t| t.kind == TaskKind::Copy)
        .map(|t| (slashed(&t.inputs[0]), slashed(&t.outputs[0])))
        .collect();
    // One copy per directory that needs the DLL: `test/` has scenes (and smoke
    // has none), `test/engine/unit/` has pool and vec, once each.
    assert_eq!(
        copies,
        [
            (
                format!("{dir}/bin/util.dll"),
                format!("{dir}/test/engine/unit/util.dll")
            ),
            (
                format!("{dir}/bin/util.dll"),
                format!("{dir}/test/util.dll")
            ),
        ]
    );
    // The program is not linked before its DLLs are in place.
    let pool = link(&graph, &format!("{dir}/test/engine/unit/pool.exe"));
    let copy = graph
        .tasks
        .iter()
        .position(|t| slashed(&t.outputs[0]) == format!("{dir}/test/engine/unit/util.dll"))
        .unwrap();
    let id = graph
        .tasks
        .iter()
        .position(|t| t.outputs == pool.outputs)
        .unwrap();
    assert!(graph.deps(id).contains(&copy));
    // Windows finds the DLL beside the program: no run path.
    assert!(rpaths(&command_for(pool, &p).args).is_empty());
    // The test of a shared library links its objects: nothing to load.
    assert!(
        !copies.iter().any(|(_, to)| to.contains("test/util/")),
        "{copies:?}"
    );
    // And nowhere else is a DLL copied.
    let elsewhere = linux(&f);
    assert!(
        Graph::with_tests(&elsewhere)
            .unwrap()
            .tasks
            .iter()
            .all(|t| t.kind != TaskKind::Copy)
    );
}

#[test]
fn a_copy_task_copies_the_file_itself_and_is_tracked() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    f.write("from/util.dll", "dll bytes");
    let task = Task {
        kind: TaskKind::Copy,
        target: 0,
        lang: forge_build::lang::Lang::C,
        inputs: vec![PathBuf::from("from/util.dll")],
        implicit_inputs: vec![],
        outputs: vec![PathBuf::from("build/debug/test/util.dll")],
    };
    let graph = Graph::new(vec![task.clone()]).unwrap();
    // The stub would answer any program: the copy must not need one.
    let spec = command_for(&task, &p);
    assert_eq!(spec.program, "forge-copy");
    forge_build::build::build(&p, &graph, &VersionStub, common::jobs(1)).unwrap();
    let copy = f.root.join("build/debug/test/util.dll");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "dll bytes");
    // Recorded like any task: up to date, then rebuilt when the source changes
    // or the copy is gone.
    let plan = forge_build::build::prepare(&graph, &p, &VersionStub);
    assert!(plan.dirty.is_empty(), "{:?}", plan.dirty);
    f.write("from/util.dll", "new bytes");
    forge_build::build::build(&p, &graph, &VersionStub, common::jobs(1)).unwrap();
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "new bytes");
    std::fs::remove_file(&copy).unwrap();
    assert!(
        !forge_build::build::prepare(&graph, &p, &VersionStub)
            .dirty
            .is_empty()
    );
}

// A DLL copy sits downstream of the DLL's link, so early cutoff applies to it
// like to an archive: when the DLL was rebuilt but came out identical, the copy
// beside the test program is not made again.

/// Runs no process. A compile writes the source's text as the object; a link
/// writes `exe` for a program and, for the DLL, either a fixed `dll` or the
/// objects it was given (plus a fixed import library).
struct FakeToolchain {
    log: Mutex<Vec<String>>,
    dll_follows_objects: bool,
}

impl Executor for FakeToolchain {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let ok = |stdout: &str| {
            Ok(Outcome {
                signal: None,
                code: Some(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
            })
        };
        let args = &spec.args;
        if args.iter().any(|a| a == "--version") {
            return ok("clang version 17.0.0\n");
        }
        let after = |flag: &str| {
            let i = args.iter().position(|a| a == flag)?;
            args.get(i + 1).cloned()
        };
        let out = after("-o").expect("a compile or a link names its output with -o");
        let bytes = if let Some(source) = after("-c") {
            let depfile = after("-MF").expect("a compile writes a depfile");
            std::fs::write(spec.cwd.join(depfile), format!("{out}: {source}\n"))?;
            self.log.lock().unwrap().push(format!("compile {source}"));
            std::fs::read(spec.cwd.join(&source))?
        } else {
            self.log.lock().unwrap().push(format!("link {out}"));
            // the import library of a DLL
            if let Some(implib) = args.iter().find_map(|a| a.strip_prefix("-Wl,/IMPLIB:")) {
                std::fs::write(spec.cwd.join(implib), b"implib")?;
            }
            if !out.ends_with(".dll") {
                b"exe".to_vec()
            } else if self.dll_follows_objects {
                args.iter()
                    .take_while(|a| !a.starts_with('-'))
                    .flat_map(|o| std::fs::read(spec.cwd.join(o)).unwrap())
                    .collect()
            } else {
                b"dll".to_vec()
            }
        };
        std::fs::write(spec.cwd.join(out), bytes)?;
        ok("")
    }
}

/// Builds the Windows test of a shared library, edits the library's source,
/// builds again, and says whether the DLL copy beside the program was made
/// again. The copy's modification time is set far in the past before the
/// second build, so a copy made then shows.
fn copy_made_again_after_edit(dll_follows_objects: bool) -> bool {
    let manifest = concat!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\ncxx = \"17\"\n",
        "[lib.util]\nkind = \"shared\"\nsources = [\"util.cpp\"]\n",
        "[test.t]\nsources = [\"t.cpp\"]\ndeps = [\"util\"]\n",
    );
    let f = Fixture::new(manifest);
    f.write("util.cpp", "int util() { return 1; }\n");
    f.write("t.cpp", "int main() { return 0; }\n");
    let p = load_for(&f, Some("x86_64-windows"));
    let graph = Graph::with_tests(&p).unwrap();
    let fake = FakeToolchain {
        log: Mutex::new(vec![]),
        dll_follows_objects,
    };
    let copy = f.root.join("build/x86_64-windows/debug/test/util.dll");

    forge_build::build::build(&p, &graph, &fake, common::jobs(1)).unwrap();
    assert!(copy.is_file(), "the first build copies the DLL");
    assert!(
        fake.log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("util.dll")),
        "{:?}",
        fake.log
    );

    // The copy's content is what the planner looks at, not its time.
    let past = SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options()
        .write(true)
        .open(&copy)
        .unwrap()
        .set_modified(past)
        .unwrap();
    {
        let dirty = forge_build::build::prepare(&graph, &p, &fake).dirty;
        assert!(dirty.is_empty(), "{dirty:?}");
    }

    // A comment edit: the compile runs and its object differs from the last.
    f.write("util.cpp", "int util() { return 1; } // comment\n");
    fake.log.lock().unwrap().clear();
    forge_build::build::build(&p, &graph, &fake, common::jobs(1)).unwrap();
    let log = fake.log.lock().unwrap().clone();
    assert!(log.iter().any(|l| l == "compile util.cpp"), "{log:?}");
    assert!(
        log.iter().any(|l| l.ends_with("util.dll")),
        "the DLL is relinked: {log:?}"
    );
    assert!(
        forge_build::build::prepare(&graph, &p, &fake)
            .dirty
            .is_empty()
    );
    std::fs::metadata(&copy).unwrap().modified().unwrap() > past
}

#[test]
fn a_dll_copy_is_cut_off_when_the_rebuilt_dll_is_identical() {
    assert!(!copy_made_again_after_edit(false));
}

#[test]
fn a_dll_copy_is_made_again_when_the_rebuilt_dll_differs() {
    assert!(copy_made_again_after_edit(true));
}

// -------------------------------------------------------- explain / compdb

#[test]
fn explain_shows_the_merged_settings_and_what_a_scoped_test_gets() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let scoped = unix(explain_config(&p, "engine/unit").unwrap());
    for want in [
        "lib.engine.test.unit  [test, scoped to lib.engine]",
        "deps (private):",
        "util",
        "programs:",
        "engine/unit/pool",
        concat!("-> ", d!("test/engine/unit/pool")),
        "engine/unit/vec",
        "from lib.engine (full access; its objects are linked, not its archive):",
        "defines: ENGINE_INTERNAL",
        "lib.engine (defines)",
        "include: engine/src",
    ] {
        assert!(scoped.contains(want), "{want:?} in\n{scoped}");
    }
    // The table can be named as written, too.
    assert_eq!(
        unix(explain_config(&p, "lib.engine.test.unit").unwrap()),
        scoped
    );
    let top = unix(explain_config(&p, "scenes").unwrap());
    assert!(top.contains("test.scenes  [test]"), "{top}");
    assert!(!top.contains("full access"), "{top}");
    assert!(top.contains("from deps:"), "{top}");
    assert!(top.contains("engine: engine/include"), "{top}");
}

#[test]
fn explain_names_the_test_tables_and_explains_their_links() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let cwd = f.root.clone();
    let summary = unix(explain_arg(&p, None, &cwd, &VersionStub).unwrap());
    // The plan covers what `forge build` builds; the tests are listed beside it.
    assert!(!summary.contains(d!("test/scenes:")), "{summary}");
    assert!(
        summary.contains("Tests (not built by `forge build`"),
        "{summary}"
    );
    assert!(
        summary.contains("engine/unit  [engine/unit/pool, engine/unit/vec]"),
        "{summary}"
    );
    assert!(summary.contains("scenes  [scenes]"), "{summary}");

    let text = unix(explain_arg(&p, Some(Path::new("engine/unit")), &cwd, &VersionStub).unwrap());
    assert!(
        text.contains("lib.engine.test.unit  [test, scoped"),
        "{text}"
    );
    for want in [
        d!("test/engine/unit/pool  [link C++]"),
        d!("test/engine/unit/vec  [link C++]"),
        "reason:   no previous build record",
    ] {
        assert!(text.contains(want), "{want:?} in\n{text}");
    }
    // A test's object or program can be asked for by path.
    let object = explain_arg(
        &p,
        Some(Path::new(d!("obj/test/scenes/tests/scenes/a.cpp.o"))),
        &cwd,
        &VersionStub,
    )
    .unwrap();
    assert!(object.contains("[compile C++]"), "{object}");
    let source = explain_arg(
        &p,
        Some(Path::new("engine/tests/pool.cpp")),
        &cwd,
        &VersionStub,
    )
    .unwrap();
    assert!(source.contains("[compile C++]"), "{source}");
}

#[test]
fn compile_commands_include_every_test_source_without_building() {
    let f = fixture(MANIFEST, FILES);
    let p = linux(&f);
    let entries = compdb::entries(&p, &Graph::with_tests(&p).unwrap());
    let files: Vec<String> = entries.iter().map(|e| unix(e.file.clone())).collect();
    for src in [
        "engine/tests/pool.cpp",
        "engine/tests/vec.cpp",
        "engine/tests/support/helper.cpp",
        "tests/scenes/a.cpp",
        "tests/smoke.cpp",
        "util/tests/u.cpp",
    ] {
        assert!(files.iter().any(|f| f.ends_with(src)), "{src} in {files:?}");
    }
    let pool = entries
        .iter()
        .find(|e| unix(e.file.clone()).ends_with("engine/tests/pool.cpp"))
        .unwrap();
    assert!(
        pool.arguments.contains(&"-DENGINE_INTERNAL".to_string()),
        "{pool:?}"
    );
    assert!(
        unix(pool.output.clone()).ends_with(d!("obj/test/engine/unit/engine/tests/pool.cpp.o")),
        "{pool:?}"
    );
}

#[test]
fn a_test_source_is_checked_for_its_language_standard() {
    let f = fixture(
        "[workspace]\nname = \"t\"\nversion = \"1\"\n[test.x]\nsources = [\"x.cpp\"]\n",
        &["x.cpp"],
    );
    let e = match f.load() {
        Ok(_) => panic!("a C++ test needs a standard"),
        Err(e) => e.to_string(),
    };
    assert!(e.contains("no C++ standard is set"), "{e}");
}

const TEST_ONLY_DEP: &str = r#"[workspace]
name = "t"
version = "1"
cxx = "17"

[dependency.helper]
path = "vendor/helper"
kind = "sources"
files = ["src/*.cpp"]
include.public = ["include"]
deps = ["inner"]

[dependency.inner]
path = "vendor/inner"
kind = "sources"
files = ["src/*.cpp"]

[bin.app]
sources = ["app.cpp"]

[test.t]
sources = ["tests/t.cpp"]
deps = ["helper"]
"#;

#[test]
fn a_dependency_only_a_test_uses_is_prepared_and_built() {
    let f = fixture(
        TEST_ONLY_DEP,
        &[
            "app.cpp",
            "tests/t.cpp",
            "vendor/helper/src/helper.cpp",
            "vendor/inner/src/inner.cpp",
        ],
    );
    let p = linux(&f);
    for name in ["helper", "inner"] {
        let t = p.targets.iter().find(|t| t.name == name).unwrap();
        assert_eq!(t.kind, BuildTargetKind::StaticLibrary, "{name}");
        assert_eq!(t.sources.len(), 1, "{name} has its files");
    }
    let graph = Graph::with_tests(&p).unwrap();
    let t = link(&graph, d!("test/t"));
    let implicit = paths(&t.implicit_inputs);
    assert!(
        implicit.iter().any(|i| i.ends_with("lib/libhelper.a")),
        "{implicit:?}"
    );
    assert!(
        implicit.iter().any(|i| i.ends_with("lib/libinner.a")),
        "{implicit:?}"
    );
    link(&graph, d!("lib/libhelper.a"));
    link(&graph, d!("lib/libinner.a"));
}

// ------------------------------------------------------ a real compiler

const REAL: &str = r#"[workspace]
name = "t"
version = "1"
cxx = "17"

[lib.core]
sources = ["core/core.cpp"]
include.public = ["core"]

[lib.ext]
kind = "shared"
sources = ["ext/ext.cpp"]
include.public = ["ext"]
flags = ["-fvisibility=hidden"]

[lib.engine]
kind = "shared"
sources = ["engine/engine.cpp"]
include.public = ["engine"]
flags = ["-fvisibility=hidden"]
deps = ["core"]

[lib.engine.test.unit]
sources = ["engine/tests/unit.cpp"]

[lib.core.test.pair]
programs = ["core/tests/*.cpp"]
deps = ["ext"]

[test.scenes]
sources = ["tests/scenes.cpp"]
deps = ["engine"]

[bin.app]
sources = ["app.cpp"]
deps = ["engine"]
"#;

fn export_header(name: &str, upper: &str, function: &str) -> (String, String) {
    (
        format!("{name}/{name}.hpp"),
        format!(
            "#pragma once\n#if defined(_WIN32)\n#  if defined({upper}_BUILDING)\n#    define {upper}_API __declspec(dllexport)\n#  else\n#    define {upper}_API __declspec(dllimport)\n#  endif\n#else\n#  define {upper}_API __attribute__((visibility(\"default\")))\n#endif\n{upper}_API int {function}();\n"
        ),
    )
}

fn real_files() -> Vec<(String, String)> {
    let mut files = vec![
        ("core/core.hpp".to_string(), "int core_value();\n".to_string()),
        (
            "core/core.cpp".to_string(),
            // `core_secret` is in no header.
            "#include \"core.hpp\"\nint core_secret() { return 3; }\nint core_value() { return 40; }\n"
                .to_string(),
        ),
        (
            "ext/ext.cpp".to_string(),
            "#include \"ext.hpp\"\nint ext_value() { return 5; }\n".to_string(),
        ),
        (
            "engine/engine.cpp".to_string(),
            // `engine_secret` is hidden: the shared library does not export it.
            "#include \"engine.hpp\"\n#include \"core.hpp\"\nint engine_secret() { return 7; }\nint engine_value() { return core_value() + 2; }\n"
                .to_string(),
        ),
        (
            "engine/tests/unit.cpp".to_string(),
            // Internal functions of both libraries, reachable only through objects.
            "#include <cstdio>\n#include \"core.hpp\"\n#include \"engine.hpp\"\nint engine_secret();\nint core_secret();\nint main() {\n  std::printf(\"%d %d %d\\n\", engine_secret(), core_secret(), engine_value());\n  return engine_secret() == 7 && core_secret() == 3 && engine_value() == 42 ? 0 : 1;\n}\n"
                .to_string(),
        ),
        (
            "core/tests/one.cpp".to_string(),
            "#include \"ext.hpp\"\nint core_secret();\nint main() { return core_secret() == 3 && ext_value() == 5 ? 0 : 1; }\n"
                .to_string(),
        ),
        (
            "core/tests/two.cpp".to_string(),
            "#include \"core.hpp\"\n#include \"ext.hpp\"\nint main() { return core_value() == 40 && ext_value() == 5 ? 0 : 1; }\n"
                .to_string(),
        ),
        (
            "tests/scenes.cpp".to_string(),
            "#include \"engine.hpp\"\nint main() { return engine_value() == 42 ? 0 : 1; }\n"
                .to_string(),
        ),
        (
            "app.cpp".to_string(),
            "#include \"engine.hpp\"\nint main() { return engine_value() == 42 ? 0 : 1; }\n"
                .to_string(),
        ),
    ];
    for (name, upper, function) in [
        ("ext", "EXT", "ext_value"),
        ("engine", "ENGINE", "engine_value"),
    ] {
        let (path, text) = export_header(name, upper, function);
        files.push((path, text));
    }
    files
}

fn run_program(f: &Fixture, name: &str) {
    let exe = f.root.join("build/debug/test").join(common::exe(name));
    let elsewhere = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(&exe)
        .current_dir(elsewhere.path())
        .output()
        .unwrap_or_else(|e| panic!("cannot run {}: {e}", exe.display()));
    assert!(
        out.status.success(),
        "{name} failed: {:?}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn forge_ok(f: &Fixture, args: &[&str]) -> String {
    let out = f.forge(args);
    let text = unix(format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ));
    assert!(out.status.success(), "forge {args:?}: {text}");
    text
}

#[test]
fn tests_call_internal_functions_of_static_and_shared_libraries() {
    let Some(cxx) = common::real_cxx() else {
        eprintln!("skipping: no C++ compiler can be run");
        return;
    };
    let f = Fixture::with_toolchain(REAL, &cxx, &cxx);
    for (path, text) in real_files() {
        f.write(&path, &text);
    }

    // A plain build leaves the tests alone, and still tells editors about them.
    forge_ok(&f, &["build"]);
    assert!(!f.root.join("build/debug/test").exists());
    let db = std::fs::read_to_string(f.root.join("build/compile_commands.json")).unwrap();
    assert!(db.contains("engine/tests/unit.cpp"), "{db}");
    assert!(db.contains("core/tests/one.cpp"), "{db}");

    // A scoped test of a shared library: `engine_secret` is hidden, so the
    // program must contain the library's objects.
    let out = forge_ok(&f, &["build", "engine/unit"]);
    assert!(
        out.contains("Linking build/debug/test/engine/unit"),
        "{out}"
    );
    assert!(!out.contains("Linking build/debug/lib/libengine"), "{out}");
    run_program(&f, "engine/unit");

    // A scoped test of a static library, with programs and a shared dependency
    // that the programs must find from `test/core/pair/`.
    forge_ok(&f, &["build", "core/pair"]);
    run_program(&f, "core/pair/one");
    run_program(&f, "core/pair/two");

    // A top-level test uses the shared library.
    forge_ok(&f, &["build", "scenes"]);
    run_program(&f, "scenes");

    // Nothing is rebuilt, and an edit to the library reaches the test.
    let again = forge_ok(&f, &["build", "engine/unit"]);
    assert!(again.contains("Build is up to date"), "{again}");
    f.write(
        "engine/engine.cpp",
        "#include \"engine.hpp\"\n#include \"core.hpp\"\nint engine_secret() { return 8; }\nint engine_value() { return core_value() + 2; }\n",
    );
    forge_ok(&f, &["build", "engine/unit"]);
    let exe = f
        .root
        .join("build/debug/test")
        .join(common::exe("engine/unit"));
    let out = std::process::Command::new(exe).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "the changed library is in the test"
    );
}

#[test]
fn a_test_builds_and_runs_with_a_sources_dependency_nothing_else_uses() {
    let Some(cxx) = common::real_cxx() else {
        eprintln!("skipping: no C++ compiler can be run");
        return;
    };
    let f = Fixture::with_toolchain(TEST_ONLY_DEP, &cxx, &cxx);
    f.write("app.cpp", "int main() { return 0; }\n");
    f.write("vendor/helper/include/helper.hpp", "int helper_value();\n");
    f.write(
        "vendor/helper/src/helper.cpp",
        "#include \"helper.hpp\"\nint inner_value();\nint helper_value() { return inner_value() + 1; }\n",
    );
    f.write(
        "vendor/inner/src/inner.cpp",
        "int inner_value() { return 6; }\n",
    );
    f.write(
        "tests/t.cpp",
        "#include \"helper.hpp\"\nint main() { return helper_value() == 7 ? 0 : 1; }\n",
    );
    forge_ok(&f, &["build", "t"]);
    run_program(&f, "t");
}
