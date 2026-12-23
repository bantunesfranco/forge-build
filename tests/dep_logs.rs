//! What the dependency steps put in the run log: the system package probes,
//! with a fake in place of `pkg-config` and CMake so no tool is needed. (The
//! CMake steps are in `cmake_deps.rs`, which needs a real CMake.)
mod common;

use std::{fs, path::Path, sync::Arc};

use common::{Fixture, VersionStub};
use forge_build::{
    config::ConfigError,
    configure::model::Invocation,
    deps::{
        Prepared,
        cache::DepCache,
        system::{Env, Host, prepare_system_with},
    },
    project::Project,
    run_log::{RunHeader, RunLog},
};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
    "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"zlib\"]\n",
    "[dependency.zlib]\nkind = \"system\"\nfind = \"zlib\"\n",
);

struct Setup {
    f: Fixture,
    _logs: tempfile::TempDir,
    log: Arc<RunLog>,
}

impl Setup {
    /// A project whose log is attached to a temporary build directory.
    fn new() -> Setup {
        let f = Fixture::new(MANIFEST);
        f.touch("main.c");
        let logs = tempfile::tempdir().unwrap();
        let log = Arc::new(RunLog::start(
            logs.path(),
            RunHeader::new("forge build", "debug", "x86_64-linux"),
        ));
        Setup {
            f,
            _logs: logs,
            log,
        }
    }

    /// Loaded without probing: the test runs the probe itself.
    fn project(&self) -> Project {
        let inv = Invocation {
            log: Some(self.log.clone()),
            ..self.f.invocation()
        };
        Project::load_unprepared(&self.f.manifest(), &inv, &VersionStub).unwrap()
    }

    fn dir(&self) -> &Path {
        self.log.dir().unwrap()
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.dir().join(rel))
            .unwrap()
            .replace("\r\n", "\n")
    }
}

/// The probe of `unit` with `run` for the tools, and no cache.
fn probe(
    project: &mut Project,
    unit: usize,
    run: forge_build::deps::system::LoggedRunner,
) -> Result<Prepared, ConfigError> {
    let host = Host {
        run,
        var: &|_| None,
        program: &|_| None,
    };
    prepare_system_with(project, unit, &host, &mut DepCache::unused())
}

fn zlib(project: &Project) -> usize {
    project
        .configured
        .units
        .iter()
        .position(|u| u.name == "zlib")
        .unwrap()
}

#[test]
fn a_probe_logs_every_command_with_what_it_printed() {
    let s = Setup::new();
    let mut project = s.project();
    let unit = zlib(&project);
    let run = |program: &str, args: &[String], _: &Env, out: &mut String| {
        assert_eq!(program, "pkg-config");
        if args.iter().any(|a| a == "--cflags") {
            out.push_str("-I/z/include -L/z/lib -lz\n");
            out.push_str("pkg-config: a warning\n");
            Ok("-I/z/include -L/z/lib -lz\n".to_string())
        } else {
            Ok(String::new())
        }
    };
    probe(&mut project, unit, &run).unwrap();

    assert_eq!(
        s.read("deps/zlib-probe.log"),
        concat!(
            "$ pkg-config --exists zlib\n",
            "$ pkg-config --cflags --libs zlib\n",
            "-I/z/include -L/z/lib -lz\n",
            "pkg-config: a warning\n",
            // The `.pc` file that keeps a cached result valid.
            "$ pkg-config --variable=pcfiledir zlib\n",
        )
    );
    let build = s.read("build.log");
    let line = build
        .lines()
        .find(|l| l.starts_with("== probe zlib ("))
        .unwrap_or_else(|| panic!("{build}"));
    assert!(line.ends_with("s, ok) -> deps/zlib-probe.log"), "{line}");
    // Two decimals of seconds.
    let secs = line.split('(').nth(1).unwrap().split("s,").next().unwrap();
    assert_eq!(secs.split('.').nth(1).unwrap().len(), 2, "{line}");

    let rows: Vec<Vec<String>> = s
        .read("timings.tsv")
        .lines()
        .skip(1)
        .map(|l| l.split('\t').map(String::from).collect())
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][2..], ["probe", "zlib", "ok"]);
    rows[0][0].parse::<u64>().unwrap();
    rows[0][1].parse::<u64>().unwrap();
    assert_eq!(s.log.failed_step_log(), None);
}

