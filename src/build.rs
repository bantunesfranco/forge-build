use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crate::{
    config::vocab::{Compiler, Os},
    database::{self, Database, FileState, RecordEnv, Snapshot, TaskRecord},
    deps::cache::nanos_since_epoch,
    executor::{CommandSpec, Executor, Outcome, path_arg},
    fingerprint, flags,
    graph::{Graph, Task, TaskId, TaskKind},
    headers::{self, DepFormat},
    interrupt::{self, Interrupt},
    lang::Lang,
    planner::{self, DirtyReason},
    project::Project,
    run_log::{RunLog, TimingKind, TimingResult, TimingRow},
    tool_cache::{as_stamped, file_time, settle},
};

pub struct BuildPlan {
    pub db: Database,
    pub specs: Vec<CommandSpec>,
    pub hashes: Vec<[u8; 32]>,
    /// The set watched variables each task runs under, sorted by name. They are
    /// part of its hash.
    pub watched: Vec<Vec<(String, String)>>,
    /// Whether a record converted from version 1 took today's environment, so
    /// `db` has to be saved even if nothing runs.
    pub adopted: bool,
    pub dirty: BTreeMap<TaskId, DirtyReason>,
}

#[derive(Debug, Clone, Copy)]
pub struct BuildOptions {
    pub jobs: usize,
    pub verbose: bool,
    /// Where the progress lines go (`Compiling ...`, `Build is up to date`, and
    /// with `verbose` the reasons and commands). Compiler output always goes
    /// to stderr.
    pub progress: Stream,
}

/// A standard output stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stream {
    #[default]
    Stdout,
    Stderr,
}

impl Stream {
    /// Prints one line to this stream.
    pub fn line(self, text: std::fmt::Arguments) {
        match self {
            Stream::Stdout => println!("{text}"),
            Stream::Stderr => eprintln!("{text}"),
        }
    }
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            jobs: std::thread::available_parallelism().map_or(1, |n| n.get()),
            verbose: false,
            progress: Stream::Stdout,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("{count} task(s) failed")]
    Failed { count: usize },
    #[error("cannot save build database {}: {source}", path.display())]
    SaveDb { path: PathBuf, source: io::Error },
    /// Ctrl-C stopped the build.
    #[error("{}", interrupted_line(*kept, *failed))]
    Interrupted {
        /// Tasks of this run that finished and are recorded in `forge.db`.
        kept: usize,
        /// Planned tasks that did not finish.
        not_run: usize,
        /// Tasks that had failed before the Ctrl-C.
        failed: usize,
    },
}

/// The line an interrupted command ends with.
pub(crate) fn interrupted_line(kept: usize, failed: usize) -> String {
    let kept = format!("kept {kept} finished task(s)");
    match failed {
        0 => format!("Build interrupted: {kept}"),
        _ => format!("{failed} task(s) failed; build interrupted: {kept}"),
    }
}

/// The `program` of a copy task's command: not run by anything.
const COPY_PROGRAM: &str = "forge-copy";

