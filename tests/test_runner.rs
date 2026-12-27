//! The test runner (`forge test` design, "Running"): real tiny programs run
//! through the platform shell, so nothing here needs a compiler.
mod common;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use common::{Fixture, VersionStub};
use forge_build::{
    interrupt::Interrupt,
    test_runner::{ReportFormat, RunOptions, Summary, TestRun, run_tests, runs_for},
};
use serde_json::{Value, json};

fn opts(jobs: usize) -> RunOptions {
    RunOptions {
        jobs,
        verbose: false,
        extra_args: Vec::new(),
        format: ReportFormat::Text,
    }
}

fn run(runs: Vec<TestRun>, opts: &RunOptions) -> (Summary, String) {
    let mut out = Vec::new();
    let summary = run_tests(runs, opts, &mut out);
    (summary, String::from_utf8_lossy(&out).into_owned())
}

#[cfg(unix)]
fn shell(name: &str, script: &str, cwd: &std::path::Path) -> TestRun {
    TestRun {
        name: name.into(),
        program: PathBuf::from("sh"),
        cwd: cwd.to_path_buf(),
        args: vec!["-c".into(), script.into(), "sh".into()],
        timeout: None,
    }
}

#[cfg(windows)]
fn shell(name: &str, script: &str, cwd: &std::path::Path) -> TestRun {
    TestRun {
        name: name.into(),
        program: PathBuf::from("cmd"),
        cwd: cwd.to_path_buf(),
        args: vec!["/C".into(), script.into()],
        timeout: None,
    }
}

fn dir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn a_program_that_exits_0_passes() {
    let d = dir();
    let (s, out) = run(vec![shell("ok", "exit 0", d.path())], &opts(1));
    assert!(s.success());
    assert_eq!(s.passed, ["ok"]);
    assert!(s.failed.is_empty());
    assert!(out.contains("PASS ok ("), "{out}");
    assert!(out.contains("s)\n"), "{out}");
    assert!(out.contains("1 passed, 0 failed"), "{out}");
}

#[test]
fn a_nonzero_exit_fails_with_its_code() {
    let d = dir();
    let (s, out) = run(vec![shell("bad", "exit 3", d.path())], &opts(1));
    assert!(!s.success());
    assert_eq!(s.failed, [("bad".to_string(), "exit 3".to_string())]);
    assert!(out.contains("FAIL bad (exit 3)\n"), "{out}");
    assert!(out.contains("0 passed, 1 failed"), "{out}");
    assert!(out.trim_end().ends_with("bad"), "failed names last: {out}");
}

#[test]
fn a_program_that_cannot_start_fails() {
    let d = dir();
    let r = TestRun {
        name: "ghost".into(),
        program: d.path().join("no-such-program"),
        cwd: d.path().to_path_buf(),
        args: Vec::new(),
        timeout: None,
    };
    let (s, out) = run(vec![r], &opts(1));
    assert!(!s.success());
    assert!(out.contains("FAIL ghost (could not start: "), "{out}");
}

#[cfg(unix)]
#[test]
fn a_signal_is_reported() {
    let d = dir();
    let (s, out) = run(vec![shell("sig", "kill -9 $$", d.path())], &opts(1));
    assert!(!s.success());
    assert!(out.contains("FAIL sig (killed by signal 9)\n"), "{out}");
}

#[cfg(unix)]
#[test]
fn failed_output_follows_its_line_stdout_then_stderr() {
    let d = dir();
    let script = "echo to-err >&2; echo to-out; exit 1";
    let (_, out) = run(vec![shell("bad", script, d.path())], &opts(1));
    let line = out.find("FAIL bad (exit 1)\n").expect(&out);
    let o = out.find("to-out\n").expect(&out);
    let e = out.find("to-err\n").expect(&out);
    assert!(line < o && o < e, "{out}");
}

#[cfg(unix)]
#[test]
fn passing_output_is_shown_only_with_verbose() {
    let d = dir();
    let script = "echo hello-from-test";
    let (_, quiet) = run(vec![shell("ok", script, d.path())], &opts(1));
    assert!(!quiet.contains("hello-from-test"), "{quiet}");
    let verbose = RunOptions {
        verbose: true,
        ..opts(1)
    };
    let (_, loud) = run(vec![shell("ok", script, d.path())], &verbose);
    let line = loud.find("PASS ok (").expect(&loud);
    assert!(
        loud.find("hello-from-test\n").expect(&loud) > line,
        "{loud}"
    );
}

