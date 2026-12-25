//! The handler is process-wide and the second Ctrl-C ends the process, so real
//! signals are raised in a child: this test binary run again, limited to one
//! helper test.
#![cfg(unix)]

use std::{
    ffi::OsStr,
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, ExitStatus, Output, Stdio},
};

use forge_build::interrupt::{self, Interrupt};

/// Set for the child only: the id of the group it is to register.
const PGID: &str = "FORGE_TEST_INTERRUPT_PGID";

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
fn run_helper(
    helper: &str,
    env: &str,
    value: impl AsRef<OsStr>,
    disposition: libc::sighandler_t,
) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", helper, "--nocapture"])
        .env(env, value);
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

/// A process in a group of its own, for a helper to register. It is a child
/// of the test and not of the helper: the helper ends without reaping, and a
/// killed process that nobody reaps looks like a running one.
struct Sleep(Child);

impl Sleep {
    fn start() -> Sleep {
        let child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Sleep(child)
    }

    /// The id of its group, as a helper gets it.
    fn pgid(&self) -> String {
        self.0.id().to_string()
    }

    /// Waits for it: killed, or by itself after its 30 seconds.
    fn wait(mut self) -> ExitStatus {
        self.0.wait().unwrap()
    }
}

impl Drop for Sleep {
    /// Leaves nothing behind a failed test.
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The group the test that runs this helper passed to it.
fn passed_group() -> Option<i32> {
    Some(std::env::var(PGID).ok()?.parse().unwrap())
}

/// Raises `SIGINT`, which the installed handler takes before this returns.
fn press() {
    // SAFETY: `raise` takes a plain integer.
    unsafe { libc::raise(libc::SIGINT) };
}

#[test]
fn a_second_press_kills_the_registered_groups_and_exits_130() {
    let sleep = Sleep::start();
    let child = run_helper(
        "helper_that_presses_twice",
        PGID,
        sleep.pgid(),
        libc::SIG_DFL,
    );
    assert_eq!(child.status.code(), Some(130), "{child:?}");
    assert_eq!(sleep.wait().signal(), Some(libc::SIGKILL));
}

/// Does nothing unless run by the test above.
#[test]
fn helper_that_presses_twice() {
    let Some(pgid) = passed_group() else {
        return;
    };
    interrupt::install().unwrap();
    interrupt::install().unwrap();
    let _registered = interrupt::register_group(pgid);

    assert!(!Interrupt::process().is_set());
    press();
    assert!(Interrupt::process().is_set());
    press();
    panic!("the second press did not end the process");
}

#[test]
fn a_second_press_while_a_test_is_started_ends_forge_once_it_is_registered() {
    let sleep = Sleep::start();
    let helper = "helper_that_is_pressed_while_starting";
    let child = run_helper(helper, PGID, sleep.pgid(), libc::SIG_DFL);
    assert_eq!(child.status.code(), Some(130), "{child:?}");
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(stdout.contains("not registered yet"), "{child:?}");
    assert_eq!(sleep.wait().signal(), Some(libc::SIGKILL));
}

/// Does nothing unless run by the test above.
#[test]
fn helper_that_is_pressed_while_starting() {
    let Some(pgid) = passed_group() else {
        return;
    };
    interrupt::install().unwrap();
    let starting = interrupt::spawning();
    press();
    press();
    // Both presses returned: the program being started has no slot yet.
    println!("not registered yet");
    let _registered = interrupt::register_group(pgid);
    drop(starting);
    panic!("forge did not end once the group was registered");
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