#[test]
fn a_failed_probe_logs_the_fallback_too_and_keeps_its_error() {
    let s = Setup::new();
    let mut project = s.project();
    let unit = zlib(&project);
    let run = |program: &str, _: &[String], _: &Env, out: &mut String| {
        if program == "pkg-config" {
            out.push_str("Package zlib was not found\nexit status: 1\n");
            Err("`pkg-config --exists zlib` failed: not found".to_string())
        } else {
            out.push_str("zlib not found\n");
            Ok("zlib not found\n".to_string())
        }
    };
    let error = probe(&mut project, unit, &run).unwrap_err().to_string();
    // Today's message, untouched.
    assert!(
        error.contains(
            "cannot find system package `zlib`: pkg-config: \
             `pkg-config --exists zlib` failed: not found; cmake: `zlib` not found"
        ),
        "{error}"
    );

    let log = s.read("deps/zlib-probe.log");
    let commands: Vec<&str> = log.lines().filter(|l| l.starts_with("$ ")).collect();
    assert_eq!(commands.len(), 3, "{log}");
    assert_eq!(commands[0], "$ pkg-config --exists zlib");
    assert!(commands[1].starts_with("$ cmake --find-package"), "{log}");
    assert!(commands[1].ends_with("-DMODE=COMPILE"), "{log}");
    assert!(commands[2].ends_with("-DMODE=LINK"), "{log}");
    assert!(log.contains("Package zlib was not found"), "{log}");

    let build = s.read("build.log");
    assert!(
        build.contains("s, FAILED) -> deps/zlib-probe.log"),
        "{build}"
    );
    assert!(s.read("timings.tsv").contains("\tprobe\tzlib\tfailed\n"));
    // The closing note will name this log.
    assert_eq!(
        s.log.failed_step_log(),
        Some(s.dir().join("deps").join("zlib-probe.log"))
    );
}

#[test]
fn a_probe_before_the_log_is_attached_is_written_when_it_is() {
    let f = Fixture::new(MANIFEST);
    f.touch("main.c");
    let log = Arc::new(RunLog::pending());
    let inv = Invocation {
        log: Some(log.clone()),
        ..f.invocation()
    };
    let mut project = Project::load_unprepared(&f.manifest(), &inv, &VersionStub).unwrap();
    let unit = zlib(&project);
    let run = |_: &str, _: &[String], _: &Env, out: &mut String| {
        out.push_str("-lz\n");
        Ok("-lz\n".to_string())
    };
    probe(&mut project, unit, &run).unwrap();
    assert!(log.dir().is_none());

    let logs = tempfile::tempdir().unwrap();
    log.attach(
        logs.path(),
        RunHeader::new("forge build", "debug", "x86_64-linux"),
    );
    let dir = log.dir().unwrap();
    assert!(
        fs::read_to_string(dir.join("deps").join("zlib-probe.log"))
            .unwrap()
            .contains("-lz")
    );
    let build = fs::read_to_string(dir.join("build.log")).unwrap();
    assert!(build.contains("== probe zlib ("), "{build}");
}

#[test]
fn a_project_without_a_log_probes_as_before() {
    let f = Fixture::new(MANIFEST);
    f.touch("main.c");
    let mut project =
        Project::load_unprepared(&f.manifest(), &f.invocation(), &VersionStub).unwrap();
    let unit = zlib(&project);
    let run = |_: &str, _: &[String], _: &Env, _: &mut String| Ok("-lz\n".to_string());
    let prepared = probe(&mut project, unit, &run).unwrap();
    assert_eq!(prepared.libs, ["z"]);
    assert!(project.log.dir().is_none());
}