#[cfg(unix)]
#[test]
fn table_args_come_before_extra_args() {
    let d = dir();
    let mut r = shell("args", r#"echo "args=$*""#, d.path());
    r.args.extend(["one".into(), "two words".into()]);
    let verbose = RunOptions {
        verbose: true,
        extra_args: vec!["x".into(), "--y".into()],
        ..opts(1)
    };
    let (s, out) = run(vec![r], &verbose);
    assert!(s.success());
    assert!(out.contains("args=one two words x --y\n"), "{out}");
}

#[cfg(unix)]
#[test]
fn programs_run_in_their_working_directory() {
    let d = dir();
    let verbose = RunOptions {
        verbose: true,
        ..opts(1)
    };
    let (_, out) = run(vec![shell("cwd", "pwd -P", d.path())], &verbose);
    let want = d.path().canonicalize().unwrap();
    assert!(out.contains(&format!("{}\n", want.display())), "{out}");
}

#[cfg(unix)]
#[test]
fn jobs_bound_how_many_run_at_once() {
    let d = dir();
    let two = || {
        vec![
            shell("a", "sleep 1", d.path()),
            shell("b", "sleep 1", d.path()),
        ]
    };
    let t = Instant::now();
    let (s, _) = run(two(), &opts(2));
    let parallel = t.elapsed();
    assert!(s.success());
    assert!(parallel < Duration::from_millis(1800), "{parallel:?}");

    let t = Instant::now();
    let (s, _) = run(two(), &opts(1));
    let serial = t.elapsed();
    assert!(s.success());
    assert!(serial >= Duration::from_millis(2000), "{serial:?}");
}

#[cfg(unix)]
fn survivors(marker: &str) -> Vec<String> {
    let ps = std::process::Command::new("ps")
        .args(["-A", "-o", "args="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter(|l| l.contains(marker) && !l.contains("defunct"))
        .map(String::from)
        .collect()
}

#[cfg(unix)]
#[test]
fn a_timeout_kills_the_whole_process_group() {
    let d = dir();
    let mut r = shell("slow", "sleep 29.137 & sleep 29.137", d.path());
    r.timeout = Some(Duration::from_secs(1));
    let t = Instant::now();
    let (s, out) = run(vec![r], &opts(1));
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(
        s.failed,
        [("slow".to_string(), "timed out after 1s".to_string())]
    );
    assert!(out.contains("FAIL slow (timed out after 1s)\n"), "{out}");
    // nothing from the group is left (give the kernel a moment to reap)
    let mut left = survivors("sleep 29.137");
    for _ in 0..20 {
        if left.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        left = survivors("sleep 29.137");
    }
    assert!(left.is_empty(), "survivors: {left:?}");
}

#[cfg(unix)]
#[test]
fn a_timeout_keeps_what_the_program_printed() {
    let d = dir();
    let mut r = shell("slow", "echo before-the-hang; sleep 29.138", d.path());
    r.timeout = Some(Duration::from_millis(1500));
    let (_, out) = run(vec![r], &opts(1));
    assert!(
        out.contains("FAIL slow (timed out after 1500ms)\n"),
        "{out}"
    );
    assert!(out.contains("before-the-hang\n"), "{out}");
}

#[cfg(unix)]
#[test]
fn a_leftover_child_holding_the_pipe_does_not_hang_a_passing_run() {
    let d = dir();
    let t = Instant::now();
    let (s, _) = run(vec![shell("bg", "sleep 7 & exit 0", d.path())], &opts(1));
    assert!(s.success());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn a_timeout_too_large_for_the_clock_does_not_hang_or_panic() {
    let d = dir();
    let mut r = shell("ok", "exit 0", d.path());
    r.timeout = Some(Duration::MAX);
    let (s, out) = run(vec![r], &opts(1));
    assert!(s.success(), "{out}");
}

#[cfg(unix)]
#[test]
fn a_leftover_logger_does_not_hang_or_flood_a_passing_run() {
    let d = dir();
    let pidfile = d.path().join("logger.pid");
    let script = format!(
        "sh -c 'while :; do echo x; sleep 0.01; done' & echo $! > '{}'",
        pidfile.display()
    );
    let verbose = RunOptions {
        verbose: true,
        ..opts(1)
    };
    let t = Instant::now();
    let (s, out) = run(vec![shell("bg", &script, d.path())], &verbose);
    let took = t.elapsed();
    // The logger is in the test's group, which a passing run leaves alone.
    let pid = std::fs::read_to_string(&pidfile).unwrap();
    let _ = std::process::Command::new("kill").arg(pid.trim()).status();
    assert!(s.success(), "{out}");
    assert!(took < Duration::from_secs(5), "{took:?}");
    // About two seconds of 100 lines a second, not an unbounded stream.
    assert!(out.matches("x\n").count() < 1000, "{} bytes", out.len());
}

/// Whether the process `pid` has ended (or never existed).
#[cfg(windows)]
fn process_is_gone(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return true; // no such process any more
        }
        let gone = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
        CloseHandle(h);
        gone
    }
}

/// The `ping` processes below this test process (children, grandchildren, ...)
/// that exist right now. Only `ping`: other tests of this binary run programs
/// of their own at the same time.
#[cfg(windows)]
fn descendant_pings() -> Vec<u32> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
    };
    let mut all: Vec<(u32, u32, String)> = Vec::new();
    // SAFETY: plain Win32 calls. The struct is all integers and arrays, for
    // which zero is valid, and `dwSize` is set as the API requires; the
    // snapshot handle is closed before returning.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            all.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    let mut family = vec![std::process::id()];
    loop {
        let before = family.len();
        for (pid, parent, _) in &all {
            if family.contains(parent) && !family.contains(pid) {
                family.push(*pid);
            }
        }
        if family.len() == before {
            break;
        }
    }
    all.into_iter()
        .filter(|(pid, _, name)| family.contains(pid) && name.eq_ignore_ascii_case("ping.exe"))
        .map(|(pid, _, _)| pid)
        .collect()
}