/// The command for a task. A compile takes its target's arguments for the
/// source's language; a link uses the C++ driver if any object is C++.
pub fn command_for(task: &Task, project: &Project) -> CommandSpec {
    let cwd = project.root.clone();
    let msvc = project.uses_msvc();
    let compiler = project.platform.compiler;
    let lto = project.configured.profile_scalars.lto;
    // The target decides, not the host, so cross builds get the right flags.
    let os = project.platform.os;
    // Archives and links embed dates on macOS unless told otherwise.
    let zero_ar_date = || {
        if os == Os::Macos {
            vec![("ZERO_AR_DATE".to_string(), "1".to_string())]
        } else {
            vec![]
        }
    };
    let target = &project.targets[task.target];
    let program = |lang: Lang| match lang {
        Lang::C => project.toolchains.c.clone(),
        Lang::Cxx => project.toolchains.cxx.clone(),
    };
    let objects = || task.inputs.iter().map(|p| path_arg(p));
    let out = path_arg(&task.outputs[0]);

    match task.kind {
        TaskKind::Archive => {
            let mut args = Vec::new();
            if msvc {
                args.push("/nologo".to_string());
                // llvm-lib reads bitcode objects without being told to.
                if lto && compiler == Compiler::Msvc {
                    args.push("/LTCG".to_string());
                }
                // llvm-lib rejects /Brepro and is deterministic without it.
                if !is_llvm_lib(&project.archiver) {
                    args.push("/Brepro".to_string());
                }
                args.push(format!("/OUT:{out}"));
            } else {
                args.push("crs".to_string());
                args.push(out);
            }
            args.extend(objects());
            CommandSpec {
                program: project.archiver.clone(),
                args,
                cwd,
                env: zero_ar_date(),
            }
        }
        TaskKind::Compile => {
            let mut args = match task.lang {
                Lang::C => target.compile_c.clone(),
                Lang::Cxx => target.compile_cxx.clone(),
            };
            let depfile = path_arg(&task.outputs[1]);
            let source = path_arg(&task.inputs[0]);
            if msvc {
                args.extend(["/nologo".to_string(), "/FS".to_string(), "/c".to_string()]);
                // No timestamp in the object (clang-cl spells it the same).
                args.push("/Brepro".to_string());
                if compiler == Compiler::ClangCl {
                    // clang-cl ignores /sourceDependencies; the GNU options
                    // are passed through to the clang driver.
                    args.extend(["/clang:-MD".to_string(), format!("/clang:-MF{depfile}")]);
                } else {
                    args.extend(["/sourceDependencies".to_string(), depfile]);
                }
                // One PDB directory per target and build dir, so /Zi never
                // writes `vc140.pdb` into the project root. The trailing
                // separator makes it a directory.
                let pdb_dir = project.target_object_dir(&target.group());
                args.push(format!(
                    "/Fd{}{}",
                    path_arg(&pdb_dir),
                    std::path::MAIN_SEPARATOR
                ));
                args.extend([format!("/Fo{out}"), source]);
            } else {
                if project.configured.clang_msvc(task.lang, &args) {
                    args.push("-mno-incremental-linker-compatible".to_string());
                }
                args.extend([
                    "-MD".to_string(),
                    "-MF".to_string(),
                    depfile,
                    "-c".to_string(),
                    source,
                    "-o".to_string(),
                    out,
                ]);
            }
            CommandSpec {
                program: program(task.lang),
                args,
                cwd,
                env: vec![],
            }
        }
        // Forge copies the file itself; this is only what the task's
        // fingerprint is made of.
        TaskKind::Copy => CommandSpec {
            program: COPY_PROGRAM.to_string(),
            args: vec![path_arg(&task.inputs[0]), out],
            cwd,
            env: vec![],
        },
        TaskKind::Link => {
            let mut args: Vec<String> = objects().collect();
            // A test program has its own link arguments (its run path).
            let link = target
                .test
                .iter()
                .flat_map(|t| &t.programs)
                .find(|p| p.output == task.outputs[0])
                .map_or(&target.link, |p| &p.link);
            if msvc {
                // clang-cl picks its target before the linker options start.
                args.extend(flags::target_arg(&project.configured));
                // Thin-LTO bitcode needs lld; link.exe cannot read it.
                if lto && compiler == Compiler::ClangCl {
                    args.push("-fuse-ld=lld".to_string());
                }
                args.push("/nologo".to_string());
                args.push("/link".to_string());
                args.push("/Brepro".to_string());
                args.extend(link.iter().cloned());
                args.push(format!("/OUT:{out}"));
            } else {
                args.extend(link.iter().cloned());
                if project.configured.clang_msvc(task.lang, link) {
                    args.push("-Wl,/Brepro".to_string());
                } else if project.configured.mingw(task.lang, link) {
                    args.push("-Wl,--no-insert-timestamp".to_string());
                }
                args.push("-o".to_string());
                args.push(out);
            }
            CommandSpec {
                program: program(task.lang),
                args,
                cwd,
                env: zero_ar_date(),
            }
        }
    }
}

/// Whether the archiver is LLVM's `lib.exe` clone, named by its file stem
/// (`llvm-lib`, `llvm-lib.exe`, `llvm-lib-18`).
fn is_llvm_lib(archiver: &str) -> bool {
    Path::new(archiver)
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("llvm-lib"))
}

/// What a copy task does. The destination is replaced (a read-only or running
/// copy cannot be, which is an error like any other task's).
fn copy_file(from: &Path, to: &Path) -> io::Result<Outcome> {
    match fs::copy(from, to) {
        Ok(_) => Ok(Outcome {
            signal: None,
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        }),
        Err(e) => Ok(Outcome {
            signal: None,
            code: Some(1),
            stdout: String::new(),
            stderr: format!("cannot copy {} to {}: {e}\n", from.display(), to.display()),
        }),
    }
}

