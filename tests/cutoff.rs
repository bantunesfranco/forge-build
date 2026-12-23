//! Early cutoff: an archive or link planned only because an upstream task was
//! rebuilt is skipped when the rebuilt files came out byte-identical.
//!
//! The build runs against a fake toolchain. A fake compile writes bytes the
//! test chose (so "the compiler produced the same object" is something the
//! test controls), and the fake archiver and linker write the concatenation of
//! their inputs, so their output really depends on what they were given.
mod common;

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

use common::{Fixture, VersionStub};
use forge_build::{
    build::{BuildOptions, build},
    executor::{CommandSpec, Executor, Outcome},
    graph::Graph,
};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
    "[lib.util]\nsources = [\"util.c\"]\n",
    "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"util\"]\n",
);

const UTIL_V1: &str = "int util(void) { return 1; }\n";
const UTIL_COMMENT: &str = "int util(void) { return 1; } // a comment\n";

/// Runs no process. Records what it was asked to do, as `compile util.c`,
/// `archive <output>` and `link <output>`.
struct Fake {
    log: Mutex<Vec<String>>,
    /// What a compile of a source writes; `object of <source>` by default.
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
}

impl Fake {
    fn new() -> Self {
        Fake {
            log: Mutex::new(vec![]),
            objects: Mutex::new(BTreeMap::new()),
        }
    }

    /// Makes the next compiles of `source` write `bytes`.
    fn compile_to(&self, source: &str, bytes: &str) {
        self.objects
            .lock()
            .unwrap()
            .insert(source.to_string(), bytes.as_bytes().to_vec());
    }

    /// The commands run since the last call, sorted.
    fn take(&self) -> Vec<String> {
        let mut v = std::mem::take(&mut *self.log.lock().unwrap());
        v.sort();
        v
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let i = args.iter().position(|a| a == flag).unwrap();
    &args[i + 1]
}

fn concat_inputs(cwd: &Path, inputs: &[String]) -> Vec<u8> {
    inputs
        .iter()
        .flat_map(|i| fs::read(cwd.join(i)).unwrap())
        .collect()
}

impl Executor for Fake {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let ok = |stdout: &str| {
            Ok(Outcome {
                code: Some(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
            })
        };
        let args = &spec.args;
        if args.iter().any(|a| a == "--version") {
            return ok("clang version 17.0.0\n");
        }
        let (entry, out, bytes) = if args[0] == "crs" {
            // ar crs <archive> <objects...>
            let inputs = &args[2..];
            (
                format!("archive {}", args[1]),
                args[1].clone(),
                concat_inputs(&spec.cwd, inputs),
            )
        } else if args.iter().any(|a| a == "-c") {
            let source = arg_after(args, "-c");
            let out = arg_after(args, "-o");
            let depfile = arg_after(args, "-MF");
            fs::write(spec.cwd.join(depfile), format!("{out}: {source}\n")).unwrap();
            let bytes = self
                .objects
                .lock()
                .unwrap()
                .get(source)
                .cloned()
                .unwrap_or_else(|| format!("object of {source}").into_bytes());
            (format!("compile {source}"), out.to_string(), bytes)
        } else {
            // link: the inputs come first, then flags, then `-o <output>`
            let inputs: Vec<String> = args
                .iter()
                .take_while(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            let out = arg_after(args, "-o");
            (
                format!("link {out}"),
                out.to_string(),
                concat_inputs(&spec.cwd, &inputs),
            )
        };
        fs::write(spec.cwd.join(out), bytes).unwrap();
        self.log.lock().unwrap().push(entry);
        ok("")
    }
}

struct Project {
    f: Fixture,
    exec: Fake,
}

impl Project {
    fn new() -> Self {
        let f = Fixture::new(MANIFEST);
        f.write("util.c", UTIL_V1);
        f.write("main.c", "int main(void) { return 0; }\n");
        Project {
            f,
            exec: Fake::new(),
        }
    }

    fn build(&self, verbose: bool) {
        let project = self
            .f
            .load_with(&self.f.invocation(), &VersionStub)
            .unwrap();
        let graph = Graph::from_project(&project).unwrap();
        let opts = BuildOptions {
            jobs: 1,
            verbose,
            ..BuildOptions::default()
        };
        build(&project, &graph, &self.exec, opts).unwrap();
    }

