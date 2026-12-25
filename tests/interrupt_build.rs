//! Ctrl-C during a build (`docs/superpowers/specs/2026-12-25-ctrl-c-design.md`).
//! The fake toolchain sets an injected flag from the task it is told to, so no
//! signal is raised.
mod common;

#[cfg(unix)]
use std::cell::OnceCell;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use common::{Fixture, VersionStub, exe};
use forge_build::{
    build::{BuildError, BuildOptions, build_logged, db_path},
    config::ConfigError,
    configure::model::Invocation,
    database::Database,
    deps::{Phase, prepare_all},
    executor::{CommandSpec, Executor, Outcome},
    graph::{Graph, TaskKind},
    interrupt::{Interrupt, STATUS_CONTROL_C_EXIT},
    project::Project,
    run_log::{RunHeader, RunLog},
};

/// How long a test waits for another thread before it gives up.
const PATIENCE: Duration = Duration::from_secs(20);

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
    "[bin.app]\nsources = [\"a.c\", \"b.c\", \"c.c\"]\n",
);

/// What a compile prints and how it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Ok,
    Exit,
    Killed,
    CannotRun,
}

/// Runs no process. Compiles and links write their outputs, unless told to
/// end otherwise.
#[derive(Default)]
struct Fake {
    /// The compile of this source sets the flag, then ends this way.
    press: Option<(&'static str, Interrupt, End)>,
    /// The compile of this source fails on its own.
    broken: Option<&'static str>,
    /// The compile of this source ends with this code and signal, and no one
    /// has set the flag.
    dies: Option<(&'static str, Option<i32>, Option<i32>)>,
    /// Before pressing, waits until this file says a task has failed.
    wait_for_failure_in: Option<PathBuf>,
    /// The sources compiled, in launch order.
    compiled: Mutex<Vec<String>>,
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let i = args.iter().position(|a| a == flag).unwrap();
    &args[i + 1]
}

fn outcome(code: Option<i32>, stderr: &str) -> io::Result<Outcome> {
    Ok(Outcome {
        signal: None,
        code,
        stdout: String::new(),
        stderr: stderr.to_string(),
    })
}

impl Executor for Fake {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let args = &spec.args;
        if args.iter().any(|a| a == "--version") {
            return VersionStub.run(spec);
        }
        if !args.iter().any(|a| a == "-c") {
            fs::write(spec.cwd.join(arg_after(args, "-o")), "program").unwrap();
            return outcome(Some(0), "");
        }
        let source = arg_after(args, "-c");
        self.compiled.lock().unwrap().push(source.to_string());
        if self.broken == Some(source) {
            return outcome(Some(1), &format!("{source}: error: broken\n"));
        }
        if let Some((at, code, signal)) = self.dies
            && at == source
        {
            return Ok(Outcome {
                signal,
                ..outcome(code, &format!("{source}: error: died\n"))?
            });
        }
        let mut end = End::Ok;
        if let Some((at, interrupt, how)) = &self.press
            && *at == source
        {
            if let Some(log) = &self.wait_for_failure_in {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !fs::read_to_string(log).is_ok_and(|t| t.contains("FAILED (exit 1)")) {
                    assert!(Instant::now() < deadline, "the other compile never failed");
                    thread::sleep(Duration::from_millis(5));
                }
            }
            interrupt.set();
            end = *how;
        }
        match end {
            End::Ok => {}
            End::Exit => return outcome(Some(1), &format!("{source}: error: stopped\n")),
            End::Killed => return outcome(None, &format!("{source}: error: stopped\n")),
            End::CannotRun => return Err(io::Error::other("stopped before it started")),
        }
        let out = arg_after(args, "-o");
        fs::write(
            spec.cwd.join(arg_after(args, "-MF")),
            format!("{out}: {source}\n"),
        )
        .unwrap();
        fs::write(spec.cwd.join(out), format!("object of {source}")).unwrap();
        outcome(Some(0), &format!("{source}: warning: finished\n"))
    }
}

struct Setup {
    f: Fixture,
    logs: tempfile::TempDir,
}

impl Setup {
    fn new() -> Setup {
        let f = Fixture::new(MANIFEST);
        for source in ["a.c", "b.c", "c.c"] {
            f.touch(source);
        }
        Setup {
            f,
            logs: tempfile::tempdir().unwrap(),
        }
    }

    fn project(&self) -> Project {
        self.f
            .load_with(&self.f.invocation(), &VersionStub)
            .unwrap()
    }

