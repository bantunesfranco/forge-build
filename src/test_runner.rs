//! Running built test programs (`forge test` design, "Running"): up to `jobs`
//! at a time, each in the manifest directory, output captured and printed in
//! one piece when the program finishes. A timeout kills the program and
//! everything it started: on Unix its process group, on Windows a job object
//! the program is put in before it runs.

use std::{
    io::{Read, Write},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    project::{BuildTargetKind, Project},
    run_log::{RunLog, TimingKind, TimingResult, TimingRow},
};

/// The file in the run directory that holds the report of `forge test`.
pub const TEST_LOG: &str = "test.log";

/// How long to wait for the output pipes of a program that is gone (it exited,
/// or was killed). A child that outlived it may still hold them open; what
/// was read until then is all there is.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// How often a program with a timeout is checked.
const POLL: Duration = Duration::from_millis(5);

/// One program to run.
#[derive(Debug, Clone)]
pub struct TestRun {
    /// The program's name (`engine/unit/pool`).
    pub name: String,
    /// The executable. Absolute for programs from a project.
    pub program: PathBuf,
    /// The working directory: the manifest directory.
    pub cwd: PathBuf,
    /// The table's `args`; `RunOptions::extra_args` follow at run time.
    pub args: Vec<String>,
    /// `None`: wait as long as it takes.
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    /// At most this many programs at a time (at least 1).
    pub jobs: usize,
    /// Also print the output of programs that pass.
    pub verbose: bool,
    /// The `ARGS` after `--`, appended to every program's own `args`.
    pub extra_args: Vec<String>,
}

impl Default for RunOptions {
    /// The same job count as `forge build`.
    fn default() -> Self {
        RunOptions {
            jobs: thread::available_parallelism().map_or(1, |n| n.get()),
            verbose: false,
            extra_args: Vec::new(),
        }
    }
}

/// What a run came to, in the order the programs finished.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub passed: Vec<String>,
    /// The program's name and why it failed (`exit 3`, `timed out after 10s`).
    pub failed: Vec<(String, String)>,
}

impl Summary {
    /// Everything passed (the exit code is 0 only then).
    pub fn success(&self) -> bool {
        self.failed.is_empty()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("no test program named `{0}`")]
    UnknownProgram(String),
}

/// The runs for the named test programs, in the order given: the table's
/// `args` and `timeout`, the built program's absolute path and the manifest
/// directory as working directory.
pub fn runs_for(project: &Project, programs: &[String]) -> Result<Vec<TestRun>, RunnerError> {
    let cwd = std::path::absolute(&project.root).unwrap_or_else(|_| project.root.clone());
    programs
        .iter()
        .map(|name| {
            let found = project
                .targets
                .iter()
                .filter(|t| t.kind == BuildTargetKind::Test)
                .filter_map(|t| t.test.as_ref())
                .find_map(|t| {
                    let p = t.programs.iter().find(|p| &p.name == name)?;
                    Some((&project.configured.tests[t.index], p))
                });
            let (table, program) =
                found.ok_or_else(|| RunnerError::UnknownProgram(name.clone()))?;
            Ok(TestRun {
                name: name.clone(),
                program: cwd.join(&program.output),
                cwd: cwd.clone(),
                args: table.args.clone(),
                timeout: table.timeout,
            })
        })
        .collect()
}

/// Runs the programs and prints the report to `out`: a line per program as it
/// finishes, then the totals.
pub fn run_tests(runs: Vec<TestRun>, opts: &RunOptions, out: &mut dyn Write) -> Summary {
    run_tests_logged(runs, opts, out, &RunLog::disabled())
}

/// Like [`run_tests`], and writes the same report to the run log's
/// `test.log`, with the output of the programs that passed too, and a `test`
/// row per program to its `timings.tsv`.
pub fn run_tests_logged(
    runs: Vec<TestRun>,
    opts: &RunOptions,
    out: &mut dyn Write,
    log: &RunLog,
) -> Summary {
    let jobs = opts.jobs.max(1);
    let mut summary = Summary::default();
    let mut started_ms = vec![0u64; runs.len()];
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let (mut next, mut running) = (0, 0);
        while next < runs.len() || running > 0 {
            while running < jobs && next < runs.len() {
                let (run, tx, index) = (&runs[next], tx.clone(), next);
                started_ms[index] = log.elapsed_ms();
                scope.spawn(move || {
                    let _ = tx.send((index, execute(run, &opts.extra_args)));
                });
                next += 1;
                running += 1;
            }
            let (index, finished) = rx.recv().expect("a test worker panicked");
            running -= 1;
            let name = &runs[index].name;
            log.timing(TimingRow {
                start_ms: started_ms[index],
                duration_ms: u64::try_from(finished.elapsed.as_millis()).unwrap_or(u64::MAX),
                kind: TimingKind::Test,
                name: name.clone(),
                result: match finished.ending {
                    Ending::Passed => TimingResult::Ok,
                    Ending::Failed(_) => TimingResult::Failed,
                },
            });
            log.append_file(TEST_LOG, &program_report(name, &finished, true));
            report(name, finished, opts.verbose, &mut summary, out);
        }
    });
    let totals = totals_report(&summary);
    let _ = out.write_all(totals.as_bytes());
    let _ = out.flush();
    log.append_file(TEST_LOG, &totals);
    summary
}

