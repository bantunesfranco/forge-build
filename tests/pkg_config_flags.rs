//! A flag whose value is a token of its own, as `pkg-config` answers it, stays
//! with that value all the way into the compile and link commands of a consumer.
//! `pkg-config` is a fake, so no tool of the host is needed.
mod common;

use common::{Fixture, VersionStub};
use forge_build::{
    build::command_for,
    deps::{
        cache::DepCache,
        system::{Env, Host, prepare_system_with},
    },
    graph::{Graph, TaskKind},
    project::Project,
};

#[test]
fn a_flag_and_its_value_reach_the_commands_together() {
    let f = Fixture::new(concat!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
        "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"sdk\"]\n",
        "[dependency.sdk]\nkind = \"system\"\nfind = \"sdk\"\n",
    ));
    f.touch("main.c");
    let mut project = Project::load_unprepared(&f.manifest(), &f.invocation(), &VersionStub)
        .unwrap_or_else(|e| panic!("{e}"));
    let unit = project
        .configured
        .units
        .iter()
        .position(|u| u.name == "sdk")
        .unwrap();

    let run = |_: &str, args: &[String], _: &Env, _: &mut String| {
        Ok(if args.iter().any(|a| a == "--cflags") {
            concat!(
                "-include config.h -x c --sysroot /sdk -arch arm64 ",
                "-Xlinker --no-undefined\n"
            )
            .to_string()
        } else {
            String::new()
        })
    };
    let host = Host {
        run: &run,
        var: &|_| None,
        program: &|_| None,
    };
    let mut cache = DepCache::unused();
    prepare_system_with(&mut project, unit, &host, &mut cache).unwrap();
    project.rebuild_targets().unwrap();

    let graph = Graph::from_project(&project).unwrap();
    let args = |kind| {
        let task = graph.tasks.iter().find(|t| t.kind == kind).unwrap();
        command_for(task, &project).args
    };
    let has = |args: &[String], wanted: &[&str]| args.windows(wanted.len()).any(|w| w == wanted);

    let compile = args(TaskKind::Compile);
    for pair in [
        ["-include", "config.h"],
        ["-x", "c"],
        ["--sysroot", "/sdk"],
        ["-arch", "arm64"],
    ] {
        assert!(has(&compile, &pair), "{pair:?}: {compile:?}");
    }
    assert!(!compile.iter().any(|a| a == "-Xlinker"), "{compile:?}");

    let link = args(TaskKind::Link);
    for pair in [["-arch", "arm64"], ["-Xlinker", "--no-undefined"]] {
        assert!(has(&link, &pair), "{pair:?}: {link:?}");
    }
    for stray in ["config.h", "c", "/sdk"] {
        assert!(!link.iter().any(|a| a == stray), "{stray}: {link:?}");
    }
}