    /// The sources in the order their compiles are launched.
    fn order(&self) -> [&'static str; 3] {
        let graph = Graph::from_project(&self.project()).unwrap();
        let sources: Vec<&str> = graph
            .order()
            .iter()
            .filter(|&&id| graph.tasks[id].kind == TaskKind::Compile)
            .map(|&id| {
                let source = &graph.tasks[id].inputs[0];
                ["a.c", "b.c", "c.c"]
                    .into_iter()
                    .find(|s| source == std::path::Path::new(s))
                    .unwrap()
            })
            .collect();
        sources.try_into().unwrap()
    }

    fn log(&self) -> RunLog {
        RunLog::start(
            self.logs.path(),
            RunHeader::new("forge build", "debug", "x86_64-linux"),
        )
    }

    fn build_with(
        &self,
        exec: &(dyn Executor + Sync),
        jobs: usize,
        log: &RunLog,
        interrupt: &Interrupt,
    ) -> Result<(), BuildError> {
        let project = self.project();
        let graph = Graph::from_project(&project).unwrap();
        let opts = BuildOptions {
            jobs,
            ..BuildOptions::default()
        };
        build_logged(&project, &graph, exec, opts, log, interrupt)
    }

    fn build(&self, exec: &Fake, interrupt: &Interrupt) -> Result<(), BuildError> {
        self.build_with(exec, 1, &RunLog::disabled(), interrupt)
    }

