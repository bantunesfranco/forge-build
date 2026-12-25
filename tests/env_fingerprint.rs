//! Watched environment variables in the task fingerprint. The environment is
//! given to the project as a snapshot (never set on this process), targets are
//! pinned and the toolchain is a fake, so nothing here depends on the host.
mod common;

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use common::{Fixture, VersionStub};
use forge_build::{
    build::{BuildError, BuildOptions, BuildPlan, build, db_path, prepare},
    compdb,
    configure::model::Invocation,
    database::{Database, RecordEnv},
    executor::{CommandSpec, Executor, Outcome},
    explain::explain_arg,
    fingerprint::{command_hash, compiler_identity},
    graph::{Graph, TaskKind},
    planner::DirtyReason,
    project::Project,
    watched_env::EnvSnapshot,
};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
    "[lib.util]\nsources = [\"util.c\"]\n",
    "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"util\"]\n",
);

fn fixture(c: &str, cxx: &str) -> Fixture {
    let f = Fixture::with_toolchain(MANIFEST, c, cxx);
    f.write("util.c", "int util(void) { return 1; }\n");
    f.write("main.c", "int main(void) { return 0; }\n");
    f
}

fn clang() -> Fixture {
    fixture("clang", "clang++")
}

/// The project for `target`, run under exactly the variables in `env`.
fn load(f: &Fixture, target: &str, env: &[(&str, &str)]) -> Project {
    let inv = Invocation {
        target: Some(target.to_string()),
        ..f.invocation()
    };
    let mut project = f.load_with(&inv, &VersionStub).unwrap();
    project.watched_env = EnvSnapshot::from_vars(env.iter().copied());
    project
}

fn plan(project: &Project) -> (Graph, BuildPlan) {
    let graph = Graph::from_project(project).unwrap();
    let plan = prepare(&graph, project, &VersionStub);
    (graph, plan)
}

/// The kinds of the tasks whose hash differs between two environments.
fn changed_by(f: &Fixture, target: &str, env: &[(&str, &str)]) -> Vec<TaskKind> {
    let (graph, before) = plan(&load(f, target, &[]));
    let (_, after) = plan(&load(f, target, env));
    let mut kinds: Vec<TaskKind> = (0..graph.tasks.len())
        .filter(|&id| before.hashes[id] != after.hashes[id])
        .map(|id| graph.tasks[id].kind)
        .collect();
    kinds.sort_by_key(|&kind| kind_order(kind));
    kinds
}

fn kind_order(kind: TaskKind) -> u8 {
    match kind {
        TaskKind::Compile => 0,
        TaskKind::Archive => 1,
        TaskKind::Link => 2,
        TaskKind::Copy => 3,
    }
}

const COMPILES: [TaskKind; 2] = [TaskKind::Compile, TaskKind::Compile];
const LINK: [TaskKind; 1] = [TaskKind::Link];
const COMPILES_AND_LINK: [TaskKind; 3] = [TaskKind::Compile, TaskKind::Compile, TaskKind::Link];

#[test]
fn a_loaded_project_holds_the_variables_of_this_process() {
    let f = clang();
    f.write(
        "toolchain.toml",
        "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\nenv = [\"PATH\"]\n",
    );
    let prepared = f.load().unwrap();
    let unprepared =
        Project::load_unprepared(&f.manifest(), &f.invocation(), &VersionStub).unwrap();
    for project in [prepared, unprepared] {
        let seen = project.watched_env.for_task(
            project.platform.compiler,
            project.platform.os,
            TaskKind::Link,
            &project.toolchains.env,
        );
        let path = seen.iter().find(|(n, _)| n == "PATH").map(|(_, v)| v);
        assert_eq!(path.cloned(), std::env::var("PATH").ok());
    }
}

#[test]
fn with_no_watched_variable_set_the_hashes_are_those_of_the_commands_alone() {
    let f = clang();
    let project = load(&f, "x86_64-linux", &[("UNRELATED", "x")]);
    let (graph, plan) = plan(&project);
    assert_eq!(plan.watched, vec![Vec::new(); graph.tasks.len()]);
    for (spec, hash) in plan.specs.iter().zip(&plan.hashes) {
        let identity = compiler_identity(&VersionStub, &spec.program, &project.root);
        assert_eq!(*hash, command_hash(spec, &identity), "{}", spec.display());
    }
}