    /// Builds and returns the commands that ran.
    fn run(&self) -> Vec<String> {
        self.build(false);
        self.exec.take()
    }

    fn archive(&self) -> PathBuf {
        self.f.root.join("build/debug/lib/libutil.a")
    }
}

fn compile_util() -> &'static str {
    "compile util.c"
}

#[test]
fn an_identical_recompile_skips_the_archive_and_the_link() {
    let p = Project::new();
    assert_eq!(p.run().len(), 4, "first build runs everything");

    p.f.write("util.c", UTIL_COMMENT);
    assert_eq!(p.run(), [compile_util()]);

    // and the build is now clean
    assert!(p.run().is_empty());
}

#[test]
fn changed_bytes_run_the_archive_and_the_link() {
    let p = Project::new();
    assert_eq!(p.run().len(), 4);

    p.exec.compile_to("util.c", "a different object");
    p.f.write("util.c", "int util(void) { return 2; }\n");
    let ran = p.run();
    assert_eq!(ran.len(), 3, "{ran:?}");
    assert_eq!(ran[0], "archive build/debug/lib/libutil.a");
    assert_eq!(ran[1], compile_util());
    assert!(ran[2].starts_with("link "), "{ran:?}");
    assert_eq!(
        fs::read(p.archive()).unwrap(),
        b"a different object",
        "the archive holds the new object"
    );

    assert!(p.run().is_empty());
}

#[test]
fn edit_then_revert_skips_both_times() {
    let p = Project::new();
    assert_eq!(p.run().len(), 4);
    let archive_before = fs::read(p.archive()).unwrap();

    p.f.write("util.c", UTIL_COMMENT);
    assert_eq!(p.run(), [compile_util()]);

    // back to the original source: recompiled, still the same object
    p.f.write("util.c", UTIL_V1);
    assert_eq!(p.run(), [compile_util()]);
    assert_eq!(fs::read(p.archive()).unwrap(), archive_before);

    assert!(p.run().is_empty());
}

#[test]
fn a_skipped_archive_is_still_on_disk() {
    let p = Project::new();
    p.run();
    let archive = p.archive();
    let link = p.f.root.join("build/debug/bin/app");
    let (archive_before, link_before) = (fs::read(&archive).unwrap(), fs::read(&link).unwrap());

    p.f.write("util.c", UTIL_COMMENT);
    assert_eq!(p.run(), [compile_util()]);

    // the archive was not deleted (`ar` would have to rebuild it) or rewritten
    assert_eq!(fs::read(&archive).unwrap(), archive_before);
    assert_eq!(fs::read(&link).unwrap(), link_before);
}

/// The scenario for the `--verbose` tests: a build, then an identical
/// recompile of `util.c`. It prints to this process's stdout, which a test
/// cannot capture, so the tests below run it in a child process.
#[test]
fn scenario_for_the_verbose_tests() {
    let Ok(mode) = std::env::var("FORGE_CUTOFF_SCENARIO") else {
        return; // a normal test run: nothing to do
    };
    let p = Project::new();
    p.build(false);
    p.f.write("util.c", UTIL_COMMENT);
    p.build(mode == "verbose");
}

fn scenario_output(mode: &str) -> String {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "scenario_for_the_verbose_tests", "--nocapture"])
        .env("FORGE_CUTOFF_SCENARIO", mode)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn verbose_names_each_skipped_task() {
    let stdout = scenario_output("verbose");
    let skipped: Vec<&str> = stdout
        .lines()
        .filter(|l| l.starts_with("Skipping "))
        .collect();
    assert_eq!(skipped.len(), 2, "{stdout}");
    for line in &skipped {
        assert!(line.ends_with(" (rebuilt inputs are unchanged)"), "{line}");
    }
    assert!(skipped[0].contains("libutil.a"), "{skipped:?}");
    assert!(skipped[1].contains("app"), "{skipped:?}");
    // only the first build archives and links; the skipped ones get no
    // progress line
    let count = |word: &str| stdout.lines().filter(|l| l.starts_with(word)).count();
    assert_eq!(count("Archiving"), 1, "{stdout}");
    assert_eq!(count("Linking"), 1, "{stdout}");
}

#[test]
fn skipping_is_silent_without_verbose() {
    let stdout = scenario_output("quiet");
    assert!(!stdout.contains("Skipping"), "{stdout}");
}