/// `cl` and `lib` are only on the PATH of a Developer Command Prompt, and forge
/// never runs `cl` before the first compile, so say what to do.
fn missing_program_hint(program: &str, error: &io::Error) -> Option<&'static str> {
    let msvc_tool = matches!(
        Path::new(program)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("cl" | "lib")
    );
    (error.kind() == io::ErrorKind::NotFound && msvc_tool).then_some(
        "hint: run forge from a Developer Command Prompt, or name another compiler with CC/CXX or --toolchain",
    )
}

/// Where the build database lives (inside the build directory, so `clean`
/// removes it).
pub fn db_path(project: &Project) -> PathBuf {
    project.root.join(project.build_dir()).join("forge.db")
}

/// Builds the record for a task that just succeeded, or says why it can't be
/// trusted (in which case the task is simply rebuilt next time).
///
/// * Declared inputs were hashed at launch, so an edit during the compile
///   makes the next build see a mismatch.
/// * Headers are only known from the depfile, so they are hashed now. A source
///   or header modified at or after launch could have been compiled in either
///   state, so the record is withheld. A modification time of whole seconds is
///   compared with the second of the launch ([`as_stamped`]).
/// * `launched_at` is a [`file_time`] taken before the command, in nanoseconds
///   from the Unix epoch.
///
/// The record's environment is left unknown: the database that will hold the
/// record is what names it.
fn make_record(
    root: &Path,
    task: &Task,
    command_hash: [u8; 32],
    launched_at: i128,
    inputs_at_launch: &Snapshot,
    produced: &HashSet<&PathBuf>,
    format: DepFormat,
) -> Result<TaskRecord, String> {
    let mut inputs = inputs_at_launch.clone();

    if task.kind == TaskKind::Compile {
        for header in headers::read_headers(root, &root.join(&task.outputs[1]), format)? {
            inputs.entry(header.clone()).or_insert_with(|| {
                database::file_state(&root.join(&header)).unwrap_or(FileState::Missing)
            });
        }
    }

    for (path, state) in &inputs {
        if *state == FileState::Missing {
            return Err(format!("{} is missing", path.display()));
        }
        // Our own outputs are hashed after their producer finished; only
        // files someone else may be editing need the timestamp check.
        if !produced.contains(&path) {
            let modified = fs::metadata(root.join(path))
                .and_then(|m| m.modified())
                .map_err(|e| format!("cannot stat {}: {e}", path.display()))?;
            let modified = nanos_since_epoch(modified);
            if modified >= as_stamped(launched_at, &[modified]) {
                return Err(format!("{} changed during the build", path.display()));
            }
        }
    }

    let outputs = database::states(root, task.outputs.iter());
    if let Some((path, _)) = outputs.iter().find(|(_, s)| **s == FileState::Missing) {
        return Err(format!(
            "expected output {} was not produced",
            path.display()
        ));
    }

    Ok(TaskRecord {
        command_hash,
        declared_inputs: task.all_inputs().cloned().collect(),
        inputs: inputs.into(),
        outputs,
        env: RecordEnv::Unknown,
    })
}

/// Whether `task`, planned only because something upstream was rebuilt, still
/// matches its saved record now that the upstream has finished.
///
/// Everything is hashed fresh from disk: the task's outputs, its inputs, and
/// the recorded inputs (which include discovered headers). That is the
/// snapshot `planner::record_reason` needs to be trustworthy. Without a record
/// the answer is `false`, so the task runs.
fn rebuilt_inputs_unchanged(
    root: &Path,
    task: &Task,
    db: &Database,
    command_hash: &[u8; 32],
    watched: &[(String, String)],
) -> bool {
    let Some(rec) = db.tasks.get(&task.outputs[0]) else {
        return false;
    };
    let paths: HashSet<&OsStr> = task
        .outputs
        .iter()
        .chain(task.all_inputs())
        .map(|p| p.as_path())
        .chain(rec.inputs.paths())
        .map(|p| p.as_os_str())
        .collect();
    let snap = database::current_states(root, paths);
    planner::record_reason(task, rec, &snap, command_hash, db.env_of(rec), watched).is_none()
}