/// How one program ended.
enum Ending {
    Passed,
    Failed(String),
}

struct Finished {
    ending: Ending,
    elapsed: Duration,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// The line of a program, followed by its output if `with_output`.
fn program_report(name: &str, finished: &Finished, with_output: bool) -> String {
    let mut buf = Vec::new();
    let _ = match &finished.ending {
        Ending::Passed => writeln!(buf, "{}", pass_line(name, finished.elapsed)),
        Ending::Failed(why) => writeln!(buf, "{}", fail_line(name, why)),
    };
    if with_output {
        let _ = write_captured(&mut buf, &finished.stdout);
        let _ = write_captured(&mut buf, &finished.stderr);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn report(
    name: &str,
    finished: Finished,
    verbose: bool,
    summary: &mut Summary,
    out: &mut dyn Write,
) {
    // Write errors (a closed pipe) must not stop the run or panic.
    let shown = verbose || matches!(finished.ending, Ending::Failed(_));
    let _ = out.write_all(program_report(name, &finished, shown).as_bytes());
    match finished.ending {
        Ending::Passed => summary.passed.push(name.to_string()),
        Ending::Failed(why) => summary.failed.push((name.to_string(), why)),
    }
    let _ = out.flush();
}

fn write_captured(out: &mut dyn Write, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    out.write_all(String::from_utf8_lossy(bytes).as_bytes())?;
    if !bytes.ends_with(b"\n") {
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// A blank line, the totals and the names of the failed programs.
fn totals_report(summary: &Summary) -> String {
    let mut text = format!("\n{}\n", totals_line(summary));
    if !summary.failed.is_empty() {
        text.push_str("Failed:\n");
        for (name, _) in &summary.failed {
            text.push_str(&format!("  {name}\n"));
        }
    }
    text
}

fn pass_line(name: &str, elapsed: Duration) -> String {
    format!("PASS {name} ({:.2}s)", elapsed.as_secs_f64())
}

fn fail_line(name: &str, why: &str) -> String {
    format!("FAIL {name} ({why})")
}

fn totals_line(summary: &Summary) -> String {
    format!(
        "{} passed, {} failed",
        summary.passed.len(),
        summary.failed.len()
    )
}

/// A timeout the way the manifest writes it: `10s`, `2m`, `1h`, `500ms`.
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if d.subsec_nanos() == 0 && secs > 0 {
        return match (secs % 3600, secs % 60) {
            (0, _) => format!("{}h", secs / 3600),
            (_, 0) => format!("{}m", secs / 60),
            _ => format!("{secs}s"),
        };
    }
    if Duration::from_millis(d.as_millis() as u64) == d {
        return format!("{}ms", d.as_millis());
    }
    format!("{:.3}s", d.as_secs_f64())
}

fn exit_reason(status: ExitStatus) -> Option<String> {
    if status.success() {
        return None;
    }
    if let Some(code) = status.code() {
        return Some(format!("exit {code}"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Some(format!("killed by signal {sig}"));
        }
    }
    Some("exit status unknown".into())
}

/// Starts the program, waits for it (and for its timeout), and collects its
/// output.
fn execute(run: &TestRun, extra_args: &[String]) -> Finished {
    let started = Instant::now();
    let mut cmd = Command::new(&run.program);
    cmd.args(&run.args)
        .args(extra_args)
        .current_dir(&run.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Started in its own process group (Unix) or job object (Windows), so a
    // timeout can kill everything it started.
    let (mut child, tree) = match process_tree::spawn(&mut cmd) {
        Ok(started) => started,
        Err(e) => {
            return Finished {
                ending: Ending::Failed(format!("could not start: {e}")),
                elapsed: started.elapsed(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            };
        }
    };
    let stdout = Capture::start(child.stdout.take());
    let stderr = Capture::start(child.stderr.take());

    let status = wait(&mut child, &tree, run.timeout);
    let elapsed = started.elapsed();
    let ending = match status {
        None => Ending::Failed(format!(
            "timed out after {}",
            format_duration(run.timeout.unwrap_or_default())
        )),
        Some(Err(e)) => Ending::Failed(format!("could not wait: {e}")),
        Some(Ok(s)) => exit_reason(s).map_or(Ending::Passed, Ending::Failed),
    };

    let deadline = Instant::now() + PIPE_GRACE;
    Finished {
        ending,
        elapsed,
        stdout: stdout.finish(deadline),
        stderr: stderr.finish(deadline),
    }
}

/// `None` when it ran past `timeout` and was killed (with all it started).
fn wait(
    child: &mut Child,
    tree: &process_tree::Tree,
    timeout: Option<Duration>,
) -> Option<std::io::Result<ExitStatus>> {
    let Some(timeout) = timeout else {
        return Some(child.wait());
    };
    // A timeout too large to add to the clock (the manifest caps them at a
    // year, but `TestRun::timeout` is public) is no timeout at all.
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return Some(child.wait());
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) => {}
            Err(e) => return Some(Err(e)),
        }
        if Instant::now() >= deadline {
            tree.kill(child);
            let _ = child.wait();
            return None;
        }
        thread::sleep(POLL);
    }
}

/// A pipe read on its own thread into a shared buffer, so what arrived is
/// still there if the pipe never closes.
struct Capture {
    buf: Arc<Mutex<Vec<u8>>>,
    /// Set by `finish`: the reader drops what it reads from then on.
    stop: Arc<AtomicBool>,
    done: mpsc::Receiver<()>,
}

impl Capture {
    fn start<R: Read + Send + 'static>(pipe: Option<R>) -> Capture {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, done) = mpsc::channel();
        if let Some(mut pipe) = pipe {
            let (buf, stop) = (Arc::clone(&buf), Arc::clone(&stop));
            // Detached on purpose: it ends when the last writer closes the
            // pipe, or at its first read after `finish` (it then drops the
            // pipe). A descendant that keeps the pipe open and stays quiet
            // keeps this thread blocked in `read` until it exits.
            thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                while let Ok(n) = pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
                    // Checked under the lock `finish` takes the buffer with,
                    // so nothing is added after it.
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    b.extend_from_slice(&chunk[..n]);
                }
                let _ = tx.send(());
            });
        } else {
            let _ = tx.send(());
        }
        Capture { buf, stop, done }
    }

