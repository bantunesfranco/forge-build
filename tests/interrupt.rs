//! The handler is process-wide and the second Ctrl-C ends the process, so real
//! signals are raised in a child: this test binary run again, limited to one
//! helper test.
#![cfg(unix)]

use std::{
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use forge_build::interrupt::{self, Interrupt};

/// Set for the child only: where it writes the id of the group it registered.
const PGID_FILE: &str = "FORGE_TEST_INTERRUPT_PGID_FILE";

/// Set for the child that starts with `SIGINT` ignored: the file it creates
/// once it has checked that the ignore was kept.
const IGNORED_FILE: &str = "FORGE_TEST_INTERRUPT_IGNORED_FILE";

/// Set for the child that gives the handler up again: the file it creates
/// just before the press that is to end it.
const RESTORED_FILE: &str = "FORGE_TEST_INTERRUPT_RESTORED_FILE";

/// What `SIGINT` does in this process.
fn sigint_action() -> libc::sighandler_t {
    // SAFETY: the struct is integers, a signal set and an optional pointer,
    // for all of which zero is valid.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: no new action is passed and `current` is ours to write.
    let rc = unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut current) };
    assert_eq!(rc, 0);
    current.sa_sigaction
}

/// Runs `helper` alone in a child that starts with `SIGINT` set to
/// `disposition`, whatever this process inherited.
fn run_helper(helper: &str, env: &str, file: &Path, disposition: libc::sighandler_t) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", helper, "--nocapture"])
        .env(env, file);
    // SAFETY: the closure runs between fork and exec, where only
    // async-signal-safe calls are allowed; `signal` is one.
    unsafe {
        command.pre_exec(move || {
            if libc::signal(libc::SIGINT, disposition) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.output().unwrap()
}

/// Whether any process of the group is left.
fn group_exists(pgid: i32) -> bool {
    // SAFETY: `kill` takes plain integers; signal 0 only checks for existence.
    let rc = unsafe { libc::kill(-pgid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[test]
fn a_second_press_kills_the_registered_groups_and_exits_130() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pgid");
    let child = run_helper("helper_that_presses_twice", PGID_FILE, &file, libc::SIG_DFL);
    let pgid: i32 = std::fs::read_to_string(&file).unwrap().parse().unwrap();

    // Killed, the group lingers until whoever adopted it has reaped it.
    let deadline = Instant::now() + Duration::from_secs(5);
    while group_exists(pgid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let left = group_exists(pgid);
    if left {
        // SAFETY: as above; do not leave the group behind a failed test.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    assert_eq!(child.status.code(), Some(130), "{child:?}");
    assert!(!left, "the registered group outlived the second press");
}

/// Does nothing unless run by the test above.
#[test]
fn helper_that_presses_twice() {
    let Some(file) = std::env::var_os(PGID_FILE) else {
        return;
    };
    interrupt::install().unwrap();
    interrupt::install().unwrap();
    let mut sleep = Command::new("sleep")
        .arg("30")
        .process_group(0)
        // Not the parent's pipes: a survivor would hold them open.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pgid = sleep.id() as i32;
    let _registered = interrupt::register_group(pgid);
    std::fs::write(file, pgid.to_string()).unwrap();

    assert!(!Interrupt::process().is_set());
    // SAFETY: `raise` takes a plain integer; the handler installed above runs
    // on this thread before it returns.
    unsafe { libc::raise(libc::SIGINT) };
    assert!(Interrupt::process().is_set());
    assert!(group_exists(pgid), "the first press killed the group");
    // SAFETY: as above.
    unsafe { libc::raise(libc::SIGINT) };
    // Only reached if that press did not end the process.
    let _ = sleep.kill();
    let _ = sleep.wait();
    panic!("the second press did not end the process");
}

#[test]
fn an_inherited_ignore_of_sigint_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("kept");
    let child = run_helper(
        "helper_that_inherits_an_ignore",
        IGNORED_FILE,
        &file,
        libc::SIG_IGN,
    );
    assert!(child.status.success(), "{child:?}");
    assert!(file.exists(), "the helper did not run: {child:?}");
}

/// Does nothing unless run by the test above.
#[test]
fn helper_that_inherits_an_ignore() {
    let Some(file) = std::env::var_os(IGNORED_FILE) else {
        return;
    };
    interrupt::install().unwrap();
    interrupt::install().unwrap();
    interrupt::restore_default().unwrap();
    // SAFETY: `raise` takes a plain integer. An ignored signal does nothing,
    // and a handled one runs the handler on this thread before it returns.
    unsafe { libc::raise(libc::SIGINT) };
    // SAFETY: as above; a handler would take this one for the second press.
    unsafe { libc::raise(libc::SIGINT) };
    assert!(!Interrupt::process().is_set());
    assert_eq!(sigint_action(), libc::SIG_IGN);
    std::fs::write(file, "").unwrap();
}

#[test]
fn after_restoring_the_default_a_press_ends_the_process() {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("restored");
    let child = run_helper(
        "helper_that_restores_the_default",
        RESTORED_FILE,
        &file,
        libc::SIG_DFL,
    );
    assert!(file.exists(), "the helper did not get there: {child:?}");
    assert_eq!(child.status.signal(), Some(libc::SIGINT), "{child:?}");
}

/// Does nothing unless run by the test above.
#[test]
fn helper_that_restores_the_default() {
    let Some(file) = std::env::var_os(RESTORED_FILE) else {
        return;
    };
    interrupt::install().unwrap();
    assert_ne!(sigint_action(), libc::SIG_DFL);
    interrupt::restore_default().unwrap();
    assert_eq!(sigint_action(), libc::SIG_DFL);
    std::fs::write(file, "").unwrap();
    // SAFETY: `raise` takes a plain integer.
    unsafe { libc::raise(libc::SIGINT) };
    panic!("the press did not end the process");
}