/// What a task is called in `build.log`.
fn log_word(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Compile => "Compiling",
        TaskKind::Archive => "Archiving",
        TaskKind::Link => "Linking",
        TaskKind::Copy => "Copying",
    }
}

fn timing_kind(kind: TaskKind) -> TimingKind {
    match kind {
        TaskKind::Compile => TimingKind::Compile,
        TaskKind::Archive => TimingKind::Archive,
        TaskKind::Link => TimingKind::Link,
        TaskKind::Copy => TimingKind::Copy,
    }
}

/// How a finished task ends its `build.log` header line.
fn log_status(result: &io::Result<Outcome>) -> String {
    match result {
        Ok(o) if o.success() => "ok".to_string(),
        Ok(o) => o.code.map_or("FAILED (killed by signal)".to_string(), |c| {
            format!("FAILED (exit {c})")
        }),
        Err(e) => format!("FAILED (could not run: {e})"),
    }
}

/// The `build.log` entry of a task that ran: a header line, the command and
/// whatever the task printed.
fn task_entry(
    task: &Task,
    took: Duration,
    status: &str,
    command: &str,
    outcome: Option<&Outcome>,
) -> String {
    let mut text = format!(
        "== {} {} ({:.2}s, {status})\n$ {command}\n",
        log_word(task.kind),
        task.outputs[0].display(),
        took.as_secs_f64()
    );
    for part in outcome.iter().flat_map(|o| [&o.stdout, &o.stderr]) {
        text.push_str(part);
        if !part.is_empty() && !part.ends_with('\n') {
            text.push('\n');
        }
    }
    text
}

/// Logs a task that failed before it could be launched.
fn log_failed_start(log: &RunLog, task: &Task, why: &str) {
    log.entry(&format!(
        "== {} {} (0.00s, FAILED ({why}))",
        log_word(task.kind),
        task.outputs[0].display()
    ));
    log.timing(TimingRow {
        start_ms: log.elapsed_ms(),
        duration_ms: 0,
        kind: timing_kind(task.kind),
        name: task.outputs[0].display().to_string(),
        result: TimingResult::Failed,
    });
}

/// How often the wait for a task's result looks at the flag.
const POLL: Duration = Duration::from_millis(20);

/// How many tasks run at once when `jobs` are asked for. Every running one
/// must have a place among the recorded processes that signals reach.
fn at_once(jobs: usize) -> usize {
    jobs.clamp(1, interrupt::MAX_CHILDREN)
}

/// What was known when a task was launched.
struct Launch {
    /// The [`file_time`] just before.
    at: i128,
    inputs: Snapshot,
    /// Milliseconds into the run, for `timings.tsv`.
    start_ms: u64,
}

pub fn build(
    project: &Project,
    graph: &Graph,
    exec: &(dyn Executor + Sync), // shared across worker threads
    opts: BuildOptions,
) -> Result<(), BuildError> {
    let interrupt = Interrupt::new(); // never set
    build_logged(project, graph, exec, opts, &RunLog::disabled(), &interrupt)
}

