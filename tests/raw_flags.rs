//! Raw argument lists (`flags`, `link_flags`) reach the compiler and linker
//! whole, in merge order, so a flag that takes its value as the next entry
//! keeps it, and a command takes each list once, however many ways it gets
//! there (spec 4.3). Lists that name things are sets. Every test pins
//! `--target` and names its toolchain, so nothing depends on the host.
mod common;

use common::{Fixture, VersionStub, compile_args_of};
use forge_build::{
    build::command_for,
    configure::model::Invocation,
    executor::path_arg,
    explain::explain_config,
    graph::{Graph, TaskKind},
    project::Project,
};

const HEAD: &str = "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n";

fn load(f: &Fixture) -> (Project, Graph) {
    let inv = Invocation {
        target: Some("x86_64-linux".to_string()),
        ..f.invocation()
    };
    let project = f.load_with(&inv, &VersionStub).unwrap();
    let graph = Graph::with_tests(&project).unwrap();
    (project, graph)
}

fn project(manifest: &str, files: &[&str]) -> (Fixture, Project, Graph) {
    let f = Fixture::new(manifest);
    for file in files {
        f.touch(file);
    }
    let (project, graph) = load(&f);
    (f, project, graph)
}

/// The command line of the link that writes the program `name`.
fn link_args(project: &Project, graph: &Graph, name: &str) -> Vec<String> {
    let task = graph
        .tasks
        .iter()
        .find(|t| t.kind == TaskKind::Link && t.outputs[0].ends_with(name))
        .unwrap_or_else(|| panic!("no link task for {name}"));
    command_for(task, project).args
}

/// The entries of `args` that are in `of`, in their order.
fn only<'a>(args: &'a [String], of: &[&str]) -> Vec<&'a str> {
    args.iter()
        .map(String::as_str)
        .filter(|a| of.contains(a))
        .collect()
}

fn has_run(args: &[String], run: &[&str]) -> bool {
    args.windows(run.len()).any(|w| w == run)
}

/// Two static libraries, both linked and compiled against by `app`.
const TWO_LIBS: &str = "[lib.a]\nsources = [\"a.c\"]\n[lib.b]\nsources = [\"b.c\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"a\", \"b\"]\n";