#[cfg(windows)]
#[test]
fn a_timeout_kills_the_process_tree() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let d = dir();
    // Two `ping`s below the `cmd` the runner starts: one it waits for and one
    // it does not. Both outlive the timeout unless the whole tree is killed.
    let mut r = shell(
        "slow",
        "start /b ping -n 60 127.0.0.1 >nul & ping -n 60 127.0.0.1 >nul",
        d.path(),
    );
    r.timeout = Some(Duration::from_secs(5));

    // Notes the descendants while the run is in progress.
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut seen: Vec<u32> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                for pid in descendant_pings() {
                    if !seen.contains(&pid) {
                        seen.push(pid);
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            seen
        })
    };
    let t = Instant::now();
    let (s, out) = run(vec![r], &opts(1));
    stop.store(true, Ordering::Relaxed);
    let seen = watcher.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());

    // Give the system a moment to finish the termination, then clean up
    // whatever is left before asserting.
    let mut left = seen.clone();
    for _ in 0..50 {
        left.retain(|&pid| !process_is_gone(pid));
        if left.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    for pid in &left {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output();
    }
    assert_eq!(s.failed.len(), 1, "{out}");
    assert!(out.contains("FAIL slow (timed out after 5s)"), "{out}");
    assert!(!seen.is_empty(), "no `ping` descendant was ever seen");
    assert!(
        left.is_empty(),
        "descendants outlived the timeout: {left:?}"
    );
}

#[test]
fn the_summary_names_every_failed_program() {
    let d = dir();
    let runs = vec![
        shell("one", "exit 0", d.path()),
        shell("two", "exit 1", d.path()),
        shell("three", "exit 2", d.path()),
    ];
    let (s, out) = run(runs, &opts(1));
    assert_eq!(s.passed, ["one"]);
    assert_eq!(s.failed.len(), 2);
    assert!(out.contains("1 passed, 2 failed"), "{out}");
    let tail = &out[out.find("1 passed").unwrap()..];
    assert!(tail.contains("two") && tail.contains("three"), "{tail}");
}

#[test]
fn the_text_report_is_these_bytes() {
    let d = dir();
    std::fs::write(d.path().join("out"), "to-out").unwrap();
    std::fs::write(d.path().join("err"), "to-err").unwrap();
    let script = if cfg!(windows) {
        "type err>&2& type out& exit 1"
    } else {
        "cat err >&2; cat out; exit 1"
    };
    let (_, out) = run(vec![shell("bad", script, d.path())], &opts(1));
    assert_eq!(
        out,
        "FAIL bad (exit 1)\nto-out\nto-err\n\n0 passed, 1 failed\nFailed:\n  bad\n"
    );
}

// ----------------------------------------------------- --message-format json

fn as_json(jobs: usize) -> RunOptions {
    RunOptions {
        format: ReportFormat::Json,
        ..opts(jobs)
    }
}