#[test]
fn the_plan_lists_what_each_task_runs_under() {
    let f = clang();
    let env = [("CPATH", "/inc"), ("LIBRARY_PATH", "/lib")];
    let (graph, plan) = plan(&load(&f, "x86_64-linux", &env));
    assert_eq!(plan.watched.len(), graph.tasks.len());
    for (task, watched) in graph.tasks.iter().zip(&plan.watched) {
        let expected: &[(&str, &str)] = match task.kind {
            TaskKind::Compile => &env[..1],
            TaskKind::Link => &env[1..],
            TaskKind::Archive | TaskKind::Copy => &[],
        };
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        assert_eq!(*watched, expected, "{:?}", task.kind);
    }
}

#[test]
fn a_variable_changes_the_hashes_of_the_tasks_that_read_it() {
    let f = clang();
    let by = |name| changed_by(&f, "x86_64-linux", &[(name, "/x")]);
    assert_eq!(by("CPATH"), COMPILES);
    assert_eq!(by("LIBRARY_PATH"), LINK);
    assert_eq!(by("GCC_EXEC_PREFIX"), COMPILES_AND_LINK);
    assert_eq!(by("CCC_OVERRIDE_OPTIONS"), COMPILES_AND_LINK);
    // read on other targets only, or by nothing
    assert_eq!(by("SDKROOT"), []);
    assert_eq!(by("INCLUDE"), []);
}

#[test]
fn on_an_msvc_target_include_changes_compiles_and_lib_changes_links() {
    let f = fixture("cl", "cl");
    let by = |name| changed_by(&f, "x86_64-windows", &[(name, "C:/x")]);
    assert_eq!(by("INCLUDE"), COMPILES);
    assert_eq!(by("LIB"), LINK);
    assert_eq!(by("CL"), COMPILES_AND_LINK);
    assert_eq!(by("CPATH"), []);
}

#[test]
fn a_toolchain_env_name_applies_to_compiles_and_links() {
    let f = clang();
    f.write(
        "toolchain.toml",
        "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\nenv = [\"MY_WRAPPER\"]\n",
    );
    assert_eq!(
        changed_by(&f, "x86_64-linux", &[("MY_WRAPPER", "on")]),
        COMPILES_AND_LINK
    );
}

#[test]
fn a_variable_forge_sets_for_a_command_is_not_watched_for_it() {
    let f = clang();
    f.write(
        "toolchain.toml",
        "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\nenv = [\"ZERO_AR_DATE\"]\n",
    );
    let env = [("ZERO_AR_DATE", "0")];

    // For a macOS link forge sets it, so the inherited value never reaches the
    // linker. The compiles do inherit it.
    assert_eq!(changed_by(&f, "arm64-macos", &env), COMPILES);
    let (graph, mac) = plan(&load(&f, "arm64-macos", &env));
    for (id, task) in graph.tasks.iter().enumerate() {
        let inherited = task.kind == TaskKind::Compile;
        assert_eq!(mac.watched[id].is_empty(), !inherited, "{:?}", task.kind);
        let set = mac.specs[id].env.iter().any(|(n, _)| n == "ZERO_AR_DATE");
        assert_eq!(set, !inherited, "{:?}", task.kind);
    }

    // elsewhere forge sets nothing, and the link sees the inherited value
    assert_eq!(changed_by(&f, "x86_64-linux", &env), COMPILES_AND_LINK);
}

#[test]
fn printed_commands_do_not_show_the_variables() {
    let f = clang();
    let env = [("CPATH", "/inc"), ("LIBRARY_PATH", "/lib")];
    let plain = load(&f, "x86_64-linux", &[]);
    let set = load(&f, "x86_64-linux", &env);
    let (graph, before) = plan(&plain);
    let (_, after) = plan(&set);
    assert_eq!(before.specs, after.specs);
    assert_eq!(
        compdb::render(&compdb::entries(&plain, &graph)),
        compdb::render(&compdb::entries(&set, &graph))
    );
}

/// Runs no process. A compile writes `object of <source>`, whatever the source
/// says; the archiver and the linker write the concatenation of their inputs.
#[derive(Default)]
struct Fake {
    ran: Mutex<Vec<String>>,
}

