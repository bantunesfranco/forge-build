//! Ctrl-C end to end: the real `forge`, a compiler that takes its time and a
//! real interrupt sent to the process group. Unix: `SIGINT`, as a terminal
//! sends it, and also `SIGINT`, `SIGTERM` and `SIGHUP` sent to forge alone.
//! Windows: Ctrl-Break, which forge takes like Ctrl-C and which, unlike Ctrl-C,
//! can be sent to one process group. And the same stop asked for by closing
//! forge's stdin, with `--interrupt-on-stdin-close`.
mod common;

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use common::{Fixture, exe, in_own_group};

/// How long anything may take before the test gives up: far longer than it
/// needs, for a machine that is busy with the other tests.
const PATIENCE: Duration = Duration::from_secs(120);

/// Called when rustc cannot be run: fails the test rather than let it pass
/// without running, unless `declared`, the value of `FORGE_TEST_NO_RUSTC`, says
/// that there is no rustc to run.
fn skip_without_rustc(error: &io::Error, declared: Option<&OsStr>) {
    assert!(
        declared == Some(OsStr::new("1")),
        "cannot run rustc, which builds this test's compiler: {error} \
         (set FORGE_TEST_NO_RUSTC=1 to skip the tests that need it)"
    );
    eprintln!("skipped: cannot run rustc");
}

/// A project whose bin is compiled by `tests/fixtures/slow_cc.rs` from these
/// sources; `None` where there is declared to be no rustc to build that with
/// (as under Wine).
fn project(sources: &[(&str, &str)]) -> Option<(Fixture, tempfile::TempDir)> {
    let tools = tempfile::tempdir().unwrap();
    let compiler = tools.path().join(exe("slow_cc"));
    let built = Command::new(std::env::var_os("RUSTC").unwrap_or("rustc".into()))
        .args(["--edition", "2024", "-o"])
        .arg(&compiler)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/slow_cc.rs"))
        .status();
    let built = match built {
        Ok(built) => built,
        Err(e) => {
            let declared = std::env::var_os("FORGE_TEST_NO_RUSTC");
            skip_without_rustc(&e, declared.as_deref());
            return None;
        }
    };
    assert!(built.success(), "rustc cannot build the slow compiler");

    let names: Vec<String> = sources.iter().map(|(n, _)| format!("\"{n}\"")).collect();
    let manifest = format!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n[bin.app]\nsources = [{}]\n",
        names.join(", ")
    );
    // forward slashes: the path goes into a TOML string
    let compiler = compiler.to_str().unwrap().replace('\\', "/");
    let f = Fixture::with_toolchain(&manifest, &compiler, &compiler);
    for (name, text) in sources {
        f.write(name, text);
    }
    Some((f, tools))
}

/// A `forge`, mostly `build -j 2`, in a process group of its own, so that an
/// interrupt reaches it and its compilers and not the test run.
struct Forge {
    child: Option<Child>,
    root: PathBuf,
}

impl Forge {
    fn build(f: &Fixture) -> Forge {
        Forge::build_with(f, |_| {})
    }

    /// [`Forge::build`], after `adjust` has had the command.
    fn build_with(f: &Fixture, adjust: impl FnOnce(&mut Command)) -> Forge {
        Forge::start(f, &["build", "-j", "2"], adjust)
    }

    /// `forge <args> --interrupt-on-stdin-close` with a stdin that stays open
    /// until [`Forge::close_stdin`].
    fn watching_stdin(f: &Fixture, args: &[&str]) -> Forge {
        Forge::start(f, args, |command| {
            command
                .arg("--interrupt-on-stdin-close")
                .stdin(Stdio::piped());
        })
    }

