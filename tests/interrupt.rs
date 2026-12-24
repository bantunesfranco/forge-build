//! The second Ctrl-C ends the process, so it is pressed in a child: this test
//! binary run again, limited to the helper test.
#![cfg(unix)]

use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use forge_build::interrupt::{self, Interrupt};

/// Set for the child only: where it writes the id of the group it registered.
const PGID_FILE: &str = "FORGE_TEST_INTERRUPT_PGID_FILE";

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
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_that_presses_twice", "--nocapture"])
        .env(PGID_FILE, &file)
        .output()
        .unwrap();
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