/// The events of a JSON report: one object on each line.
fn events(out: &str) -> Vec<Value> {
    assert!(out.ends_with('\n'), "{out}");
    out.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// Takes `duration_ms`, which differs from run to run, out of a `finished`
/// event; it must be a whole number.
fn take_duration(event: &mut Value) {
    let duration = event.as_object_mut().unwrap().remove("duration_ms");
    assert!(duration.is_some_and(|d| d.is_u64()), "{event}");
}

mod json_report {
    use super::*;
    use std::io::{self, Write};

    #[test]
    fn every_program_has_a_started_and_a_finished_event() {
        let d = dir();
        let runs = vec![
            shell("good", "echo hello", d.path()),
            shell("bad", "exit 3", d.path()),
        ];
        let (s, out) = run(runs, &as_json(1));
        assert_eq!(s.passed, ["good"]);
        let mut all = events(&out);
        take_duration(&mut all[1]);
        take_duration(&mut all[3]);
        let hello = if cfg!(windows) {
            "hello\r\n"
        } else {
            "hello\n"
        };
        assert_eq!(
            all,
            [
                json!({"event": "started", "name": "good"}),
                // the output of a passed program is there without `--verbose`
                json!({"event": "finished", "name": "good", "result": "passed",
                       "reason": null, "output": hello}),
                json!({"event": "started", "name": "bad"}),
                json!({"event": "finished", "name": "bad", "result": "failed",
                       "reason": "exit 3", "output": ""}),
                json!({"event": "summary", "passed": 1, "failed": 1, "not_run": 0}),
            ]
        );
    }

    #[test]
    fn what_a_program_prints_stays_inside_its_event() {
        let d = dir();
        // newlines, a line that looks like an event and bytes that are not UTF-8
        std::fs::write(
            d.path().join("out"),
            b"{\"event\":\"summary\"}\r\n\xff\xfe\n",
        )
        .unwrap();
        std::fs::write(d.path().join("err"), "to-err").unwrap();
        // stderr is written first, and still comes after stdout
        let script = if cfg!(windows) {
            "type err>&2& type out"
        } else {
            "cat err >&2; cat out"
        };
        let (_, out) = run(vec![shell("noisy", script, d.path())], &as_json(1));
        assert_eq!(out.lines().count(), 3, "{out}");
        assert_eq!(
            events(&out)[1]["output"],
            "{\"event\":\"summary\"}\r\n\u{fffd}\u{fffd}\nto-err"
        );
    }

    #[test]
    fn a_timeout_and_a_program_that_cannot_start_are_failed_events() {
        let d = dir();
        let script = if cfg!(windows) {
            "ping -n 31 127.0.0.1 >nul"
        } else {
            "sleep 30.139"
        };
        let mut slow = shell("slow", script, d.path());
        slow.timeout = Some(Duration::from_secs(1));
        let ghost = TestRun {
            name: "ghost".into(),
            program: d.path().join("no-such-program"),
            cwd: d.path().to_path_buf(),
            args: Vec::new(),
            timeout: None,
        };
        let (_, out) = run(vec![slow, ghost], &as_json(1));
        let all = events(&out);
        assert_eq!(all[1]["result"], "failed");
        assert_eq!(all[1]["reason"], "timed out after 1s");
        assert!(all[1]["duration_ms"].as_u64() >= Some(1000), "{out}");
        assert_eq!(all[2], json!({"event": "started", "name": "ghost"}));
        assert_eq!(all[3]["result"], "failed");
        let why = all[3]["reason"].as_str().unwrap();
        assert!(why.starts_with("could not start: "), "{why}");
    }

    /// Keeps apart what each flush hands on, and makes the file `go` in `dir`
    /// once a `started` event has been flushed.
    struct Reader {
        dir: PathBuf,
        unflushed: Vec<u8>,
        flushed: Vec<String>,
    }

    impl Write for Reader {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.unflushed.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if !self.unflushed.is_empty() {
                let chunk = String::from_utf8(std::mem::take(&mut self.unflushed)).unwrap();
                if chunk.contains(r#""event":"started""#) {
                    std::fs::write(self.dir.join("go"), "")?;
                }
                self.flushed.push(chunk);
            }
            Ok(())
        }
    }

    #[test]
    fn each_event_is_one_flushed_line_sent_while_the_run_goes_on() {
        let d = dir();
        // The program ends only once its `started` event has reached the reader.
        let script = if cfg!(windows) {
            let wait = ":again\r\nif exist go exit 0\r\nping -n 2 127.0.0.1 >nul\r\ngoto again\r\n";
            std::fs::write(d.path().join("wait.bat"), wait).unwrap();
            ".\\wait.bat"
        } else {
            "while [ ! -e go ]; do sleep 0.05; done"
        };
        let mut waits = shell("waits", script, d.path());
        // ends the run, should the event be held back
        waits.timeout = Some(Duration::from_secs(60));
        let mut out = Reader {
            dir: d.path().to_path_buf(),
            unflushed: Vec::new(),
            flushed: Vec::new(),
        };
        let s = run_tests(vec![waits], &as_json(1), &mut out);
        assert_eq!(s.passed, ["waits"], "{:?}", out.flushed);
        assert!(out.unflushed.is_empty());
        assert_eq!(out.flushed.len(), 3, "{:?}", out.flushed);
        for chunk in &out.flushed {
            assert_eq!(chunk.find('\n'), Some(chunk.len() - 1), "{chunk:?}");
        }
    }

    /// A stdout that nobody reads any more.
    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn a_closed_stdout_does_not_stop_the_run() {
        let d = dir();
        let runs = vec![
            shell("a", "exit 0", d.path()),
            shell("b", "exit 0", d.path()),
        ];
        let s = run_tests(runs, &as_json(1), &mut Closed);
        assert_eq!(s.passed, ["a", "b"]);
    }
}