    fn start(f: &Fixture, args: &[&str], adjust: impl FnOnce(&mut Command)) -> Forge {
        let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
        command
            .current_dir(&f.root)
            .arg("--toolchain")
            .arg(f.root.join("toolchain.toml"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        in_own_group(&mut command);
        adjust(&mut command);
        Forge {
            child: Some(command.spawn().unwrap()),
            root: f.root.clone(),
        }
    }

    /// Waits until `done`; fails if forge ends first or it takes too long.
    fn wait_until(&mut self, what: &str, mut done: impl FnMut() -> bool) {
        let give_up = Instant::now() + PATIENCE;
        while !done() {
            if let Some(status) = self.status() {
                let out = self.output();
                panic!("forge ended ({status}) before {what}: {out:?}");
            }
            assert!(Instant::now() < give_up, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until `count` compiles are slow ones that are running, and
    /// returns their sources.
    fn wait_for_slow(&mut self, count: usize) -> BTreeSet<String> {
        let root = self.root.clone();
        let mut running = BTreeSet::new();
        self.wait_until("the slow compiles", || {
            running = fs::read_dir(&root)
                .unwrap()
                .filter_map(|entry| {
                    let name = entry.unwrap().file_name().into_string().ok()?;
                    // not one that is still being written
                    let source = name.strip_prefix("started-")?;
                    (!source.ends_with(".new")).then(|| source.to_string())
                })
                .collect();
            running.len() == count
        });
        running
    }

    fn status(&mut self) -> Option<ExitStatus> {
        self.child.as_mut().unwrap().try_wait().unwrap()
    }

    fn interrupt(&self) {
        interrupt_group(self.child.as_ref().unwrap());
    }

    fn close_stdin(&mut self) {
        let stdin = self.child.as_mut().unwrap().stdin.take();
        drop(stdin.expect("stdin is not a pipe"));
    }

    /// `signal` to forge alone, as `kill <pid>` sends it.
    #[cfg(unix)]
    fn signal(&self, signal: libc::c_int) {
        let pid = self.child.as_ref().unwrap().id() as i32;
        // SAFETY: `kill` takes plain integers.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }

    /// Fails if forge ends within the time a signal takes to end it.
    fn assert_stays(&mut self, what: &str) {
        thread::sleep(Duration::from_millis(500));
        assert!(self.status().is_none(), "{what} ended forge");
    }

    /// Waits for forge to end.
    fn wait_for_exit(&mut self) -> ExitStatus {
        let give_up = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.status() {
                return status;
            }
            assert!(Instant::now() < give_up, "forge did not end");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// What forge printed, once it has ended.
    fn output(&mut self) -> Output {
        self.child.take().unwrap().wait_with_output().unwrap()
    }
}

impl Drop for Forge {
    /// Leaves nothing running after a failed test: the compilers end on
    /// `release`.
    fn drop(&mut self) {
        let _ = fs::write(self.root.join("release"), "");
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `SIGINT` to the process group, as a terminal does for Ctrl-C.
#[cfg(unix)]
fn interrupt_group(child: &Child) {
    // SAFETY: `kill` takes plain integers; a negative pid is the group.
    assert_eq!(unsafe { libc::kill(-(child.id() as i32), libc::SIGINT) }, 0);
}

/// Ctrl-Break to the process group: a new group has Ctrl-C switched off.
#[cfg(windows)]
fn interrupt_group(child: &Child) {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    // SAFETY: plain integers; the group's id is that of its first process.
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) };
    assert_ne!(sent, 0, "{}", std::io::Error::last_os_error());
}

/// Whether the process `pid` has ended. One that nothing has reaped yet, a
/// zombie, has: `kill` still finds it, and for good where PID 1 does not reap.
#[cfg(target_os = "linux")]
fn has_ended(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        // the state follows the name, which is in brackets and may hold any
        // character
        Ok(stat) => stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z')),
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

/// As on Linux, asking `ps` for the state.
#[cfg(all(unix, not(target_os = "linux")))]
fn has_ended(pid: i32) -> bool {
    // SAFETY: `kill` takes plain integers; signal 0 only asks whether it is
    // there.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return true;
    }
    let ps = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("cannot run ps");
    String::from_utf8_lossy(&ps.stdout)
        .trim_start()
        .starts_with('Z')
}

#[cfg(unix)]
#[test]
fn a_process_has_ended_before_it_is_reaped() {
    let mut child = Command::new("sleep").arg("600").spawn().unwrap();
    let pid = child.id() as i32;
    assert!(!has_ended(pid));
    child.kill().unwrap();
    let give_up = Instant::now() + PATIENCE;
    while !has_ended(pid) {
        assert!(Instant::now() < give_up, "a zombie counts as running");
        thread::sleep(Duration::from_millis(10));
    }
    child.wait().unwrap();
    assert!(has_ended(pid));
}

/// Waits until the slow compile of `source`, which forge has started, is no
/// more. Nothing here started it, so there is no child to wait for.
#[cfg(unix)]
fn wait_until_gone(root: &Path, source: &str) {
    let pid = fs::read_to_string(root.join(format!("started-{source}"))).unwrap();
    let pid: i32 = pid.trim().parse().unwrap();
    let give_up = Instant::now() + PATIENCE;
    while !has_ended(pid) {
        assert!(
            Instant::now() < give_up,
            "the compile of {source} still runs"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// The number of the signal the waiting compile of `source` got, if any.
#[cfg(unix)]
fn signalled(root: &Path, source: &str) -> Option<i32> {
    let number = fs::read_to_string(root.join(format!("signalled-{source}"))).ok()?;
    Some(number.parse().unwrap())
}

/// What forge says on stderr after a build it was stopped in.
fn kept(count: usize) -> String {
    format!("Build interrupted: kept {count} finished task(s)\n")
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n")
}

/// The `build.log` of the only run so far; empty before there is one.
fn build_log(root: &Path) -> String {
    let Ok(mut runs) = fs::read_dir(root.join("build/debug/logs")) else {
        return String::new();
    };
    runs.next()
        .and_then(|run| fs::read_to_string(run.ok()?.path().join("build.log")).ok())
        .unwrap_or_default()
}

/// What a build that ran to its end compiled.
fn compiled(out: &Output) -> BTreeSet<String> {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("Compiling "))
        .map(str::to_string)
        .collect()
}

#[test]
fn a_missing_rustc_is_skipped_only_where_it_is_declared() {
    let missing = || io::Error::from(io::ErrorKind::NotFound);
    skip_without_rustc(&missing(), Some(OsStr::new("1")));
    for declared in [None, Some(""), Some("0")] {
        let run = || skip_without_rustc(&missing(), declared.map(OsStr::new));
        let panic = std::panic::catch_unwind(run).expect_err("skipped");
        let message = panic.downcast_ref::<String>().unwrap();
        assert!(
            message.starts_with("cannot run rustc") && message.contains("FORGE_TEST_NO_RUSTC=1"),
            "{message}"
        );
    }
}

#[test]
fn an_interrupted_build_keeps_what_finished_and_the_next_one_does_the_rest() {
    // two at a time: once both slow compiles run, the other two have finished
    let sources = ["a.c", "b.c", "c.c", "d.c"].map(|name| (name, "// queued\n"));
    let Some((f, _tools)) = project(&sources) else {
        return;
    };
    let mut forge = Forge::build(&f);
    let unfinished = forge.wait_for_slow(2);
    forge.interrupt();
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(130), "{out:?}");
    assert_eq!(stderr_of(&out), kept(2), "{out:?}");
    #[cfg(unix)]
    for source in &unfinished {
        assert_eq!(signalled(&f.root, source), Some(libc::SIGINT), "{source}");
    }
    let log = build_log(&f.root);
    let last = log.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("== done (") && last.ends_with("s, interrupted)"),
        "{log}"
    );

    f.write("fast", "");
    let rest = compiled(&f.forge(&["build"]));
    assert_eq!(rest, unfinished);
    let out = f.forge(&["build"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Build is up to date"), "{out:?}");
}

/// A signal sent to forge alone reaches no compiler by itself: forge passes it
/// on, so that the running ones stop, and keeps what had finished.
#[cfg(unix)]
fn forge_alone_stops_its_compiles(signal: libc::c_int, code: i32) {
    stops_its_compiles(Forge::build, |forge| forge.signal(signal), signal, code);
}

/// Starts a build with `start` and stops it with `stop`: the running compiles
/// are to get `signal`, and forge is to exit with `code`.
#[cfg(unix)]
fn stops_its_compiles(
    start: impl FnOnce(&Fixture) -> Forge,
    stop: impl FnOnce(&mut Forge),
    signal: libc::c_int,
    code: i32,
) {
    let sources = ["a.c", "b.c", "c.c", "d.c"].map(|name| (name, "// queued\n"));
    let Some((f, _tools)) = project(&sources) else {
        return;
    };
    let mut forge = start(&f);
    let unfinished = forge.wait_for_slow(2);
    stop(&mut forge);
    // the slow ones run far longer than this waits, unless they are stopped
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(code), "{out:?}");
    assert_eq!(stderr_of(&out), kept(2), "{out:?}");
    for source in &unfinished {
        assert_eq!(signalled(&f.root, source), Some(signal), "{source}");
        assert!(!f.root.join(format!("released-{source}")).exists());
    }
    let log = build_log(&f.root);
    let last = log.lines().last().unwrap_or_default();
    assert!(last.ends_with("s, interrupted)"), "{log}");

    f.write("fast", "");
    assert_eq!(compiled(&f.forge(&["build"])), unfinished);
}

#[cfg(unix)]
#[test]
fn a_sigterm_to_forge_alone_stops_its_compiles_and_exits_143() {
    forge_alone_stops_its_compiles(libc::SIGTERM, 143);
}

#[cfg(unix)]
#[test]
fn a_sigint_to_forge_alone_stops_its_compiles_and_exits_130() {
    forge_alone_stops_its_compiles(libc::SIGINT, 130);
}

#[cfg(unix)]
#[test]
fn a_sighup_to_forge_alone_stops_its_compiles_and_exits_129() {
    forge_alone_stops_its_compiles(libc::SIGHUP, 129);
}

/// A project whose `a.c` dies of a signal and whose `b.c` ignores them all,
/// with forge sent a `SIGTERM` that both have had.
#[cfg(unix)]
fn stopping_with_a_stuck_compile() -> Option<(Fixture, tempfile::TempDir, Forge)> {
    let (f, tools) = project(&[("a.c", "// slow\n"), ("b.c", "// stuck\n")])?;
    let mut forge = Forge::build(&f);
    forge.wait_for_slow(2);
    forge.signal(libc::SIGTERM);
    forge.wait_until("the signal to reach both compiles", || {
        signalled(&f.root, "b.c") == Some(libc::SIGTERM)
            && build_log(&f.root).contains(", interrupted)")
    });
    Some((f, tools, forge))
}

/// One request to stop often arrives as two signals: only a second Ctrl-C
/// gives up on what has not ended.
#[cfg(unix)]
#[test]
fn a_second_sigterm_or_sighup_does_not_end_forge() {
    let Some((f, _tools, mut forge)) = stopping_with_a_stuck_compile() else {
        return;
    };
    forge.signal(libc::SIGTERM);
    forge.signal(libc::SIGHUP);
    forge.assert_stays("a second signal");
    f.write("release", "");
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(143), "{out:?}");
    // the one that ignored it finished, and is recorded
    assert_eq!(stderr_of(&out), kept(1), "{out:?}");
    assert!(f.root.join("build/debug/forge.db").exists());
}

#[cfg(unix)]
#[test]
fn only_a_repeated_sigint_ends_forge_at_once_and_kills_its_compiles() {
    let Some((f, _tools, mut forge)) = stopping_with_a_stuck_compile() else {
        return;
    };
    forge.signal(libc::SIGINT);
    forge.assert_stays("the first SIGINT");
    // more than once, should the one above not have been taken yet
    let give_up = Instant::now() + PATIENCE;
    while forge.status().is_none() {
        forge.signal(libc::SIGINT);
        assert!(Instant::now() < give_up, "forge did not end");
        thread::sleep(Duration::from_millis(200));
    }
    let status = forge.wait_for_exit();
    // the code of the first signal
    assert_eq!(status.code(), Some(143), "{status}");
    wait_until_gone(&f.root, "b.c");
    assert!(!f.root.join("released-b.c").exists());
    assert!(!f.root.join("build/debug/forge.db").exists());
    forge.output();
}

/// As under `nohup`: what was ignored when forge started stays ignored.
#[cfg(unix)]
#[test]
fn a_signal_forge_was_started_with_ignored_stops_nothing() {
    use std::os::unix::process::CommandExt;
    let Some((f, _tools)) = project(&[("a.c", "// slow\n")]) else {
        return;
    };
    let mut forge = Forge::build_with(&f, |command| {
        // SAFETY: the closure runs between fork and exec, where `signal` is
        // allowed. It runs after the one that sets the default.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                Ok(())
            });
        }
    });
    forge.wait_for_slow(1);
    forge.signal(libc::SIGHUP);
    forge.assert_stays("an ignored SIGHUP");
    f.write("release", "");
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(0), "{out:?}");
    assert_eq!(signalled(&f.root, "a.c"), None);
}

/// Unix: a project with a CMake dependency, and in `tools` a `cmake` and a
/// `ninja` that are these shell scripts; with them, the `PATH` that finds them.
#[cfg(unix)]
fn cmake_project(
    cmake: &str,
    ninja: &str,
) -> Option<(Fixture, tempfile::TempDir, std::ffi::OsString)> {
    let (f, tools) = project(&[("a.c", "")])?;
    let manifest = fs::read_to_string(f.manifest()).unwrap();
    f.write(
        "project.toml",
        &format!(
            "{manifest}deps = [\"d\"]\n[dependency.d]\npath = \"vendor/d\"\n\
             kind = \"cmake\"\nexpose = {{ target = \"d\" }}\n"
        ),
    );
    f.write("vendor/d/CMakeLists.txt", "");
    let path = scripts(tools.path(), &[("cmake", cmake), ("ninja", ninja)]);
    Some((f, tools, path))
}

/// Unix: puts these shell scripts in `dir`, and gives the `PATH` that finds
/// them first.
#[cfg(unix)]
fn scripts(dir: &Path, tools: &[(&str, &str)]) -> std::ffi::OsString {
    // Written by a shell: a file this process still had open for writing when
    // another test forked could not be run.
    let write = "printf '#!/bin/sh\\n%s\\n' \"$2\" > \"$1\" && chmod +x \"$1\"";
    for (name, body) in tools {
        let written = Command::new("sh")
            .args(["-c", write, "sh", name, body])
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(written.success());
    }
    let mut path = dir.as_os_str().to_owned();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    path
}

/// What a dependency step found is on disk before the next one runs, so that a
/// forge that is killed during that one keeps it.
#[cfg(unix)]
#[test]
fn a_probe_is_saved_before_the_next_one_runs() {
    let Some((f, tools)) = project(&[("a.c", "")]) else {
        return;
    };
    let manifest = fs::read_to_string(f.manifest()).unwrap();
    f.write(
        "project.toml",
        &format!(
            "{manifest}deps = [\"one\", \"two\"]\n\
             [dependency.one]\nkind = \"system\"\nfind = \"one\"\n\
             [dependency.two]\nkind = \"system\"\nfind = \"two\"\n"
        ),
    );
    // A `pkg-config` that finds `one` and is slow about `two`.
    let dir = tools.path().to_str().unwrap();
    let marker = f.root.join("started-two");
    let marker = marker.to_str().unwrap();
    let pkg_config = format!(
        "for last; do :; done
        if [ \"$last\" = two ]; then
            echo $$ > '{marker}.new' && mv '{marker}.new' '{marker}' && exec sleep 300
        fi
        case \"$*\" in
            *pc_path* | *pcfiledir*) echo '{dir}' ;;
            *--cflags*) echo '-I{dir} -lz' ;;
        esac"
    );
    // a probe is only recorded with the files that would show it out of date
    fs::write(tools.path().join("one.pc"), "").unwrap();
    let path = scripts(tools.path(), &[("pkg-config", &pkg_config)]);
    let mut forge = Forge::build_with(&f, |command| {
        command.env("PATH", path);
    });
    forge.wait_for_slow(1);
    assert!(f.root.join("build/debug/deps.db").exists());
    forge.signal(libc::SIGTERM);
    assert_eq!(forge.wait_for_exit().code(), Some(143));
    forge.output();
}

/// Whoever sends `SIGTERM` may send `SIGKILL` soon after, as `docker stop`
/// does: what had finished is on disk by then.
#[cfg(unix)]
#[test]
fn a_forge_killed_while_it_stops_keeps_what_had_finished() {
    let sources = [
        ("a.c", "// queued\n"),
        ("b.c", "// queued\n"),
        ("c.c", "// stuck\n"),
    ];
    let Some((f, _tools)) = project(&sources) else {
        return;
    };
    let mut forge = Forge::build(&f);
    forge.wait_for_slow(1);
    forge.wait_until("two finished compiles", || {
        build_log(&f.root).matches(", ok)").count() == 2
    });
    forge.signal(libc::SIGTERM);
    let db = f.root.join("build/debug/forge.db");
    forge.wait_until("the records to be saved", || db.exists());
    forge.signal(libc::SIGKILL);
    assert_eq!(forge.wait_for_exit().code(), None);
    forge.output();

    // the stuck compile outlived forge
    f.write("release", "");
    wait_until_gone(&f.root, "c.c");
    f.write("fast", "");
    let rest = compiled(&f.forge(&["build"]));
    assert_eq!(rest, BTreeSet::from(["c.c".to_string()]));
}

/// What the dependency code starts is signalled like what the build starts.
#[cfg(unix)]
#[test]
fn a_sigterm_to_forge_alone_stops_a_running_cmake() {
    let cmake = "if [ \"$1\" = --version ]; then echo 'cmake version 3.28.0'; exit; fi
        echo $$ > started-cmake.new && mv started-cmake.new started-cmake
        exec sleep 300";
    let Some((f, _tools, path)) = cmake_project(cmake, "exit 1") else {
        return;
    };
    let mut forge = Forge::build_with(&f, |command| {
        command.env("PATH", path);
    });
    forge.wait_for_slow(1);
    forge.signal(libc::SIGTERM);
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(143), "{out:?}");
    assert_eq!(stderr_of(&out), kept(0), "{out:?}");
    wait_until_gone(&f.root, "cmake");
}

/// Unix: `ninja` and `cmake` are scripts, and the `ninja` one dies of a
/// `SIGINT` as it would of the terminal's, before forge's handler has run.
#[cfg(unix)]
#[test]
fn no_cmake_starts_after_a_ninja_probe_that_ctrl_c_ended() {
    // A shell cannot take back a `SIGINT` that it inherited as ignored.
    // SAFETY: zero is valid for the struct; no new action is passed.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: `current` is ours to write.
    let rc = unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut current) };
    if rc == 0 && current.sa_sigaction == libc::SIG_IGN {
        eprintln!("skipped: SIGINT is ignored");
        return;
    }
    let ran = "cmake-ran";
    let Some((f, _tools, path)) = cmake_project(&format!(": > {ran}"), "kill -INT $$") else {
        return;
    };

    let out = Command::new(env!("CARGO_BIN_EXE_forge"))
        .current_dir(&f.root)
        .arg("--toolchain")
        .arg(f.root.join("toolchain.toml"))
        .arg("build")
        .env("PATH", path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    assert!(!f.root.join(ran).exists(), "{out:?}");
}