    /// Waits for the end of the pipe until `deadline`, then returns what was
    /// read and stops the reader from collecting more.
    fn finish(self, deadline: Instant) -> Vec<u8> {
        let wait = deadline.saturating_duration_since(Instant::now());
        let _ = self.done.recv_timeout(wait);
        let mut b = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        self.stop.store(true, Ordering::Release);
        std::mem::take(&mut *b)
    }
}

#[cfg(unix)]
mod process_tree {
    use std::{
        io,
        os::unix::process::CommandExt,
        process::{Child, Command},
    };

    /// The program's process group (it leads its own).
    pub struct Tree(i32);

    /// Starts the program as the leader of a new process group.
    pub fn spawn(cmd: &mut Command) -> io::Result<(Child, Tree)> {
        let child = cmd.process_group(0).spawn()?;
        let tree = Tree(child.id() as i32);
        Ok((child, tree))
    }

    impl Tree {
        pub fn kill(&self, child: &mut Child) {
            // SAFETY: `kill` takes plain integers and touches no memory of
            // ours. A negative pid addresses the process group.
            let rc = unsafe { libc::kill(-self.0, libc::SIGKILL) };
            if rc != 0 {
                let _ = child.kill();
            }
        }
    }
}

#[cfg(windows)]
mod process_tree {
    use std::{
        io,
        mem::{size_of, zeroed},
        os::windows::{
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
            process::CommandExt,
        },
        process::{Child, Command},
        ptr,
    };

    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject, TerminateJobObject,
            },
            Threading::{CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
        },
    };

    /// A job object holding the program and what it starts. Closing it (also
    /// when forge itself dies) kills whatever is still in it.
    pub struct Tree(OwnedHandle);

    /// Starts the program suspended, puts it in a new job object and only then
    /// lets it run, so nothing it starts can be outside the job. If that fails
    /// the program is killed before it ran a single instruction.
    pub fn spawn(cmd: &mut Command) -> io::Result<(Child, Tree)> {
        let mut child = cmd.creation_flags(CREATE_SUSPENDED).spawn()?;
        match contain(&child).and_then(|tree| resume(child.id()).map(|()| tree)) {
            Ok(tree) => Ok((child, tree)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }

    /// A new job object, killing its processes when closed, holding `child`.
    fn contain(child: &Child) -> io::Result<Tree> {
        // SAFETY: plain Win32 call without pointers into our memory.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a handle just created, owned by nothing else.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: the struct is all integers and pointers, for which zero is valid.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` outlives the call and the size passed is its own.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle() as HANDLE,
                JobObjectExtendedLimitInformation,
                ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both handles are live: the job is ours, the child is borrowed.
        let assigned = unsafe {
            AssignProcessToJobObject(
                job.as_raw_handle() as HANDLE,
                child.as_raw_handle() as HANDLE,
            )
        };
        if assigned == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Tree(job))
    }

    /// Resumes the threads of the suspended process `pid`: just its main
    /// thread (`std` does not hand out that handle, so it is looked up).
    fn resume(pid: u32) -> io::Result<()> {
        // SAFETY: plain Win32 call without pointers.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a handle just created, owned by nothing else.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: the struct is all integers, for which zero is valid.
        let mut entry: THREADENTRY32 = unsafe { zeroed() };
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut resumed = false;
        // SAFETY: the snapshot is live and `entry` is a valid, sized struct
        // that outlives the call.
        let mut more =
            unsafe { Thread32First(snapshot.as_raw_handle() as HANDLE, &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                resume_thread(entry.th32ThreadID)?;
                resumed = true;
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snapshot.as_raw_handle() as HANDLE, &mut entry) } != 0;
        }
        if resumed {
            Ok(())
        } else {
            Err(io::Error::other("its main thread was not found"))
        }
    }

    fn resume_thread(id: u32) -> io::Result<()> {
        // SAFETY: plain Win32 call without pointers.
        let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, id) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a handle just opened, owned by nothing else.
        let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: the thread handle is live; it is not used afterwards.
        let before = unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) };
        if before == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    impl Tree {
        pub fn kill(&self, child: &mut Child) {
            // SAFETY: the job handle is live and owned by `self`.
            let ok = unsafe { TerminateJobObject(self.0.as_raw_handle() as HANDLE, 1) };
            if ok == 0 {
                let _ = child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_written_like_the_manifest() {
        let f = |ms| format_duration(Duration::from_millis(ms));
        assert_eq!(f(500), "500ms");
        assert_eq!(f(1500), "1500ms");
        assert_eq!(f(10_000), "10s");
        assert_eq!(f(90_000), "90s");
        assert_eq!(f(120_000), "2m");
        assert_eq!(f(3_600_000), "1h");
        assert_eq!(f(7_200_000), "2h");
        assert_eq!(format_duration(Duration::from_micros(1500)), "0.002s");
    }

    #[test]
    fn lines_have_the_documented_shape() {
        assert_eq!(
            pass_line("engine/unit/pool", Duration::from_millis(123)),
            "PASS engine/unit/pool (0.12s)"
        );
        assert_eq!(pass_line("a", Duration::from_secs(3)), "PASS a (3.00s)");
        assert_eq!(fail_line("scenes", "exit 3"), "FAIL scenes (exit 3)");
    }

    #[test]
    fn the_summary_counts_and_decides() {
        let mut s = Summary::default();
        assert!(s.success());
        s.passed.push("a".into());
        assert_eq!(totals_line(&s), "1 passed, 0 failed");
        s.failed.push(("b".into(), "exit 1".into()));
        assert!(!s.success());
        assert_eq!(totals_line(&s), "1 passed, 1 failed");
    }

    #[test]
    fn captured_output_ends_with_a_newline() {
        let mut out = Vec::new();
        write_captured(&mut out, b"no newline").unwrap();
        write_captured(&mut out, b"").unwrap();
        write_captured(&mut out, b"with\n").unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "no newline\nwith\n");
    }

    #[test]
    fn a_timeout_too_large_for_the_clock_waits_for_the_program() {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "exit 0"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 0"]);
            c
        };
        let (mut child, tree) = process_tree::spawn(&mut cmd).unwrap();
        let status = wait(&mut child, &tree, Some(Duration::MAX));
        assert!(status.unwrap().unwrap().success());
    }

    /// Kills the program when the test ends, passed or not.
    #[cfg(unix)]
    struct KillOnDrop(Child);

    #[cfg(unix)]
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_reader_collects_nothing_after_finish() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "while :; do echo x; sleep 0.01; done"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        let mut prog = KillOnDrop(cmd.spawn().unwrap());
        let capture = Capture::start(prog.0.stdout.take());
        let buf = Arc::clone(&capture.buf);
        thread::sleep(Duration::from_millis(100));
        // The pipe never closes: `finish` gives up at the deadline.
        let got = capture.finish(Instant::now() + Duration::from_millis(100));
        assert!(!got.is_empty());
        assert!(got.iter().all(|&b| b == b'x' || b == b'\n'));
        // The program is still printing; none of it is kept any more.
        thread::sleep(Duration::from_millis(300));
        assert!(buf.lock().unwrap().is_empty(), "the reader kept collecting");
    }
}