// -------------------------------------------------------------- from a project

const MANIFEST: &str = r#"[workspace]
name = "t"
version = "1"
cxx = "17"

[lib.engine]
sources = ["engine/src/*.cpp"]

[lib.engine.test.unit]
programs = ["engine/tests/*.cpp"]
args = ["--fast", "a b"]
timeout = "2m"

[test.smoke]
sources = ["tests/smoke.cpp"]
"#;

#[test]
fn runs_come_from_the_projects_test_programs() {
    let f = Fixture::new(MANIFEST);
    for file in [
        "engine/src/a.cpp",
        "engine/tests/pool.cpp",
        "engine/tests/vec.cpp",
        "tests/smoke.cpp",
    ] {
        f.touch(file);
    }
    let p = f.load_with(&f.invocation(), &VersionStub).unwrap();

    let names = ["tests-none".to_string()];
    assert!(runs_for(&p, &names).is_err(), "unknown program");

    let names = ["smoke".to_string(), "engine/unit/vec".to_string()];
    let runs = runs_for(&p, &names).unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].name, "smoke");
    assert!(runs[0].args.is_empty());
    assert_eq!(runs[0].timeout, None);
    assert_eq!(runs[1].name, "engine/unit/vec");
    assert_eq!(runs[1].args, ["--fast", "a b"]);
    assert_eq!(runs[1].timeout, Some(Duration::from_secs(120)));
    for r in &runs {
        assert!(r.program.is_absolute(), "{:?}", r.program);
        assert!(r.cwd.is_absolute());
    }
    let unit = runs[1].program.to_string_lossy().replace('\\', "/");
    assert!(unit.contains("/test/engine/unit/vec"), "{unit}");
}

/// `forge test`'s run log: `test.log` holds what the terminal got plus the
/// output of the programs that passed, and `timings.tsv` a row per program.
mod run_log {
    use super::*;
    use forge_build::{
        run_log::{RunHeader, RunLog},
        test_runner::run_tests_logged,
    };
    use std::{fs, path::Path};

    /// Two commands in a row, in the shell of the platform.
    fn then(a: &str, b: &str) -> String {
        format!("{a}{}{b}", if cfg!(windows) { " & " } else { "; " })
    }

    /// Runs with a log below `base`, which the caller keeps alive to read it.
    fn logged(base: &Path, runs: Vec<TestRun>, opts: &RunOptions) -> (Summary, String, RunLog) {
        let log = RunLog::start(base, RunHeader::new("forge test", "debug", "x86_64-linux"));
        let mut out = Vec::new();
        let summary = run_tests_logged(runs, opts, &mut out, &log, &Interrupt::new());
        (summary, String::from_utf8_lossy(&out).into_owned(), log)
    }

    fn read(log: &RunLog, name: &str) -> String {
        fs::read_to_string(log.dir().unwrap().join(name))
            .unwrap()
            .replace("\r\n", "\n")
    }