#[cfg(unix)]
#[test]
fn closing_stdin_signals_the_compiles_as_a_sigint_to_forge_alone_does() {
    stops_its_compiles(
        |f| Forge::watching_stdin(f, &["build", "-j", "2"]),
        Forge::close_stdin,
        libc::SIGINT,
        130,
    );
}

/// The two compiles that run when stdin closes go on: Windows has no signal to
/// stop them with, and on Unix they ignore it.
#[test]
fn closing_stdin_saves_what_finished_at_once_and_starts_nothing_more() {
    // two at a time: two finish, two are stuck, the fifth waits for its turn
    let sources = ["a.c", "b.c", "c.c", "d.c", "e.c"].map(|name| (name, "// queued stuck\n"));
    let Some((f, _tools)) = project(&sources) else {
        return;
    };
    let mut forge = Forge::watching_stdin(&f, &["build", "-j", "2"]);
    let running = forge.wait_for_slow(2);
    let db = f.root.join("build/debug/forge.db");
    assert!(!db.exists());
    forge.close_stdin();
    // while both compiles still run
    forge.wait_until("the records to be saved", || db.exists());
    #[cfg(unix)]
    forge.wait_until("the signal to reach both compiles", || {
        running
            .iter()
            .all(|source| signalled(&f.root, source) == Some(libc::SIGINT))
    });
    f.write("release", "");
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(130), "{out:?}");
    assert_eq!(stderr_of(&out), kept(4), "{out:?}");
    for source in &running {
        assert!(f.root.join(format!("released-{source}")).exists());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let rest = compiled(&f.forge(&["build"]));
    assert_eq!(rest.len(), 1, "{rest:?}");
    let started = |source| stdout.contains(&format!("Compiling {source}"));
    assert!(!rest.iter().any(started), "{rest:?} {out:?}");
}

