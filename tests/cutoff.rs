//! Early cutoff: an archive or link planned only because an upstream task was
//! rebuilt is skipped when the rebuilt files came out byte-identical.
//!
//! The build runs against a fake toolchain. A fake compile writes bytes the
//! test chose (so "the compiler produced the same object" is something the
//! test controls), and the fake archiver and linker write the concatenation of
//! their inputs, so their output really depends on what they were given.
mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, SystemTime},
};

use common::{Fixture, VersionStub};
use forge_build::{
    build::{BuildError, BuildOptions, build},
    executor::{CommandSpec, Executor, Outcome, path_arg},
    graph::{Graph, TaskKind},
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
    /// Sources whose compile fails (it is still logged).
    failing: Mutex<BTreeSet<String>>,
}

impl Fake {
    fn new() -> Self {
        Fake {
            log: Mutex::new(vec![]),
            objects: Mutex::new(BTreeMap::new()),
            failing: Mutex::new(BTreeSet::new()),
        }
    }

    /// Goes back to the default bytes for `source`.
    fn compile_to_default(&self, source: &str) {
        self.objects.lock().unwrap().remove(source);
    }

    /// Makes compiles of `source` fail, or succeed again.
    fn set_failing(&self, source: &str, failing: bool) {
        let mut set = self.failing.lock().unwrap();
        if failing {
            set.insert(source.to_string());
        } else {
            set.remove(source);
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
            if self.failing.lock().unwrap().contains(source) {
                self.log.lock().unwrap().push(format!("compile {source}"));
                return Ok(Outcome {
                    signal: None,
                    code: Some(1),
                    stdout: String::new(),
                    stderr: format!("{source}: error: fake syntax error\n"),
                });
            }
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
        self.try_build(verbose).unwrap();
    }

    fn try_build(&self, verbose: bool) -> Result<(), BuildError> {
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
        build(&project, &graph, &self.exec, opts)
    }

    /// Builds and returns the commands that ran.
    fn run(&self) -> Vec<String> {
        self.build(false);
        self.exec.take()
    }

    /// The project-relative primary output of the one task of `kind`, as the
    /// graph plans it (so `.exe` and the path separator follow the platform).
    fn output_of(&self, kind: TaskKind) -> PathBuf {
        let project = self
            .f
            .load_with(&self.f.invocation(), &VersionStub)
            .unwrap();
        let graph = Graph::from_project(&project).unwrap();
        let mut outputs = graph
            .tasks
            .iter()
            .filter(|t| t.kind == kind)
            .map(|t| t.outputs[0].clone());
        let out = outputs.next().expect("the graph has such a task");
        assert!(outputs.next().is_none(), "only one such task");
        out
    }

    fn archive(&self) -> PathBuf {
        self.f.root.join(self.output_of(TaskKind::Archive))
    }

    fn link(&self) -> PathBuf {
        self.f.root.join(self.output_of(TaskKind::Link))
    }

    /// The log entry the fake executor writes for the archive.
    fn archive_entry(&self) -> String {
        format!("archive {}", path_arg(&self.output_of(TaskKind::Archive)))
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
    assert_eq!(ran[0], p.archive_entry());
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
fn a_comment_edit_and_its_revert_each_skip_the_archive_and_the_link() {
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

/// The case early cutoff exists for. A build changes `util.o` but fails on
/// `main.c` before the archive runs, so the archive and the link keep their
/// old records and files. Reverting `util.c` brings the old object back, and
/// the archive's record matches it again: nothing downstream has to run.
#[test]
fn reverting_after_a_failed_build_skips_the_archive_and_the_link() {
    let p = Project::new();
    assert_eq!(p.run().len(), 4);
    let archive = p.archive();
    let link = p.link();
    let (archive_before, link_before) = (fs::read(&archive).unwrap(), fs::read(&link).unwrap());

    // util.o changes and main.c breaks in the same build (one job, and util
    // compiles first, so the archive never gets to run)
    p.exec.compile_to("util.c", "a different object");
    p.f.write("util.c", "int util(void) { return 2; }\n");
    p.exec.set_failing("main.c", true);
    p.f.write("main.c", "this does not compile\n");
    assert!(p.try_build(false).is_err());
    assert_eq!(
        p.exec.take(),
        ["compile main.c", "compile util.c"],
        "util.c compiled, then main.c failed; no archive or link"
    );
    assert_eq!(fs::read(&archive).unwrap(), archive_before);

    // revert util.c and fix main.c; both objects come out as they were first
    p.exec.compile_to_default("util.c");
    p.f.write("util.c", UTIL_V1);
    p.exec.set_failing("main.c", false);
    p.f.write("main.c", "int main(void) { return 0; } // fixed\n");
    assert_eq!(p.run(), ["compile main.c", "compile util.c"]);
    assert_eq!(fs::read(&archive).unwrap(), archive_before);
    assert_eq!(fs::read(&link).unwrap(), link_before);

    assert!(p.run().is_empty());
}

#[test]
fn a_skipped_archive_is_still_on_disk() {
    let p = Project::new();
    p.run();
    let archive = p.archive();
    let link = p.link();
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

/// Lists `util.h` among the headers `util.c` reads. With `writes`, it also
/// rewrites it as `util.c` compiles, as an editor saving would, right after the
/// launch and after the compiler has read the header.
struct Saving<'a> {
    fake: &'a Fake,
    writes: bool,
}

impl Executor for Saving<'_> {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let compile = spec.args.iter().any(|a| a == "-c");
        if !compile || arg_after(&spec.args, "-c") != "util.c" {
            return self.fake.run(spec);
        }
        if self.writes {
            fs::write(spec.cwd.join("util.h"), "#define UTIL 2\n").unwrap();
        }
        let outcome = self.fake.run(spec)?;
        let out = arg_after(&spec.args, "-o");
        let depfile = spec.cwd.join(arg_after(&spec.args, "-MF"));
        fs::write(depfile, format!("{out}: util.c util.h\n")).unwrap();
        Ok(outcome)
    }
}

/// A file's time is read from a clock that can lag the precise one, so a write
/// in the tick of the launch can carry the launch's own time, or look earlier
/// than a precise launch time.
#[test]
fn a_header_written_as_its_compile_starts_is_compiled_again() {
    let p = Project::new();
    p.f.write("util.h", "#define UTIL 1\n");
    let project = p.f.load_with(&p.f.invocation(), &VersionStub).unwrap();
    let graph = Graph::from_project(&project).unwrap();
    let run = |writes| {
        let saving = Saving {
            fake: &p.exec,
            writes,
        };
        build(&project, &graph, &saving, common::jobs(1)).unwrap();
        p.exec.take()
    };
    for _ in 0..5 {
        let ran = run(true);
        assert!(ran.iter().any(|r| r == compile_util()), "{ran:?}");
    }
    // the last write is now well before any later launch
    fs::File::options()
        .write(true)
        .open(p.f.root.join("util.h"))
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    assert!(run(false).iter().any(|r| r == compile_util()));
    // a header that is not touched is trusted
    assert!(!run(false).iter().any(|r| r == compile_util()));
}

/// A script or an editor saves and builds at once, within one tick of the
/// clock that files are stamped by.
#[test]
fn a_source_written_just_before_the_build_is_recorded() {
    let p = Project::new();
    p.run();
    for i in 0..10 {
        // not `Fixture::write`, which waits
        fs::write(p.f.root.join("util.c"), format!("{UTIL_V1}// {i}\n")).unwrap();
        assert_eq!(p.run(), [compile_util()], "{i}");
        assert!(p.run().is_empty(), "{i}: compiled again");
    }
}