impl Fake {
    /// What ran since the last call: the source of a compile, else `archive`
    /// or `link`.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.ran.lock().unwrap())
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let i = args.iter().position(|a| a == flag).unwrap();
    &args[i + 1]
}

fn concat(cwd: &Path, inputs: &[String]) -> Vec<u8> {
    inputs
        .iter()
        .flat_map(|i| fs::read(cwd.join(i)).unwrap())
        .collect()
}

impl Executor for Fake {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let args = &spec.args;
        if args.iter().any(|a| a == "--version") {
            return VersionStub.run(spec);
        }
        let (what, out, bytes) = if args[0] == "crs" {
            let bytes = concat(&spec.cwd, &args[2..]);
            ("archive".to_string(), args[1].clone(), bytes)
        } else if args.iter().any(|a| a == "-c") {
            let source = arg_after(args, "-c");
            let out = arg_after(args, "-o");
            fs::write(
                spec.cwd.join(arg_after(args, "-MF")),
                format!("{out}: {source}\n"),
            )
            .unwrap();
            let bytes = format!("object of {source}").into_bytes();
            (source.to_string(), out.to_string(), bytes)
        } else {
            let inputs: Vec<String> = args
                .iter()
                .take_while(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            let bytes = concat(&spec.cwd, &inputs);
            ("link".to_string(), arg_after(args, "-o").to_string(), bytes)
        };
        fs::write(spec.cwd.join(out), bytes).unwrap();
        self.ran.lock().unwrap().push(what);
        Ok(Outcome {
            signal: None,
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

fn try_build(f: &Fixture, exec: &Fake, env: &[(&str, &str)]) -> Result<(), BuildError> {
    let project = load(f, "x86_64-linux", env);
    let graph = Graph::from_project(&project).unwrap();
    let opts = BuildOptions {
        jobs: 1,
        ..BuildOptions::default()
    };
    build(&project, &graph, exec, opts)
}

fn run(f: &Fixture, exec: &Fake, env: &[(&str, &str)]) -> Vec<String> {
    try_build(f, exec, env).unwrap();
    let mut ran = exec.take();
    ran.sort();
    ran
}

/// Every compile is dirty because `CPATH` changed, and nothing else is dirty
/// for a reason of its own.
fn assert_compiles_dirty(f: &Fixture, env: &[(&str, &str)]) {
    let (graph, plan) = plan(&load(f, "x86_64-linux", env));
    for (id, task) in graph.tasks.iter().enumerate() {
        match (task.kind, plan.dirty.get(&id)) {
            (TaskKind::Compile, Some(DirtyReason::EnvChanged { name, .. })) if name == "CPATH" => {}
            (TaskKind::Archive | TaskKind::Link, Some(DirtyReason::InputRebuilt(_))) => {}
            (kind, reason) => panic!("{kind:?}: {reason:?}"),
        }
    }
}

#[test]
fn setting_and_unsetting_a_variable_recompiles() {
    let f = clang();
    let exec = Fake::default();
    let set = [("CPATH", "/inc")];
    assert_eq!(run(&f, &exec, &[]).len(), 4);
    assert_eq!(run(&f, &exec, &[]), [""; 0]);

    assert_compiles_dirty(&f, &set);
    // the objects come out the same, so the archive and the link are cut off
    assert_eq!(run(&f, &exec, &set), ["main.c", "util.c"]);
    assert!(plan(&load(&f, "x86_64-linux", &set)).1.dirty.is_empty());

    assert_compiles_dirty(&f, &[]);
    assert_eq!(run(&f, &exec, &[]), ["main.c", "util.c"]);
}

#[test]
fn early_cutoff_compares_the_hash_that_includes_the_environment() {
    let f = clang();
    let exec = Fake::default();
    let env = [("CPATH", "/inc"), ("LIBRARY_PATH", "/lib")];
    assert_eq!(run(&f, &exec, &env).len(), 4);

    // The link is planned because of the recompile, then skipped: its record
    // holds the hash with `LIBRARY_PATH`, and that is what it is held against.
    f.write("util.c", "int util(void) { return 1; } // a comment\n");
    assert_eq!(run(&f, &exec, &env), ["util.c"]);
    assert_eq!(run(&f, &exec, &env), [""; 0]);
}

/// A task's kind, and what its record says it ran with: the reference and the
/// variables it stands for.
type Recorded = (TaskKind, RecordEnv, Option<Vec<(String, String)>>);

/// What the database says each task of the whole project ran with.
fn recorded(f: &Fixture) -> Vec<Recorded> {
    let project = load(f, "x86_64-linux", &[]);
    let graph = Graph::from_project(&project).unwrap();
    let db = Database::load_or_empty(&db_path(&project));
    graph
        .tasks
        .iter()
        .map(|task| {
            let rec = &db.tasks[&task.outputs[0]];
            (task.kind, rec.env, db.env_of(rec).map(<[_]>::to_vec))
        })
        .collect()
}

#[test]
fn a_build_records_what_each_task_ran_with() {
    let f = clang();
    let exec = Fake::default();
    // the second build leaves no record with the first value, so its entry goes
    for value in ["/old", "/new"] {
        run(&f, &exec, &[("CPATH", value)]);
        // the archive and the link are cut off, and keep their records
        for (kind, env, vars) in recorded(&f) {
            let expected = match kind {
                TaskKind::Compile => (
                    RecordEnv::Entry(0),
                    vec![("CPATH".to_string(), value.to_string())],
                ),
                _ => (RecordEnv::None, vec![]),
            };
            assert_eq!((env, vars), (expected.0, Some(expected.1)), "{kind:?}");
        }
    }
}

#[test]
fn records_outside_a_selected_target_keep_their_environment() {
    let f = clang();
    let exec = Fake::default();
    run(&f, &exec, &[("CPATH", "/all")]);

    let project = load(&f, "x86_64-linux", &[("CPATH", "/lib-only")]);
    let graph = Graph::from_project(&project)
        .unwrap()
        .select_target(&project, "util")
        .unwrap();
    build(&project, &graph, &exec, BuildOptions::default()).unwrap();
    // the object comes out the same, so the archive is cut off
    assert_eq!(exec.take(), ["util.c"]);

    let mut compiles: Vec<String> = recorded(&f)
        .into_iter()
        .filter(|(kind, ..)| *kind == TaskKind::Compile)
        .map(|(_, _, vars)| vars.unwrap()[0].1.clone())
        .collect();
    compiles.sort();
    assert_eq!(compiles, ["/all", "/lib-only"]);
}

/// The reason of each dirty task, keyed by what `Fake::take` calls it: the
/// source of a compile, else `archive` or `link`.
fn reasons(f: &Fixture, env: &[(&str, &str)]) -> BTreeMap<String, DirtyReason> {
    let (graph, plan) = plan(&load(f, "x86_64-linux", env));
    plan.dirty
        .into_iter()
        .map(|(id, reason)| (task_name(&graph, id), reason))
        .collect()
}

fn task_name(graph: &Graph, id: usize) -> String {
    let task = &graph.tasks[id];
    match task.kind {
        TaskKind::Compile => task.inputs[0].display().to_string(),
        TaskKind::Archive => "archive".to_string(),
        TaskKind::Link => "link".to_string(),
        TaskKind::Copy => "copy".to_string(),
    }
}

fn env_changed(name: &str, old: Option<&str>, new: Option<&str>) -> DirtyReason {
    DirtyReason::EnvChanged {
        name: name.to_string(),
        old: old.map(str::to_string),
        new: new.map(str::to_string),
    }
}

/// Builds under `before`, then gives the reason both compiles are dirty under
/// `after`.
fn compile_reason(f: &Fixture, before: &[(&str, &str)], after: &[(&str, &str)]) -> DirtyReason {
    run(f, &Fake::default(), before);
    let mut reasons = reasons(f, after);
    let util = reasons.remove("util.c").expect("util.c is dirty");
    assert_eq!(reasons.remove("main.c").as_ref(), Some(&util));
    util
}

#[test]
fn a_changed_variable_is_named_with_its_old_and_new_value() {
    let f = clang();
    assert_eq!(
        compile_reason(&f, &[("CPATH", "/a")], &[("CPATH", "/b")]),
        env_changed("CPATH", Some("/a"), Some("/b"))
    );
}

#[test]
fn a_variable_that_was_unset_now_is_named() {
    let f = clang();
    assert_eq!(
        compile_reason(&f, &[("CPATH", "/a")], &[]),
        env_changed("CPATH", Some("/a"), None)
    );
}

#[test]
fn a_newly_set_variable_is_named() {
    // nothing was set, so the records say "none", which is not "unknown"
    let f = clang();
    assert_eq!(
        compile_reason(&f, &[], &[("C_INCLUDE_PATH", "/c")]),
        env_changed("C_INCLUDE_PATH", None, Some("/c"))
    );
}

#[test]
fn a_toolchain_env_name_is_named_too_and_the_first_by_name_wins() {
    let f = clang();
    f.write(
        "toolchain.toml",
        "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\nenv = [\"MY_WRAPPER\"]\n",
    );
    // `CPATH` is the same; of the two that differ, `MY_WRAPPER` sorts first.
    let before = [("CPATH", "/a"), ("SOURCE_DATE_EPOCH", "1")];
    let after = [
        ("CPATH", "/a"),
        ("MY_WRAPPER", "on"),
        ("SOURCE_DATE_EPOCH", "2"),
    ];
    assert_eq!(
        compile_reason(&f, &before, &after),
        env_changed("MY_WRAPPER", None, Some("on"))
    );
}

/// Gives `util.c` another command line.
fn define_in_util(f: &Fixture) {
    let old = "sources = [\"util.c\"]\n";
    let new = "sources = [\"util.c\"]\ndefines = [\"EXTRA\"]\n";
    f.write("project.toml", &MANIFEST.replace(old, new));
}

#[test]
fn a_changed_command_under_the_same_environment_is_not_blamed_on_it() {
    let f = clang();
    let env = [("CPATH", "/a")];
    run(&f, &Fake::default(), &env);
    define_in_util(&f);
    assert_eq!(reasons(&f, &env)["util.c"], DirtyReason::CommandChanged);
    // when both changed, the environment is reported
    assert_eq!(
        reasons(&f, &[("CPATH", "/b")])["util.c"],
        env_changed("CPATH", Some("/a"), Some("/b"))
    );
}

#[test]
fn a_link_with_a_changed_environment_is_not_cut_off() {
    let f = clang();
    let exec = Fake::default();
    run(&f, &exec, &[("CPATH", "/a"), ("LIBRARY_PATH", "/l")]);
    // the objects come out the same, but the link reads another environment
    assert_eq!(
        run(&f, &exec, &[("CPATH", "/b"), ("LIBRARY_PATH", "/m")]),
        ["link", "main.c", "util.c"]
    );
}

/// Rewrites the database the way forge wrote version 1: each hash covers the
/// command alone, and no environment is recorded.
fn write_as_v1(f: &Fixture) {
    let project = load(f, "x86_64-linux", &[]);
    let (graph, plan) = plan(&project);
    let mut tasks = BTreeMap::new();
    for (id, task) in graph.tasks.iter().enumerate() {
        let rec = &plan.db.tasks[&task.outputs[0]];
        let spec = &plan.specs[id];
        let identity = compiler_identity(&VersionStub, &spec.program, &project.root);
        // postcard writes a tuple as it writes a struct of the same fields
        let old = (
            command_hash(spec, &identity),
            &rec.declared_inputs,
            &rec.inputs,
            &rec.outputs,
        );
        tasks.insert(task.outputs[0].clone(), old);
    }
    let bytes = postcard::to_allocvec(&(1u32, tasks)).unwrap();
    fs::write(db_path(&project), bytes).unwrap();
}

fn db_file(f: &Fixture) -> PathBuf {
    db_path(&load(f, "x86_64-linux", &[]))
}

fn db_version(f: &Fixture) -> u8 {
    fs::read(db_file(f)).unwrap()[0]
}

const SET: [(&str, &str); 2] = [("CPATH", "/inc"), ("LIBRARY_PATH", "/lib")];

/// A project built under [`SET`] whose database is then a version-1 file.
fn built_with_v1() -> (Fixture, Fake) {
    let f = clang();
    let exec = Fake::default();
    run(&f, &exec, &SET);
    write_as_v1(&f);
    (f, exec)
}

#[test]
fn upgrading_from_version_1_rebuilds_nothing_and_records_the_environment() {
    let (f, exec) = built_with_v1();

    let (_, adopted) = plan(&load(&f, "x86_64-linux", &SET));
    assert_eq!(adopted.dirty, BTreeMap::new());
    assert!(adopted.adopted);
    assert_eq!(db_version(&f), 1, "planning writes nothing");

    // nothing runs, and the database is saved all the same
    assert_eq!(run(&f, &exec, &SET), [""; 0]);
    assert_eq!(db_version(&f), 3);
    for (kind, env, vars) in recorded(&f) {
        let set = match kind {
            TaskKind::Compile => Some(("CPATH", "/inc")),
            TaskKind::Link => Some(("LIBRARY_PATH", "/lib")),
            TaskKind::Archive | TaskKind::Copy => None,
        };
        assert_eq!(
            matches!(env, RecordEnv::Entry(_)),
            set.is_some(),
            "{kind:?}"
        );
        assert_eq!(env == RecordEnv::None, set.is_none(), "{kind:?}");
        let expected: Vec<(String, String)> = set
            .into_iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect();
        assert_eq!(vars, Some(expected), "{kind:?}");
    }
    assert!(!plan(&load(&f, "x86_64-linux", &SET)).1.adopted);

    // from here on a change is seen and named
    let changed = reasons(&f, &[("CPATH", "/other"), ("LIBRARY_PATH", "/lib")]);
    let expected = env_changed("CPATH", Some("/inc"), Some("/other"));
    assert_eq!(changed["util.c"], expected);
    assert_eq!(changed["main.c"], expected);
    let relink = reasons(&f, &[("CPATH", "/inc")]);
    assert_eq!(
        relink,
        BTreeMap::from([(
            "link".to_string(),
            env_changed("LIBRARY_PATH", Some("/lib"), None)
        )])
    );
}

#[test]
fn a_version_1_record_with_a_changed_command_is_not_adopted() {
    let (f, _) = built_with_v1();
    define_in_util(&f);

    let (graph, plan) = plan(&load(&f, "x86_64-linux", &SET));
    assert!(plan.adopted, "the other tasks are");
    for (id, task) in graph.tasks.iter().enumerate() {
        let rec = &plan.db.tasks[&task.outputs[0]];
        let name = task_name(&graph, id);
        assert_eq!(rec.env == RecordEnv::Unknown, name == "util.c", "{name}");
        match name.as_str() {
            "util.c" => assert_eq!(plan.dirty[&id], DirtyReason::CommandChanged),
            "main.c" => assert!(!plan.dirty.contains_key(&id)),
            _ => assert!(
                matches!(plan.dirty[&id], DirtyReason::InputRebuilt(_)),
                "{name}: {:?}",
                plan.dirty[&id]
            ),
        }
    }
}

#[test]
fn a_version_1_record_is_adopted_when_the_task_is_dirty_for_another_reason() {
    let (f, _) = built_with_v1();
    f.write("util.c", "int util(void) { return 2; }\n");
    assert_eq!(
        reasons(&f, &SET)["util.c"],
        DirtyReason::InputChanged(PathBuf::from("util.c"))
    );
}

#[test]
fn version_1_records_outside_a_selected_target_stay_unknown() {
    let (f, exec) = built_with_v1();
    let project = load(&f, "x86_64-linux", &SET);
    let graph = Graph::from_project(&project)
        .unwrap()
        .select_target(&project, "util")
        .unwrap();
    build(&project, &graph, &exec, BuildOptions::default()).unwrap();
    assert_eq!(exec.take(), [""; 0]);

    assert_eq!(db_version(&f), 3);
    let mut unknown: Vec<TaskKind> = recorded(&f)
        .into_iter()
        .filter(|(_, env, _)| *env == RecordEnv::Unknown)
        .map(|(kind, ..)| kind)
        .collect();
    unknown.sort_by_key(|&kind| kind_order(kind));
    assert_eq!(unknown, [TaskKind::Compile, TaskKind::Link]);
}

#[test]
fn a_build_with_nothing_to_do_and_nothing_to_adopt_leaves_the_database_alone() {
    let f = clang();
    let exec = Fake::default();
    run(&f, &exec, &SET);
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    fs::File::options()
        .write(true)
        .open(db_file(&f))
        .unwrap()
        .set_modified(old)
        .unwrap();

    assert_eq!(run(&f, &exec, &SET), [""; 0]);
    assert_eq!(fs::metadata(db_file(&f)).unwrap().modified().unwrap(), old);
}

#[test]
fn explain_on_a_version_1_database_writes_nothing() {
    let (f, _) = built_with_v1();
    let before = fs::read(db_file(&f)).unwrap();
    let project = load(&f, "x86_64-linux", &SET);
    for arg in [None, Some(Path::new("util.c"))] {
        let text = explain_arg(&project, arg, &f.root, &VersionStub).unwrap();
        assert!(!text.contains("rebuild"), "{text}");
        assert!(text.contains("up to date"), "{text}");
    }
    assert_eq!(fs::read(db_file(&f)).unwrap(), before);
}

#[test]
fn explain_names_the_changed_variable() {
    let f = clang();
    run(&f, &Fake::default(), &SET);
    let project = load(&f, "x86_64-linux", &[("LIBRARY_PATH", "/lib")]);
    for arg in [None, Some(Path::new("util.c"))] {
        let text = explain_arg(&project, arg, &f.root, &VersionStub).unwrap();
        assert!(
            text.contains("CPATH changed (was /inc, now unset)"),
            "{text}"
        );
    }
}

/// The temporary files a save of the database may write to. Their names hold a
/// count of this process's writes, which stays well below the last one here.
fn temporary_paths(f: &Fixture) -> impl Iterator<Item = PathBuf> {
    let db = db_file(f).into_os_string();
    (0..1000).map(move |n| {
        let mut tmp = db.clone();
        tmp.push(format!(".tmp.{}.{n}", std::process::id()));
        PathBuf::from(tmp)
    })
}

/// Makes every save of the database fail, leaving the file itself readable: a
/// directory takes the place of each temporary file.
fn block_saves(f: &Fixture) {
    temporary_paths(f).for_each(|path| fs::create_dir(path).unwrap());
}

fn unblock_saves(f: &Fixture) {
    temporary_paths(f).for_each(|path| fs::remove_dir(path).unwrap());
}

#[test]
fn failing_to_save_adopted_records_does_not_fail_a_build_with_nothing_to_do() {
    let (f, exec) = built_with_v1();
    block_saves(&f);
    try_build(&f, &exec, &SET).unwrap();
    assert_eq!(exec.take(), [""; 0]);
    assert_eq!(db_version(&f), 1);

    // the next build adopts them again
    unblock_saves(&f);
    assert_eq!(run(&f, &exec, &SET), [""; 0]);
    assert_eq!(db_version(&f), 3);
}

#[test]
fn failing_to_save_after_tasks_ran_fails_the_build() {
    let (f, exec) = built_with_v1();
    f.write("util.c", "int util(void) { return 2; }\n");
    block_saves(&f);
    let error = try_build(&f, &exec, &SET).unwrap_err();
    assert!(matches!(error, BuildError::SaveDb { .. }), "{error}");
    assert_eq!(exec.take(), ["util.c"]);
}

/// Puts a file where the directory of the object of `util.c` goes, so that its
/// compile fails before anything is launched.
fn block_util_object_dir(f: &Fixture) {
    let (graph, plan) = plan(&load(f, "x86_64-linux", &SET));
    let util = (0..graph.tasks.len())
        .find(|&id| task_name(&graph, id) == "util.c")
        .unwrap();
    let object = plan.specs[util].cwd.join(&graph.tasks[util].outputs[0]);
    let dir = object.parent().unwrap();
    fs::remove_dir_all(dir).unwrap();
    fs::write(dir, "").unwrap();
}

const LAUNCH_FAILURE_TEST: &str =
    "failing_to_save_when_nothing_could_be_launched_keeps_the_build_failure";

#[test]
fn failing_to_save_when_nothing_could_be_launched_keeps_the_build_failure() {
    let (f, exec) = built_with_v1();
    block_util_object_dir(&f);
    block_saves(&f);
    let error = try_build(&f, &exec, &SET).unwrap_err();
    assert!(matches!(error, BuildError::Failed { count: 1 }), "{error}");
    assert_eq!(exec.take(), [""; 0]);
    assert_eq!(db_version(&f), 1);
}

// The warning goes to stderr, which only another process can read: this runs
// the test above in one.
#[test]
fn failing_to_save_when_nothing_could_be_launched_warns() {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", LAUNCH_FAILURE_TEST, "--nocapture"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("warning: cannot save build database"),
        "{stderr}"
    );
}
