//! The test runner (`forge test` design, "Running"): real tiny programs run
//! through the platform shell, so nothing here needs a compiler.
mod common;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use common::{Fixture, VersionStub};
use forge_build::test_runner::{RunOptions, Summary, TestRun, run_tests, runs_for};

fn opts(jobs: usize) -> RunOptions {
    RunOptions {
        jobs,
        verbose: false,
        extra_args: Vec::new(),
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

#[cfg(windows)]
#[test]
fn a_timeout_kills_the_process_tree() {
    let d = dir();
    let pidfile = d.path().join("child.pid");
    // PowerShell, the program the runner starts, starts a `ping` that
    // outlives the timeout unless it is killed with the tree, and writes the
    // pid of that `ping` down.
    let script = format!(
        "$p = Start-Process ping -ArgumentList '-n','60','127.0.0.1' -PassThru -WindowStyle Hidden; Set-Content -Path '{}' -Value $p.Id; Start-Sleep -Seconds 60",
        pidfile.display()
    );
    let r = TestRun {
        name: "slow".into(),
        program: PathBuf::from("powershell"),
        cwd: d.path().to_path_buf(),
        args: vec!["-NoProfile".into(), "-Command".into(), script],
        timeout: Some(Duration::from_secs(10)),
    };
    let t = Instant::now();
    let (s, out) = run(vec![r], &opts(1));
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    assert_eq!(s.failed.len(), 1, "{out}");
    assert!(out.contains("FAIL slow (timed out after 10s)"), "{out}");

    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("the descendant did not start within the timeout")
        .trim()
        .parse()
        .unwrap();
    // give the system a moment to finish the termination
    let mut gone = false;
    for _ in 0..50 {
        gone = process_is_gone(pid);
        if gone {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !gone {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output();
    }
    assert!(gone, "the descendant (pid {pid}) outlived the timeout");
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