    /// The file names of the outputs `forge.db` has a record of.
    fn recorded(&self) -> BTreeSet<String> {
        recorded_in(&db_path(&self.project()))
    }
}

fn recorded_in(db: &Path) -> BTreeSet<String> {
    Database::load_or_empty(db)
        .tasks
        .keys()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect()
}

fn pressing(at: &'static str, interrupt: &Interrupt, end: End) -> Fake {
    Fake {
        press: Some((at, interrupt.clone(), end)),
        ..Fake::default()
    }
}

/// `(kept, not_run, failed)` of an interrupted build.
fn interrupted(result: Result<(), BuildError>) -> (usize, usize, usize) {
    match result {
        Err(BuildError::Interrupted {
            kept,
            not_run,
            failed,
        }) => (kept, not_run, failed),
        other => panic!("expected an interrupted build, got {other:?}"),
    }
}

/// The names of the compiles of `sources`, as `forge.db` has them.
fn objects(sources: &[&str]) -> BTreeSet<String> {
    sources.iter().map(|s| format!("{s}.o")).collect()
}

#[test]
fn a_task_that_succeeds_after_the_interrupt_is_recorded_and_nothing_else_starts() {
    let s = Setup::new();
    let [first, second, third] = s.order();
    let interrupt = Interrupt::new();
    let exec = pressing(second, &interrupt, End::Ok);
    let result = s.build(&exec, &interrupt);
    assert_eq!(interrupted(result), (2, 2, 0));
    assert_eq!(*exec.compiled.lock().unwrap(), [first, second]);
    assert_eq!(s.recorded(), objects(&[first, second]));

    // The next build does only what was left.
    let exec = Fake::default();
    s.build(&exec, &Interrupt::new()).unwrap();
    assert_eq!(*exec.compiled.lock().unwrap(), [third]);
}

#[test]
fn a_task_that_fails_after_the_interrupt_is_neither_recorded_nor_a_failure() {
    for end in [End::Exit, End::Killed, End::CannotRun] {
        let s = Setup::new();
        let [first, second, _] = s.order();
        let interrupt = Interrupt::new();
        let exec = pressing(second, &interrupt, end);
        let log = s.log();
        let result = s.build_with(&exec, 1, &log, &interrupt);
        assert_eq!(interrupted(result), (1, 3, 0));
        assert_eq!(*exec.compiled.lock().unwrap(), [first, second]);
        assert_eq!(s.recorded(), objects(&[first]));

        let dir = log.dir().unwrap();
        let build = fs::read_to_string(dir.join("build.log")).unwrap();
        assert!(build.contains("s, interrupted)\n"), "{build}");
        assert!(!build.contains("FAILED"), "{build}");
        let timings = fs::read_to_string(dir.join("timings.tsv")).unwrap();
        let rows: Vec<&str> = timings.lines().skip(1).collect();
        assert_eq!(rows.len(), 2, "{timings}");
        assert!(rows[0].ends_with("\tok") && rows[1].ends_with("\tinterrupted"));
    }
}

#[test]
fn nothing_starts_once_interrupted() {
    let s = Setup::new();
    let interrupt = Interrupt::new();
    interrupt.set();
    let exec = Fake::default();
    assert_eq!(interrupted(s.build(&exec, &interrupt)), (0, 4, 0));
    assert!(exec.compiled.lock().unwrap().is_empty());

    // Also when there is nothing to do.
    s.build(&exec, &Interrupt::new()).unwrap();
    assert_eq!(interrupted(s.build(&exec, &interrupt)), (0, 0, 0));
}

/// [`Fake`], but the compile of `source` says that it runs, then waits to be
/// released, like one that does not stop when asked.
struct Held {
    fake: Fake,
    source: &'static str,
    started: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Executor for Held {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let held = |a: &[String]| a[0] == "-c" && a[1] == self.source;
        if spec.args.windows(2).any(held) {
            self.started.send(()).unwrap();
            // longer than the test looks for, so that nothing is saved just
            // because this gave up
            let told = self.release.lock().unwrap().recv_timeout(PATIENCE * 3);
            told.expect("never released");
        }
        self.fake.run(spec)
    }
}

/// Whoever asks forge to stop may kill it before the running tasks have ended:
/// what had finished is on disk before then, and no record stands for what is
/// still running.
#[test]
fn what_had_finished_is_saved_at_the_interrupt_while_a_task_still_runs() {
    // with nothing recorded before, and with a record of everything, of which
    // the ones of the three compiles are then out of date
    for built_before in [false, true] {
        let s = Setup::new();
        let [first, second, third] = s.order();
        let mut kept = objects(&[first, second]);
        if built_before {
            s.build(&Fake::default(), &Interrupt::new()).unwrap();
            for source in [first, second, third] {
                s.f.write(source, "// changed\n");
            }
            // not running, and not yet rebuilt: its record stays
            kept.insert(exe("app"));
        }
        let db = db_path(&s.project());
        let interrupt = Interrupt::new();
        let (started, has_started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let exec = Held {
            fake: Fake::default(),
            source: third,
            started,
            release: Mutex::new(released),
        };
        let (while_running, result) = thread::scope(|scope| {
            let build = scope.spawn(|| s.build_with(&exec, 1, &RunLog::disabled(), &interrupt));
            has_started.recv_timeout(PATIENCE).expect("never started");
            interrupt.set();
            let give_up = Instant::now() + PATIENCE;
            let mut on_disk = recorded_in(&db);
            while on_disk != kept && Instant::now() < give_up {
                thread::sleep(Duration::from_millis(5));
                on_disk = recorded_in(&db);
            }
            release.send(()).unwrap();
            (on_disk, build.join().unwrap())
        });
        assert_eq!(while_running, kept, "built before: {built_before}");
        // and at the end, as ever
        assert_eq!(interrupted(result), (3, 1, 0));
        kept.extend(objects(&[third]));
        assert_eq!(s.recorded(), kept, "built before: {built_before}");
    }
}

#[cfg(unix)]
fn make_fifo(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a C string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    common::settle();
}

/// Opens a FIFO to write, which returns once forge has opened it to read; forge
/// then waits in that read until this handle is dropped.
#[cfg(unix)]
fn once_read(path: &std::path::Path) -> fs::File {
    fs::OpenOptions::new().write(true).open(path).unwrap()
}

/// Sends when the thread that holds it ends.
#[cfg(unix)]
struct OnExit(mpsc::Sender<()>);

#[cfg(unix)]
impl Drop for OnExit {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// [`Fake`], but the compile of `first` also reports the header `gate.h`, and
/// that of `broken` fails once told to.
#[cfg(unix)]
struct Queued {
    fake: Fake,
    first: &'static str,
    broken: &'static str,
    fail: Mutex<mpsc::Receiver<()>>,
    /// Told once the worker that ran `broken` is gone.
    gone: mpsc::Sender<()>,
}

#[cfg(unix)]
impl Executor for Queued {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        thread_local!(static ON_EXIT: OnceCell<OnExit> = const { OnceCell::new() });
        let source = |name| spec.args.windows(2).any(|a| a[0] == "-c" && a[1] == name);
        if source(self.broken) {
            let told = self.fail.lock().unwrap().recv_timeout(PATIENCE);
            told.expect("never told to fail");
            ON_EXIT.with(|cell| drop(cell.set(OnExit(self.gone.clone()))));
            return outcome(Some(1), "error: broken\n");
        }
        let result = self.fake.run(spec);
        if source(self.first) {
            let depfile = spec.cwd.join(arg_after(&spec.args, "-MF"));
            let object = arg_after(&spec.args, "-o");
            fs::write(depfile, format!("{object}: {} gate.h\n", self.first)).unwrap();
        }
        result
    }
}

/// Unix: a header of the first compile is a FIFO, which keeps forge busy with
/// that result while the second compile fails, and then comes the Ctrl-C.
#[cfg(unix)]
#[test]
fn a_failure_received_after_the_interrupt_but_from_before_it_is_still_a_failure() {
    let s = Setup::new();
    let [first, second, _] = s.order();
    let gate = s.f.root.join("gate.h");
    make_fifo(&gate);
    let interrupt = Interrupt::new();
    let (fail, told) = mpsc::channel();
    let (gone, ended) = mpsc::channel();
    let exec = Queued {
        fake: Fake::default(),
        first,
        broken: second,
        fail: Mutex::new(told),
        gone,
    };
    let presser = {
        let interrupt = interrupt.clone();
        thread::spawn(move || {
            // forge is recording the first compile from here on.
            let recording = once_read(&gate);
            fail.send(()).unwrap();
            // The worker is gone, so its result is sent and not yet received.
            ended.recv_timeout(PATIENCE).expect("it never failed");
            interrupt.set();
            drop(recording);
        })
    };
    let result = s.build_with(&exec, 2, &RunLog::disabled(), &interrupt);
    presser.join().unwrap();
    assert_eq!(interrupted(result), (1, 2, 1));
}

/// Unix: the second source is a FIFO, so that the Ctrl-C can come exactly while
/// forge hashes the inputs of its compile.
#[cfg(unix)]
#[test]
fn a_task_whose_inputs_were_being_hashed_at_the_interrupt_does_not_start() {
    let s = Setup::new();
    let [first, second, _] = s.order();
    // Loaded while the source is still a file.
    let project = s.project();
    let graph = Graph::from_project(&project).unwrap();
    let source = s.f.root.join(second);
    fs::remove_file(&source).unwrap();
    make_fifo(&source);
    let interrupt = Interrupt::new();
    let presser = {
        let interrupt = interrupt.clone();
        thread::spawn(move || {
            // The planner's read. What the launch reads is a new FIFO, made
            // while this one is still open, so the two cannot be mixed up.
            let planning = once_read(&source);
            fs::remove_file(&source).unwrap();
            make_fifo(&source);
            drop(planning);
            let launching = once_read(&source);
            interrupt.set();
            drop(launching);
        })
    };
    let exec = Fake::default();
    let opts = BuildOptions {
        jobs: 2,
        ..BuildOptions::default()
    };
    let log = RunLog::disabled();
    let result = build_logged(&project, &graph, &exec, opts, &log, &interrupt);
    assert_eq!(interrupted(result), (1, 3, 0));
    presser.join().unwrap();
    // `recorded` loads the project again, which needs a file.
    fs::remove_file(s.f.root.join(second)).unwrap();
    s.f.touch(second);
    assert_eq!(*exec.compiled.lock().unwrap(), [first]);
    assert_eq!(s.recorded(), objects(&[first]));
}

#[test]
fn a_failure_before_the_interrupt_is_still_a_failure() {
    let s = Setup::new();
    let [first, second, _] = s.order();
    let interrupt = Interrupt::new();
    let log = s.log();
    let exec = Fake {
        broken: Some(first),
        wait_for_failure_in: log.build_log_path(),
        ..pressing(second, &interrupt, End::Killed)
    };
    let result = s.build_with(&exec, 2, &log, &interrupt);
    assert_eq!(
        result.as_ref().unwrap_err().to_string(),
        "1 task(s) failed; build interrupted: kept 0 finished task(s)"
    );
    assert_eq!(interrupted(result), (0, 3, 1));
}

#[test]
fn an_interrupted_build_says_how_much_it_kept() {
    let error = BuildError::Interrupted {
        kept: 912,
        not_run: 88,
        failed: 0,
    };
    assert_eq!(
        error.to_string(),
        "Build interrupted: kept 912 finished task(s)"
    );
}

#[test]
fn a_compile_that_ctrl_c_ended_interrupts_the_build_even_before_the_handler_did() {
    // by `SIGINT` (Unix), or with the Windows exit code
    for (code, signal) in [(None, Some(2)), (Some(STATUS_CONTROL_C_EXIT), None)] {
        let s = Setup::new();
        let [first, second, _] = s.order();
        let interrupt = Interrupt::new();
        let exec = Fake {
            dies: Some((second, code, signal)),
            ..Fake::default()
        };
        let log = s.log();
        let result = s.build_with(&exec, 1, &log, &interrupt);
        assert_eq!(interrupted(result), (1, 3, 0), "{code:?} {signal:?}");
        assert!(interrupt.is_set());
        assert_eq!(*exec.compiled.lock().unwrap(), [first, second]);
        assert_eq!(s.recorded(), objects(&[first]));
        let build = fs::read_to_string(log.build_log_path().unwrap()).unwrap();
        assert!(!build.contains("FAILED"), "{build}");
    }
}

#[test]
fn a_compile_that_another_signal_ended_is_a_failure() {
    let s = Setup::new();
    let [_, second, _] = s.order();
    let interrupt = Interrupt::new();
    let exec = Fake {
        dies: Some((second, None, Some(11))),
        ..Fake::default()
    };
    let e = s.build(&exec, &interrupt).unwrap_err();
    assert!(matches!(e, BuildError::Failed { count: 1 }), "{e}");
    assert!(!interrupt.is_set());
}

/// Set for the child of the test below only.
const CHILD: &str = "FORGE_TEST_INTERRUPTED_OUTPUT";

/// The output goes to this process's stderr, so it is read from a child: this
/// test binary run again, limited to one helper test.
#[test]
fn the_output_of_a_task_stopped_by_the_interrupt_is_not_printed() {
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_that_builds_and_is_interrupted"])
        .arg("--nocapture")
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    let stderr = String::from_utf8_lossy(&child.stderr);
    // What finished is printed as always, and nothing of what was stopped.
    let [first, second, _] = Setup::new().order();
    assert!(
        stderr.contains(&format!("{first}: warning: finished")),
        "{stderr}"
    );
    assert!(!stderr.contains(second), "{stderr}");
    assert!(!stderr.contains("error"), "{stderr}");
}

/// Does nothing unless run by the test above.
#[test]
fn helper_that_builds_and_is_interrupted() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    for end in [End::Exit, End::Killed, End::CannotRun] {
        let s = Setup::new();
        let interrupt = Interrupt::new();
        let exec = pressing(s.order()[1], &interrupt, end);
        let result = s.build(&exec, &interrupt);
        interrupted(result);
    }
}

/// A project with a dependency of `kind`, loaded without preparing it.
fn with_dependency(dependency: &str) -> (Fixture, Project, Interrupt) {
    let f = Fixture::new(&format!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n\
         [bin.app]\nsources = [\"a.c\"]\ndeps = [\"d\"]\n[dependency.d]\n{dependency}"
    ));
    f.touch("a.c");
    f.write("vendor/d/CMakeLists.txt", "");
    let interrupt = Interrupt::new();
    let inv = Invocation {
        interrupt: interrupt.clone(),
        log: Some(Arc::new(RunLog::disabled())),
        ..f.invocation()
    };
    let project = Project::load_unprepared(&f.manifest(), &inv, &VersionStub).unwrap();
    (f, project, interrupt)
}

#[test]
fn no_dependency_step_starts_once_interrupted() {
    let git = "git = \"./no-such-repository\"\nrev = \"v1\"\nkind = \"cmake\"\n\
               expose = { target = \"d\" }\n";
    let cmake = "path = \"vendor/d\"\nkind = \"cmake\"\nexpose = { target = \"d\" }\n";
    let system = "kind = \"system\"\nfind = \"forge-no-such-package\"\n";
    for dependency in [git, cmake, system] {
        let (f, mut project, interrupt) = with_dependency(dependency);
        interrupt.set();
        let e = prepare_all(&mut project, Phase::Build, &VersionStub, 1).unwrap_err();
        assert!(matches!(e, ConfigError::Interrupted), "{dependency}: {e}");
        assert_eq!(e.to_string(), "Build interrupted: kept 0 finished task(s)");
        assert!(!f.root.join("build").exists(), "{dependency}");
        assert!(!f.root.join("project.lock").exists(), "{dependency}");
    }
}

#[test]
fn a_load_that_is_interrupted_says_so() {
    let f = Fixture::new(MANIFEST);
    for source in ["a.c", "b.c", "c.c"] {
        f.touch(source);
    }
    let interrupt = Interrupt::new();
    interrupt.set();
    let inv = Invocation {
        interrupt,
        ..f.invocation()
    };
    let e = f.load_with(&inv, &VersionStub).err().expect("interrupted");
    assert!(matches!(e, ConfigError::Interrupted), "{e}");
}