/// Like [`build`], and writes the entries and timings of the run to `log`.
///
/// Once `interrupt` is set no task starts, and the running ones are waited
/// for. A task that still succeeds is recorded like any other. One that fails
/// with the flag set as it ends was stopped by the Ctrl-C: it is not recorded,
/// printed or counted as a failure. What was recorded is saved and the result
/// is [`BuildError::Interrupted`]. It is also saved as soon as the flag is seen
/// set, before the running tasks are waited for.
pub fn build_logged(
    project: &Project,
    graph: &Graph,
    exec: &(dyn Executor + Sync), // shared across worker threads
    opts: BuildOptions,
    log: &RunLog,
    interrupt: &Interrupt,
) -> Result<(), BuildError> {
    let root = project.root.as_path();
    let jobs = at_once(opts.jobs);
    let n = graph.tasks.len();

    let BuildPlan {
        mut db,
        specs,
        hashes,
        watched,
        adopted,
        dirty,
    } = prepare(graph, project, exec);
    let db_file = db_path(project);
    let save = |db: &mut Database| {
        db.save(&db_file).map_err(|source| BuildError::SaveDb {
            path: db_file.clone(),
            source,
        })
    };
    if dirty.is_empty() && !interrupt.is_set() {
        opts.progress.line(format_args!("Build is up to date"));
        log.entry("Build is up to date");
        // Nothing but the adopted records would be lost, and the next build
        // adopts them again, so failing to save them is only worth a warning.
        if adopted && let Err(e) = save(&mut db) {
            eprintln!("warning: {e}");
        }
        return Ok(());
    }

    let produced: HashSet<&PathBuf> = graph.tasks.iter().flat_map(|t| t.outputs.iter()).collect();

    // A file saved just before the build could have the time of the first
    // launches, and what they compile would not be recorded.
    settle();

    // ---- execute ----
    let mut pending: Vec<usize> = (0..n).map(|i| graph.deps(i).len()).collect();
    let mut ready: VecDeque<TaskId> = graph
        .order()
        .iter()
        .copied()
        .filter(|&i| pending[i] == 0)
        .collect();
    let mut launched: std::collections::HashMap<TaskId, Launch> = Default::default();
    let mut running = 0usize;
    let mut failed = 0usize;
    // Of the planned tasks, those that ran and succeeded or were cut off; of
    // the former, those recorded.
    let mut finished = 0usize;
    let mut kept = 0usize;
    let mut db_changed = adopted;
    let mut any_ran = false;
    let mut saved_at_interrupt = false;
    // With the result, how long the task took and whether forge had been
    // interrupted when it ended.
    let (tx, rx) = mpsc::channel::<(TaskId, io::Result<Outcome>, Duration, bool)>();

    thread::scope(|s| {
        loop {
            // 1. launch: stop launching after the first failure or Ctrl-C
            while failed == 0 && !interrupt.is_set() && running < jobs {
                let Some(id) = ready.pop_front() else { break };

                let task = &graph.tasks[id];
                let out = &task.outputs[0];

                // Early cutoff: planned only because an upstream task is being
                // rebuilt. If that task has finished and its output came out
                // the same, nothing about this one changed. This is decided
                // before the archive is deleted or anything is printed.
                let cut_off = matches!(dirty.get(&id), Some(DirtyReason::InputRebuilt(_)))
                    && rebuilt_inputs_unchanged(root, task, &db, &hashes[id], &watched[id]);
                if cut_off {
                    finished += 1;
                    if opts.verbose {
                        opts.progress.line(format_args!(
                            "Skipping {} (rebuilt inputs are unchanged)",
                            out.display()
                        ));
                    }
                    log.entry(&format!(
                        "== Skipped {} (rebuilt inputs are unchanged)",
                        out.display()
                    ));
                    log.timing(TimingRow {
                        start_ms: log.elapsed_ms(),
                        duration_ms: 0,
                        kind: timing_kind(task.kind),
                        name: out.display().to_string(),
                        result: TimingResult::Cutoff,
                    });
                }

                // up to date: nothing to run, but its dependents may proceed
                if cut_off || !dirty.contains_key(&id) {
                    for &next in graph.dependents(id) {
                        pending[next] -= 1;
                        if pending[next] == 0 {
                            ready.push_back(next);
                        }
                    }
                    continue;
                }

                // every output needs its directory (the depfile lives apart from the object)
                let mut dir_failed = false;
                for o in &task.outputs {
                    if let Some(parent) = root.join(o).parent()
                        && let Err(e) = fs::create_dir_all(parent)
                    {
                        eprintln!("error: cannot create {}: {e}", parent.display());
                        log_failed_start(
                            log,
                            task,
                            &format!("cannot create {}: {e}", parent.display()),
                        );
                        dir_failed = true;
                        break;
                    }
                }
                if dir_failed {
                    failed += 1;
                    break;
                }

                // snapshot the inputs *before* the command can see them change
                let launch = Launch {
                    at: file_time(),
                    inputs: database::states(root, task.all_inputs()),
                    start_ms: log.elapsed_ms(),
                };
                // Ctrl-C can have come while they were hashed, and what starts
                // from now on would not get it.
                if interrupt.is_set() {
                    break;
                }

                // `ar` adds to an existing archive and never drops members, so
                // a removed or renamed source would stay in the library.
                if task.kind == TaskKind::Archive
                    && let Err(e) = fs::remove_file(root.join(out))
                    && e.kind() != io::ErrorKind::NotFound
                {
                    eprintln!("error: cannot remove {}: {e}", out.display());
                    log_failed_start(log, task, &format!("cannot remove {}: {e}", out.display()));
                    failed += 1;
                    break;
                }

                match task.kind {
                    TaskKind::Compile => opts
                        .progress
                        .line(format_args!("Compiling {}", task.inputs[0].display())),
                    TaskKind::Archive => opts
                        .progress
                        .line(format_args!("Archiving {}", out.display())),
                    TaskKind::Link => opts
                        .progress
                        .line(format_args!("Linking {}", out.display())),
                    TaskKind::Copy => opts
                        .progress
                        .line(format_args!("Copying {}", out.display())),
                }
                if opts.verbose {
                    opts.progress.line(format_args!("  reason: {}", dirty[&id]));
                    opts.progress
                        .line(format_args!("  {}", specs[id].display()));
                }

                launched.insert(id, launch);

                let spec = specs[id].clone();
                let tx = tx.clone();
                let copy = (task.kind == TaskKind::Copy)
                    .then(|| (root.join(&task.inputs[0]), root.join(out)));
                s.spawn(move || {
                    // timed here: a result waiting in the channel while the
                    // scheduler is busy is not run time
                    let timer = Instant::now();
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &copy {
                            Some((from, to)) => copy_file(from, to),
                            None => exec.run(&spec),
                        }))
                        .unwrap_or_else(|_| Err(io::Error::other("executor panicked")));
                    let took = timer.elapsed();
                    // A compiler can report the Ctrl-C before forge's handler
                    // has run.
                    if matches!(&result, Ok(o) if o.ended_by_ctrl_c()) {
                        interrupt.set();
                    }
                    // Read here: a failure that is still in the channel when
                    // Ctrl-C comes is a failure all the same.
                    let _ = tx.send((id, result, took, interrupt.is_set()));
                });
                running += 1;
                any_ran = true;
            }

            // 2. nothing in flight: either finished or stopped
            if running == 0 {
                break;
            }

            // 3. wait for one result
            let (id, result, took, interrupted) = loop {
                if let Ok(done) = rx.try_recv() {
                    break done;
                }
                // Whoever asked forge to stop may kill it before the running
                // tasks have ended, so what has finished is saved now, and
                // again at the end.
                if !saved_at_interrupt && interrupt.is_set() {
                    saved_at_interrupt = true;
                    // A running task may leave a partial output, so no record
                    // stands for it.
                    for &id in launched.keys() {
                        db_changed |= db.tasks.remove(&graph.tasks[id].outputs[0]).is_some();
                    }
                    if db_changed && let Err(e) = save(&mut db) {
                        eprintln!("warning: {e}");
                    }
                }
                if let Ok(done) = rx.recv_timeout(POLL) {
                    break done;
                }
            };
            running -= 1;
            let task = &graph.tasks[id];
            let out = task.outputs[0].display();
            let launch = launched.remove(&id).expect("launched task has a snapshot");
            // What did not succeed once Ctrl-C was pressed was stopped by it.
            let stopped = interrupted && !matches!(&result, Ok(o) if o.success());
            let (status, timed) = if stopped {
                ("interrupted".to_string(), TimingResult::Interrupted)
            } else {
                match log_status(&result) {
                    status if status == "ok" => (status, TimingResult::Ok),
                    status => (status, TimingResult::Failed),
                }
            };
            log.entry(&task_entry(
                task,
                took,
                &status,
                &specs[id].display(),
                result.as_ref().ok(),
            ));
            log.timing(TimingRow {
                start_ms: launch.start_ms,
                duration_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                kind: timing_kind(task.kind),
                name: out.to_string(),
                result: timed,
            });

            match result {
                // Its output may be partial, so no record stands for it.
                _ if stopped => db_changed |= db.tasks.remove(&task.outputs[0]).is_some(),
                Ok(o) if o.success() => {
                    finished += 1;
                    // print warnings too, in one piece, once the task is done
                    eprint!("{}{}", o.stdout, o.stderr);

                    // only successes are recorded; an untrustworthy one is forgotten
                    match make_record(
                        root,
                        task,
                        hashes[id],
                        launch.at,
                        &launch.inputs,
                        &produced,
                        project.depfile_format(),
                    ) {
                        Ok(rec) => {
                            let env = db.env_entry(&watched[id]);
                            db.tasks
                                .insert(task.outputs[0].clone(), TaskRecord { env, ..rec });
                            kept += 1;
                        }
                        Err(why) => {
                            db.tasks.remove(&task.outputs[0]);
                            if opts.verbose {
                                opts.progress
                                    .line(format_args!("  not recording {out}: {why}"));
                            }
                        }
                    }
                    db_changed = true;

                    for &next in graph.dependents(id) {
                        pending[next] -= 1;
                        if pending[next] == 0 {
                            ready.push_back(next);
                        }
                    }
                }
                Ok(o) => {
                    eprint!("{}{}", o.stdout, o.stderr);
                    let status = o
                        .code
                        .map_or("killed by signal".into(), |c| format!("exit {c}"));
                    eprintln!("error: `{out}` failed ({status})");
                    // a failed task must never look up to date
                    db.tasks.remove(&task.outputs[0]);
                    db_changed = true;
                    failed += 1;
                }
                Err(e) => {
                    eprintln!("error: could not run `{}`: {e}", specs[id].program);
                    if let Some(hint) = missing_program_hint(&specs[id].program, &e) {
                        eprintln!("{hint}");
                    }
                    db.tasks.remove(&task.outputs[0]);
                    db_changed = true;
                    failed += 1;
                }
            }
        }
    });

    // save even after a failure, so the tasks that did succeed stay recorded
    if db_changed && let Err(e) = save(&mut db) {
        if any_ran {
            return Err(e);
        }
        // As above: with nothing run, only the adopted records are lost.
        eprintln!("warning: {e}");
    }
    if interrupt.is_set() {
        return Err(BuildError::Interrupted {
            kept,
            not_run: dirty.len() - finished - failed,
            failed,
        });
    }
    if failed > 0 {
        return Err(BuildError::Failed { count: failed });
    }
    Ok(())
}