/// Also shows that the thread which reads stdin does not keep forge running,
/// and that a compiler gets none of it: the slow one reads its own to the end.
#[test]
fn a_build_whose_stdin_stays_open_finishes_normally() {
    let Some((f, _tools)) = project(&[("a.c", "// slow\n")]) else {
        return;
    };
    let mut forge = Forge::watching_stdin(&f, &["build"]);
    forge.wait_for_slow(1);
    // what arrives is not the end
    let stdin = forge.child.as_mut().unwrap().stdin.as_mut().unwrap();
    stdin.write_all(b"stop\n\x03\x04").unwrap();
    forge.assert_stays("input on stdin");
    f.write("release", "");
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(0), "{out:?}");
    assert_eq!(compiled(&out), BTreeSet::from(["a.c".to_string()]));
}

#[test]
fn closing_stdin_kills_a_running_test() {
    let Some((f, _tools)) = project(&[("a.c", ""), ("t.c", "")]) else {
        return;
    };
    f.write(
        "project.toml",
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n[test.hang]\nsources = [\"t.c\"]\n",
    );
    let mut forge = Forge::watching_stdin(&f, &["test"]);
    forge.wait_for_slow(1);
    forge.close_stdin();
    // the test runs until it is released, so forge ends only by killing it
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(130), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Test run interrupted: 0 passed, 0 failed, 1 not run"),
        "{out:?}"
    );
    assert!(!f.root.join("released-test").exists());
}