#[test]
fn every_isystem_keeps_its_directory() {
    let outside = tempfile::tempdir().unwrap();
    let dir = |name: &str| path_arg(&outside.path().join(name)).replace('\\', "/");
    let (a, b) = (dir("a"), dir("b"));
    let manifest = format!(
        "{HEAD}[bin.app]\nsources = [\"main.c\"]\nflags = [\"-isystem\", \"{a}\", \"-isystem\", \"{b}\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["main.c"]);
    let args = compile_args_of(&p, &g, "main.c");
    assert!(
        has_run(&args, &["-isystem", &a, "-isystem", &b]),
        "{args:?}"
    );
}

#[test]
fn flags_are_concatenated_in_merge_order_with_repeats() {
    let manifest = format!(
        "{HEAD}flags = [\"-Wshadow\", \"-Wall\"]\n\
[profile.debug]\nflags = [\"-Wall\"]\n\
[lib.core]\nsources = [\"core.c\"]\nflags.public = [\"-include\", \"x.h\", \"-include\", \"y.h\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"core\"]\n\
flags.linux = [\"-Wall\", \"-pipe\"]\nflags = [\"-fno-plt\", \"-Wall\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["core.c", "main.c"]);
    let args = compile_args_of(&p, &g, "main.c");
    let written = [
        "-Wshadow", "-Wall", "-fno-plt", "-pipe", "-include", "x.h", "y.h",
    ];
    assert_eq!(
        only(&args, &written),
        [
            "-Wshadow", "-Wall", // workspace
            "-Wall", // profile
            "-fno-plt", "-Wall", // target
            "-Wall", "-pipe", // target, conditional
            "-include", "x.h", "-include", "y.h", // dependency
        ],
        "{args:?}"
    );
}

#[test]
fn link_flags_keep_their_pairs_across_the_dependency_graph() {
    let manifest = format!(
        "{HEAD}\
[lib.core]\nsources = [\"core.c\"]\nlink_flags.public = [\"-Xlinker\", \"-z\", \"-Xlinker\", \"now\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"core\"]\n\
link_flags = [\"-Xlinker\", \"-z\", \"-Xlinker\", \"relro\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["core.c", "main.c"]);
    let args = link_args(&p, &g, "app");
    assert!(
        has_run(
            &args,
            &[
                "-Xlinker", "-z", "-Xlinker", "relro", "-Xlinker", "-z", "-Xlinker", "now"
            ]
        ),
        "{args:?}"
    );
}

#[test]
fn inherited_link_flags_are_on_a_link_line_once() {
    let manifest = format!(
        "{HEAD}link_flags = [\"-Xlinker\", \"-z\", \"-Xlinker\", \"now\"]\n\
[profile.debug]\nlink_flags = [\"-Wl,-T,x.ld\"]\n{TWO_LIBS}"
    );
    let (_f, p, g) = project(&manifest, &["a.c", "b.c", "main.c"]);
    let args = link_args(&p, &g, "app");
    let written = ["-Xlinker", "-z", "now", "-Wl,-T,x.ld"];
    assert_eq!(
        only(&args, &written),
        ["-Xlinker", "-z", "-Xlinker", "now", "-Wl,-T,x.ld"],
        "{args:?}"
    );
}

#[test]
fn public_flags_that_arrive_by_two_routes_are_there_once() {
    let manifest = format!(
        "{HEAD}\
[profile.debug]\nflags.public = [\"-include\", \"p.h\"]\n\
[feature.f]\nflags.public = [\"-include\", \"f.h\"]\nlink_flags.public = [\"-Xlinker\", \"f\"]\n\
[lib.a]\nsources = [\"a.c\"]\nfeatures = [\"f\"]\n\
[lib.b]\nsources = [\"b.c\"]\nfeatures = [\"f\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"a\", \"b\"]\nfeatures = [\"f\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["a.c", "b.c", "main.c"]);
    let compile = compile_args_of(&p, &g, "main.c");
    assert_eq!(
        only(&compile, &["-include", "p.h", "f.h"]),
        ["-include", "p.h", "-include", "f.h"],
        "{compile:?}"
    );
    let link = link_args(&p, &g, "app");
    assert_eq!(
        only(&link, &["-Xlinker", "f"]),
        ["-Xlinker", "f"],
        "{link:?}"
    );

    // And `explain` lists what the two libraries pass on once.
    let text = explain_config(&p, "bin.app").unwrap();
    let from_deps = text.split_once("  from deps:\n").unwrap().1;
    assert_eq!(from_deps.matches("f.h").count(), 1, "{text}");
}

#[test]
fn a_list_is_kept_whole_and_two_places_both_count() {
    let manifest = format!(
        "{HEAD}[lib.a]\nsources = [\"a.c\"]\nflags.public = [\"-Wall\", \"-Wall\"]\n\
[lib.b]\nsources = [\"b.c\"]\nflags.public = [\"-Wall\", \"-Wall\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"a\", \"b\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["a.c", "b.c", "main.c"]);
    assert_eq!(
        only(&compile_args_of(&p, &g, "a.c"), &["-Wall"]),
        ["-Wall"; 2]
    );
    assert_eq!(
        only(&compile_args_of(&p, &g, "main.c"), &["-Wall"]),
        ["-Wall"; 4]
    );
}

#[test]
fn a_unit_that_removed_an_entry_takes_it_from_no_other() {
    let manifest = format!(
        "{HEAD}link_flags = [\"-s\", \"-static\"]\n\
[lib.a]\nsources = [\"a.c\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"a\"]\nremove.link_flags = [\"-static\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["a.c", "main.c"]);
    // The bin's own copy has no `-static`; the library's is another list.
    let link = link_args(&p, &g, "app");
    assert_eq!(
        only(&link, &["-s", "-static"]),
        ["-s", "-s", "-static"],
        "{link:?}"
    );
}

#[test]
fn a_sources_dependency_gets_the_profile_flags_and_its_own() {
    let manifest = format!(
        "{HEAD}\
[profile.debug]\nflags = [\"-include\", \"p.h\"]\n\
[dependency.dep]\npath = \"vendor\"\nkind = \"sources\"\nfiles = [\"dep.c\"]\n\
flags = [\"-include\", \"d.h\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"dep\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["vendor/dep.c", "main.c"]);
    let task = g
        .tasks
        .iter()
        .find(|t| t.kind == TaskKind::Compile && t.inputs[0].ends_with("dep.c"))
        .unwrap();
    let args = command_for(task, &p).args;
    assert!(
        has_run(&args, &["-include", "p.h", "-include", "d.h"]),
        "{args:?}"
    );
}

#[test]
fn a_scoped_test_keeps_the_pairs_of_its_library_and_its_own() {
    let manifest = format!(
        "{HEAD}flags = [\"-include\", \"w.h\"]\n\
[lib.core]\nsources = [\"core.c\"]\nflags = [\"-include\", \"l.h\"]\n\
link_flags = [\"-Xlinker\", \"a\"]\n\
[lib.core.test.unit]\nsources = [\"unit.c\"]\nflags = [\"-include\", \"t.h\"]\n\
link_flags = [\"-Xlinker\", \"b\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["core.c", "unit.c"]);
    let compile = compile_args_of(&p, &g, "unit.c");
    assert!(
        has_run(
            &compile,
            &["-include", "w.h", "-include", "t.h", "-include", "l.h"]
        ),
        "{compile:?}"
    );
    // The workspace's list is in the test's settings and in the library's.
    assert_eq!(only(&compile, &["w.h"]), ["w.h"], "{compile:?}");
    let link = link_args(&p, &g, "unit");
    assert!(
        has_run(&link, &["-Xlinker", "b", "-Xlinker", "a"]),
        "{link:?}"
    );
}

#[test]
fn remove_drops_every_occurrence_of_a_flag() {
    let manifest = format!(
        "{HEAD}flags = [\"-Wall\"]\nlink_flags = [\"-s\"]\n\
[bin.app]\nsources = [\"main.c\"]\nflags = [\"-Wall\", \"-pipe\", \"-Wall\"]\n\
link_flags = [\"-s\", \"-static\"]\n\
remove.flags = [\"-Wall\"]\nremove.link_flags = [\"-s\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["main.c"]);
    let compile = compile_args_of(&p, &g, "main.c");
    assert_eq!(
        only(&compile, &["-Wall", "-pipe"]),
        ["-pipe"],
        "{compile:?}"
    );
    let link = link_args(&p, &g, "app");
    assert_eq!(only(&link, &["-s", "-static"]), ["-static"], "{link:?}");
}

#[test]
fn lists_that_name_things_still_drop_repeats() {
    let manifest = format!(
        "{HEAD}defines = [\"ONE\"]\ninclude = [\"inc\"]\nsystem = [\"math\"]\n\
[lib.core]\nsources = [\"core.c\", \"co*.c\"]\n\
defines.public = [\"ONE\"]\ninclude.public = [\"inc\"]\nsystem.public = [\"math\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"core\"]\n\
defines = [\"ONE\", \"ONE\"]\ninclude = [\"inc\", \"inc\"]\nsystem = [\"math\", \"math\"]\n"
    );
    let (_f, p, g) = project(&manifest, &["core.c", "main.c", "inc/a.h"]);
    let compile = compile_args_of(&p, &g, "main.c");
    assert_eq!(only(&compile, &["-DONE", "-Iinc"]), ["-DONE", "-Iinc"]);
    let link = link_args(&p, &g, "app");
    assert_eq!(only(&link, &["-lm"]), ["-lm"], "{link:?}");
    let compiles = g.tasks.iter().filter(|t| t.kind == TaskKind::Compile);
    assert_eq!(compiles.count(), 2, "each source once");
}

#[test]
fn explain_lists_every_flag_a_dependency_passes_on() {
    let manifest = format!(
        "{HEAD}\
[lib.core]\nsources = [\"core.c\"]\nflags.public = [\"-isystem\", \"a\", \"-isystem\", \"b\"]\n\
[bin.app]\nsources = [\"main.c\"]\ndeps = [\"core\"]\n"
    );
    let (_f, p, _g) = project(&manifest, &["core.c", "main.c"]);
    let text = explain_config(&p, "bin.app").unwrap();
    let from_deps: Vec<&str> = text
        .split_once("  from deps:\n")
        .unwrap_or_else(|| panic!("{text}"))
        .1
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("core: "))
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(from_deps, ["-isystem", "a", "-isystem", "b"], "{text}");
}

#[test]
fn a_repeated_private_abi_flag_is_warned_about_once() {
    let manifest =
        format!("{HEAD}[lib.core]\nsources = [\"core.c\"]\nflags = [\"-mavx2\", \"-mavx2\"]\n");
    let (_f, p, _g) = project(&manifest, &["core.c"]);
    let warnings = p
        .diagnostics
        .items
        .iter()
        .filter(|(_, m)| m.contains("-mavx2"))
        .count();
    assert_eq!(warnings, 1, "{:?}", p.diagnostics.items);
}

#[test]
fn removing_a_sequence_keeps_the_same_flag_with_another_value() {
    let manifest = format!(
        "{HEAD}flags = [\"-isystem\", \"/a\", \"-isystem\", \"/b\"]\n\
link_flags = [\"-Xlinker\", \"-s\", \"-Xlinker\", \"-x\"]\n\
[bin.app]\nsources = [\"main.c\"]\n\
remove.flags = [[\"-isystem\", \"/a\"]]\n\
remove.link_flags = [[\"-Xlinker\", \"-s\"]]\n"
    );
    let (_f, p, g) = project(&manifest, &["main.c"]);
    let args = compile_args_of(&p, &g, "main.c");
    assert_eq!(
        only(&args, &["-isystem", "/a", "/b"]),
        ["-isystem", "/b"],
        "{args:?}"
    );
    let args = link_args(&p, &g, "app");
    assert_eq!(
        only(&args, &["-Xlinker", "-s", "-x"]),
        ["-Xlinker", "-x"],
        "{args:?}"
    );

    let text = explain_config(&p, "app").unwrap();
    for line in [
        r#"["-isystem", "/a"]       bin.app (remove.flags)"#,
        r#"["-Xlinker", "-s"]       bin.app (remove.link_flags)"#,
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
}

#[test]
fn a_workspace_sequence_no_target_has_warns_with_the_array() {
    let manifest = format!(
        "{HEAD}remove.flags = [[\"-isystem\", \"/a\"]]\n\
[bin.app]\nsources = [\"main.c\"]\nflags = [\"-isystem\", \"/b\"]\n"
    );
    let (_f, p, _g) = project(&manifest, &["main.c"]);
    let warnings: Vec<&str> = p
        .diagnostics
        .items
        .iter()
        .map(|(_, m)| m.as_str())
        .collect();
    let expected = r#"remove.flags value `["-isystem", "/a"]` is not present in any target"#;
    assert!(
        warnings.iter().any(|w| w.contains(expected)),
        "{warnings:?}"
    );
    let text = explain_config(&p, "app").unwrap();
    assert!(!text.contains("removed:"), "{text}");
}

#[test]
fn a_bad_sequence_is_reported_at_its_line() {
    let f = Fixture::new(&format!(
        "{HEAD}[bin.app]\nsources = [\"main.c\"]\nremove.defines = [[\"A\"]]\n"
    ));
    f.touch("main.c");
    let e = f.error();
    assert!(
        e.contains(":7") && e.contains("`remove.defines`") && e.contains(r#"`["A"]`"#),
        "{e}"
    );

    let f = Fixture::new(&format!(
        "{HEAD}[bin.app]\nsources = [\"main.c\"]\nremove.flags = [[\"-isystem\", \"a b\"]]\n"
    ));
    f.touch("main.c");
    let e = f.error();
    assert!(e.contains("`a b` contains whitespace"), "{e}");
}