pub fn prepare(graph: &Graph, project: &Project, exec: &(dyn Executor + Sync)) -> BuildPlan {
    // ---- plan: no process is run for tasks that are up to date, nor to ask a
    // tool what it is if nothing about it changed ----
    let db_file = db_path(project);
    let mut db = Database::load_or_empty(&db_file);

    // Keep records for tasks outside a selected target's closure. They remain
    // useful if a later invocation builds the full project; stale records are
    // harmless because only graph tasks are ever considered by the planner.

    let specs: Vec<CommandSpec> = graph
        .tasks
        .iter()
        .map(|t| command_for(t, project))
        .collect();
    // one identity per distinct tool program (C and C++ may differ)
    let programs = specs
        .iter()
        .map(|s| s.program.as_str())
        .filter(|&program| program != COPY_PROGRAM)
        .collect();
    let identities = project.probes.identities(programs, &project.root, exec);
    let identity = |spec: &CommandSpec| {
        identities
            .get(spec.program.as_str())
            .map_or("", String::as_str)
    };
    // Not added to the specs: the tools inherit these variables anyway, and the
    // printed commands stay as they are.
    let platform = project.platform;
    let watched_os = |lang: Lang, spec: &CommandSpec| {
        if platform.compiler == Compiler::Clang && project.configured.mingw(lang, &spec.args) {
            // It reads what clang reads elsewhere, not the MSVC variables.
            Os::Linux
        } else {
            platform.os
        }
    };
    let watched: Vec<Vec<(String, String)>> = graph
        .tasks
        .iter()
        .zip(&specs)
        .map(|(t, spec)| {
            let mut vars = project.watched_env.for_task(
                platform.compiler,
                watched_os(t.lang, spec),
                t.kind,
                &project.toolchains.env,
            );
            // Where forge sets one itself, the tool sees forge's value, which
            // the command hash already covers.
            vars.retain(|(name, _)| spec.env.iter().all(|(set, _)| set != name));
            vars
        })
        .collect();
    let hashes: Vec<[u8; 32]> = specs
        .iter()
        .zip(&watched)
        .map(|(s, vars)| fingerprint::command_hash_with_env(s, identity(s), vars))
        .collect();

    // A record converted from version 1 does not say what it ran with. If its
    // command is unchanged it takes today's environment as its baseline, so that
    // upgrading rebuilds nothing. The planner's other checks still apply.
    let mut adopted = false;
    for (id, task) in graph.tasks.iter().enumerate() {
        let out = &task.outputs[0];
        let unchanged = db.tasks.get(out).is_some_and(|rec| {
            rec.env == RecordEnv::Unknown
                && rec.command_hash == fingerprint::command_hash(&specs[id], identity(&specs[id]))
        });
        if !unchanged {
            continue;
        }
        let env = db.env_entry(&watched[id]);
        if let Some(rec) = db.tasks.get_mut(out) {
            rec.command_hash = hashes[id];
            rec.env = env;
            adopted = true;
        }
    }

    let dirty = {
        let tracked = planner::tracked_paths(graph, &db);
        let current = database::current_states(&project.root, tracked);
        planner::plan(graph, &current, &db, &hashes, &watched)
    };

    BuildPlan {
        db,
        specs,
        hashes,
        watched,
        adopted,
        dirty,
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    #[test]
    fn no_more_tasks_run_at_once_than_processes_can_be_recorded() {
        assert_eq!(at_once(0), 1);
        assert_eq!(at_once(8), 8);
        assert_eq!(at_once(interrupt::MAX_CHILDREN), interrupt::MAX_CHILDREN);
        assert_eq!(at_once(usize::MAX), interrupt::MAX_CHILDREN);
    }

    #[test]
    fn a_missing_cl_gets_a_developer_prompt_hint() {
        let missing = io::Error::new(io::ErrorKind::NotFound, "program not found");
        for program in ["cl", "cl.exe", "C:/VS/bin/lib.exe"] {
            assert!(
                missing_program_hint(program, &missing).is_some(),
                "{program}"
            );
        }
        assert!(missing_program_hint("clang", &missing).is_none());
        let denied = io::Error::new(io::ErrorKind::PermissionDenied, "denied");
        assert!(missing_program_hint("cl", &denied).is_none());
    }

    /// A launch on a whole second.
    const LAUNCH: Duration = Duration::from_secs(1_700_000_000);

    /// The record of a compile of `a.c`, which included `h.h`, when it was
    /// launched at `launch` and the header last written `after` nanoseconds
    /// after that, both times since the epoch.
    fn record_of_a_header_written(launch: Duration, after: i64) -> Result<TaskRecord, String> {
        let t = tempfile::tempdir().unwrap();
        let launch = SystemTime::UNIX_EPOCH + launch;
        let write = |name: &str, text: &str, time: SystemTime| {
            fs::write(t.path().join(name), text).unwrap();
            let file = fs::File::options()
                .write(true)
                .open(t.path().join(name))
                .unwrap();
            file.set_modified(time).unwrap();
        };
        let header = match u64::try_from(after) {
            Ok(after) => launch + Duration::from_nanos(after),
            Err(_) => launch - Duration::from_nanos(after.unsigned_abs()),
        };
        write("a.c", "", launch - Duration::from_secs(60));
        write("h.h", "", header);
        write("a.o", "", launch);
        write("a.d", "a.o: a.c h.h\n", launch);
        let task = Task {
            kind: TaskKind::Compile,
            target: 0,
            lang: Lang::C,
            inputs: vec!["a.c".into()],
            implicit_inputs: vec![],
            outputs: vec!["a.o".into(), "a.d".into()],
        };
        make_record(
            t.path(),
            &task,
            [0; 32],
            nanos_since_epoch(launch),
            &database::states(t.path(), task.all_inputs()),
            &HashSet::new(),
            DepFormat::Makefile,
        )
    }

    #[test]
    fn a_header_written_at_or_after_the_launch_withholds_the_record() {
        for after in [0, 1_000_000_000] {
            let why = record_of_a_header_written(LAUNCH, after).unwrap_err();
            assert_eq!(why, "h.h changed during the build", "{after}");
        }
        record_of_a_header_written(LAUNCH, -1_000_000).unwrap();
    }

    /// A filesystem that keeps whole seconds cuts off the rest, so a header
    /// written after the launch can have a time before it.
    #[test]
    fn a_header_stamped_with_the_whole_second_of_the_launch_withholds_the_record() {
        let launch = LAUNCH + Duration::from_millis(500);
        let why = record_of_a_header_written(launch, -500_000_000).unwrap_err();
        assert_eq!(why, "h.h changed during the build");
        // the second before
        record_of_a_header_written(launch, -1_500_000_000).unwrap();
        // a time with a part of a second is taken as it is
        record_of_a_header_written(launch, -1_000_000).unwrap();
    }
}