/// What an editor runs: each event can be read while the run goes on.
#[test]
fn a_json_test_run_says_what_started_while_it_runs() {
    let Some((f, _tools)) = project(&[("a.c", ""), ("t.c", "")]) else {
        return;
    };
    f.write(
        "project.toml",
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n[test.hang]\nsources = [\"t.c\"]\n",
    );
    let mut forge = Forge::watching_stdin(&f, &["test", "--message-format", "json"]);
    let stdout = forge.child.as_mut().unwrap().stdout.take().unwrap();
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let _ = sender.send(line.unwrap());
        }
    });
    // the test runs until it is released or killed
    let line = lines.recv_timeout(PATIENCE).expect("no event");
    assert_eq!(line, r#"{"event":"started","name":"hang"}"#);
    forge.close_stdin();
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(130), "{out:?}");
    assert_eq!(
        lines.iter().collect::<Vec<_>>(),
        [r#"{"event":"summary","passed":0,"failed":0,"not_run":1}"#]
    );
}

#[test]
fn without_the_flag_a_closed_stdin_changes_nothing() {
    let Some((f, _tools)) = project(&[("a.c", "// slow\n")]) else {
        return;
    };
    let mut forge = Forge::build_with(&f, |command| {
        command.stdin(Stdio::piped());
    });
    forge.wait_for_slow(1);
    forge.close_stdin();
    forge.assert_stays("a closed stdin");
    f.write("release", "");
    let status = forge.wait_for_exit();
    let out = forge.output();
    assert_eq!(status.code(), Some(0), "{out:?}");
    assert_eq!(compiled(&out), BTreeSet::from(["a.c".to_string()]));
}