    #[test]
    fn test_log_has_every_program_with_its_output_even_when_it_passed() {
        let (d, logs) = (dir(), dir());
        let runs = vec![
            shell("good", "echo hello-from-good", d.path()),
            shell("bad", &then("echo hello-from-bad", "exit 3"), d.path()),
        ];
        let (s, terminal, log) = logged(logs.path(), runs, &opts(1));
        assert_eq!(s.passed, ["good"]);

        // The terminal still hides the output of the program that passed.
        assert!(!terminal.contains("hello-from-good"), "{terminal}");
        assert!(terminal.contains("hello-from-bad"), "{terminal}");

        let text = read(&log, "test.log");
        let pass = text.find("PASS good (").expect(&text);
        let good = text.find("hello-from-good").expect(&text);
        let fail = text.find("FAIL bad (exit 3)").expect(&text);
        let bad = text.find("hello-from-bad").expect(&text);
        assert!(pass < good && good < fail && fail < bad, "{text}");
        assert!(text.contains("1 passed, 1 failed"), "{text}");
        assert!(
            text.trim_end().ends_with("bad"),
            "failed names last: {text}"
        );
    }

    #[test]
    fn the_terminal_report_is_the_same_with_or_without_a_log() {
        let d = dir();
        let runs = || {
            vec![
                shell("good", "echo hello", d.path()),
                shell("bad", "exit 2", d.path()),
            ]
        };
        let (_, plain) = run(runs(), &opts(1));
        let logs = dir();
        let (_, with_log, _) = logged(logs.path(), runs(), &opts(1));
        // Only the timings differ.
        let strip = |s: &str| {
            s.lines()
                .map(|l| l.split(" (").next().unwrap_or(l).to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(strip(&plain), strip(&with_log));
    }

    #[test]
    fn a_json_run_logs_the_same_text() {
        let (d, logs) = (dir(), dir());
        let runs = vec![shell("good", "echo hello", d.path())];
        let (_, terminal, log) = logged(logs.path(), runs, &as_json(1));
        assert!(!terminal.contains("PASS"), "{terminal}");

        let text = read(&log, "test.log");
        assert!(text.contains("PASS good ("), "{text}");
        assert!(
            text.ends_with("s)\nhello\n\n1 passed, 0 failed\n"),
            "{text}"
        );
        assert!(read(&log, "timings.tsv").contains("\tgood\tok"));
    }

    #[test]
    fn each_program_adds_a_test_row() {
        let d = dir();
        let runs = vec![
            shell("good", "exit 0", d.path()),
            shell("bad", "exit 1", d.path()),
        ];
        let logs = dir();
        let (_, _, log) = logged(logs.path(), runs, &opts(1));
        let text = read(&log, "timings.tsv");
        let rows: Vec<Vec<&str>> = text
            .lines()
            .skip(1)
            .map(|l| l.split('\t').collect())
            .collect();
        assert_eq!(rows.len(), 2, "{text}");
        let find = |name: &str| rows.iter().find(|r| r[3] == name).unwrap();
        for (name, result) in [("good", "ok"), ("bad", "failed")] {
            let row = find(name);
            assert_eq!(row[2], "test");
            assert_eq!(row[4], result);
            assert!(row[0].parse::<u64>().is_ok() && row[1].parse::<u64>().is_ok());
        }
    }

    #[test]
    fn a_program_that_cannot_start_is_in_the_log() {
        let d = dir();
        let r = TestRun {
            name: "ghost".into(),
            program: d.path().join("no-such-program"),
            cwd: d.path().to_path_buf(),
            args: Vec::new(),
            timeout: None,
        };
        let logs = dir();
        let (_, _, log) = logged(logs.path(), vec![r], &opts(1));
        assert!(read(&log, "test.log").contains("FAIL ghost (could not start: "));
        assert!(read(&log, "timings.tsv").contains("\tghost\tfailed"));
    }

    #[test]
    fn a_log_that_is_off_changes_nothing() {
        let d = dir();
        let mut out = Vec::new();
        let s = run_tests_logged(
            vec![shell("ok", "exit 0", d.path())],
            &opts(1),
            &mut out,
            &RunLog::disabled(),
            &Interrupt::new(),
        );
        assert!(s.success());
    }
}

/// Ctrl-C while the programs run; the flag is set from a test thread.
mod interrupted {
    use super::*;
    use forge_build::{
        run_log::{RunHeader, RunLog},
        test_runner::run_tests_logged,
    };
    use std::{fs, path::Path, thread};

    /// A script that makes `<name>.started`, prints `<name>-output` and then
    /// runs for half a minute.
    fn hang(name: &str) -> String {
        if cfg!(windows) {
            format!("echo {name}-output & echo x> {name}.started & ping -n 31 127.0.0.1 >nul")
        } else {
            format!(
                "echo {name}-output; : > {name}.started; sleep 30.4{}",
                name.len()
            )
        }
    }

    /// A script that only leaves `<name>.started` behind.
    fn mark(name: &str) -> String {
        format!("echo x> {name}.started")
    }

    struct Ran {
        summary: Summary,
        out: String,
        /// From the press to the end of the run.
        stopped_in: Duration,
    }

    /// Runs, pressing Ctrl-C once every program of `after` has started.
    fn press_after(
        dir: &Path,
        runs: Vec<TestRun>,
        opts: &RunOptions,
        log: &RunLog,
        after: &[&str],
    ) -> Ran {
        let interrupt = Interrupt::new();
        let presser = {
            let interrupt = interrupt.clone();
            let markers: Vec<PathBuf> = after
                .iter()
                .map(|n| dir.join(format!("{n}.started")))
                .collect();
            thread::spawn(move || {
                let give_up = Instant::now() + Duration::from_secs(20);
                while !markers.iter().all(|m| m.exists()) && Instant::now() < give_up {
                    thread::sleep(Duration::from_millis(5));
                }
                interrupt.set();
                Instant::now()
            })
        };
        let mut out = Vec::new();
        let summary = run_tests_logged(runs, opts, &mut out, log, &interrupt);
        let pressed = presser.join().unwrap();
        Ran {
            summary,
            out: String::from_utf8_lossy(&out).into_owned(),
            stopped_in: pressed.elapsed(),
        }
    }

    #[test]
    fn a_running_program_is_killed_and_is_not_a_failure() {
        for timeout in [None, Some(Duration::from_secs(60))] {
            let d = dir();
            let mut slow = shell("slow", &hang("slow"), d.path());
            slow.timeout = timeout;
            let ran = press_after(
                d.path(),
                vec![slow],
                &RunOptions {
                    verbose: true,
                    ..opts(1)
                },
                &RunLog::disabled(),
                &["slow"],
            );
            let out = &ran.out;
            assert!(
                ran.stopped_in < Duration::from_secs(10),
                "{timeout:?}: {:?}",
                ran.stopped_in
            );
            assert!(ran.summary.failed.is_empty(), "{timeout:?}: {out}");
            assert!(ran.summary.passed.is_empty(), "{timeout:?}: {out}");
            assert_eq!(ran.summary.interrupted, Some(1), "{timeout:?}");
            assert!(!ran.summary.success());
            // no line for it and none of its output, not even with `-v`
            assert_eq!(
                out, "\nTest run interrupted: 0 passed, 0 failed, 1 not run\n",
                "{timeout:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn everything_the_killed_programs_started_is_gone() {
        let d = dir();
        let script = "sleep 30.517 & : > tree.started; sleep 30.517";
        let ran = press_after(
            d.path(),
            vec![shell("tree", script, d.path())],
            &opts(1),
            &RunLog::disabled(),
            &["tree"],
        );
        // not because the sleeps came to their end
        assert!(
            ran.stopped_in < Duration::from_secs(10),
            "{:?}",
            ran.stopped_in
        );
        let mut left = survivors("sleep 30.517");
        for _ in 0..20 {
            if left.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
            left = survivors("sleep 30.517");
        }
        assert!(left.is_empty(), "survivors: {left:?}");
    }

    #[test]
    fn no_program_starts_after_the_press_and_a_passed_one_stays_passed() {
        let d = dir();
        let runs = vec![
            shell("first", "exit 0", d.path()),
            shell("slow", &hang("slow"), d.path()),
            shell("never", &mark("never"), d.path()),
        ];
        let ran = press_after(d.path(), runs, &opts(1), &RunLog::disabled(), &["slow"]);
        let out = &ran.out;
        assert_eq!(ran.summary.passed, ["first"], "{out}");
        assert!(ran.summary.failed.is_empty(), "{out}");
        assert_eq!(ran.summary.interrupted, Some(2), "{out}");
        assert!(out.contains("PASS first ("), "{out}");
        assert!(
            out.ends_with("\n\nTest run interrupted: 1 passed, 0 failed, 2 not run\n"),
            "{out}"
        );
        assert!(!d.path().join("never.started").exists(), "it started");
    }

    #[test]
    fn every_running_program_is_killed() {
        let d = dir();
        let runs = vec![
            shell("one", &hang("one"), d.path()),
            shell("three", &hang("three"), d.path()),
            shell("never", &mark("never"), d.path()),
        ];
        let ran = press_after(
            d.path(),
            runs,
            &opts(2),
            &RunLog::disabled(),
            &["one", "three"],
        );
        assert!(
            ran.stopped_in < Duration::from_secs(10),
            "{:?}",
            ran.stopped_in
        );
        assert_eq!(ran.summary.interrupted, Some(3), "{}", ran.out);
        assert!(ran.summary.failed.is_empty(), "{}", ran.out);
        assert!(!d.path().join("never.started").exists(), "it started");
    }

    #[test]
    fn nothing_starts_once_interrupted() {
        let d = dir();
        let interrupt = Interrupt::new();
        interrupt.set();
        let runs = vec![
            shell("a", &mark("a"), d.path()),
            shell("b", &mark("b"), d.path()),
        ];
        let mut out = Vec::new();
        let s = run_tests_logged(runs, &opts(2), &mut out, &RunLog::disabled(), &interrupt);
        assert_eq!(s.interrupted, Some(2));
        assert!(!s.success());
        assert!(!d.path().join("a.started").exists());
        assert!(!d.path().join("b.started").exists());
    }

    #[test]
    fn a_stopped_program_has_no_finished_event_and_is_counted_as_not_run() {
        let d = dir();
        let runs = vec![
            shell("first", "exit 0", d.path()),
            shell("slow", &hang("slow"), d.path()),
            shell("never", &mark("never"), d.path()),
        ];
        let ran = press_after(d.path(), runs, &as_json(1), &RunLog::disabled(), &["slow"]);
        let mut all = events(&ran.out);
        take_duration(&mut all[1]);
        assert_eq!(
            all,
            [
                json!({"event": "started", "name": "first"}),
                json!({"event": "finished", "name": "first", "result": "passed",
                       "reason": null, "output": ""}),
                json!({"event": "started", "name": "slow"}),
                json!({"event": "summary", "passed": 1, "failed": 0, "not_run": 2}),
            ]
        );

        // and pressed before anything started, there is only the summary
        let interrupt = Interrupt::new();
        interrupt.set();
        let runs = vec![shell("a", "exit 0", d.path())];
        let mut out = Vec::new();
        run_tests_logged(runs, &as_json(1), &mut out, &RunLog::disabled(), &interrupt);
        assert_eq!(
            events(&String::from_utf8(out).unwrap()),
            [json!({"event": "summary", "passed": 0, "failed": 0, "not_run": 1})]
        );
    }

    #[test]
    fn a_failure_before_the_press_is_still_a_failure() {
        let d = dir();
        let runs = vec![
            shell("bad", "exit 3", d.path()),
            shell("slow", &hang("slow"), d.path()),
        ];
        let ran = press_after(d.path(), runs, &opts(1), &RunLog::disabled(), &["slow"]);
        let out = &ran.out;
        assert_eq!(
            ran.summary.failed,
            [("bad".to_string(), "exit 3".to_string())],
            "{out}"
        );
        assert!(
            out.ends_with(
                "\nTest run interrupted: 0 passed, 1 failed, 1 not run\nFailed:\n  bad\n"
            ),
            "{out}"
        );
    }

    #[test]
    fn the_log_keeps_what_a_killed_program_printed() {
        let (d, logs) = (dir(), dir());
        let log = RunLog::start(
            logs.path(),
            RunHeader::new("forge test", "debug", "x86_64-linux"),
        );
        let runs = vec![
            shell("slow", &hang("slow"), d.path()),
            shell("never", &mark("never"), d.path()),
        ];
        let ran = press_after(d.path(), runs, &opts(1), &log, &["slow"]);
        assert!(!ran.out.contains("slow-output"), "{}", ran.out);

        let read = |name: &str| {
            fs::read_to_string(log.dir().unwrap().join(name))
                .unwrap()
                .replace("\r\n", "\n")
        };
        let text = read("test.log");
        let line = text.find("INTERRUPTED slow\n").expect(&text);
        assert!(text.find("slow-output").expect(&text) > line, "{text}");
        assert!(
            text.contains("Test run interrupted: 0 passed, 0 failed, 2 not run\n"),
            "{text}"
        );
        assert!(!text.contains("FAIL"), "{text}");
        let timings = read("timings.tsv");
        assert!(timings.contains("\tslow\tinterrupted"), "{timings}");
        // a program that never started has no row
        assert!(!timings.contains("never"), "{timings}");
    }
}