#[test]
fn a_second_interrupt_ends_forge_while_a_compile_ignores_the_first() {
    let Some((f, _tools)) = project(&[("a.c", "// slow\n"), ("b.c", "// stuck\n")]) else {
        return;
    };
    let mut forge = Forge::build(&f);
    forge.wait_for_slow(2);
    forge.interrupt();
    // forge has taken the first one once it has logged the compile it ended
    forge.wait_until("the first interrupt", || {
        build_log(&f.root).contains(", interrupted)")
    });
    assert!(forge.status().is_none(), "one interrupt ended forge");
    forge.interrupt();
    let status = forge.wait_for_exit();
    assert_eq!(status.code(), Some(130), "{status}");
    // forge did not wait for the stuck compile; nothing had finished, so
    // nothing was saved
    assert!(!f.root.join("released-b.c").exists());
    assert!(!f.root.join("build/debug/forge.db").exists());

    // Unix: it was killed, as nothing else would have stopped it.
    #[cfg(unix)]
    wait_until_gone(&f.root, "b.c");
    // Windows: it goes on. Let it end before reading forge's output, as it
    // holds forge's pipes open. Then the directory can be removed.
    #[cfg(windows)]
    {
        f.write("release", "");
        let give_up = Instant::now() + PATIENCE;
        while !f.root.join("released-b.c").exists() {
            assert!(Instant::now() < give_up, "the stuck compile is gone");
            thread::sleep(Duration::from_millis(10));
        }
    }
    forge.output();
}
