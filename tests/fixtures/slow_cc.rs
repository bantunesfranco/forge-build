//! The compiler and linker of `tests/interrupt_cli.rs`, which builds it with
//! rustc: it has to die of Ctrl-C, or ignore it, on Unix and on Windows. It
//! writes whatever output it is asked for. A source that says `slow` or
//! `stuck` keeps it running until the file `release` appears, a `stuck` one
//! through Ctrl-C too. Of the sources that say `queued`, the first two to be
//! compiled finish and the later ones are slow. While the file `fast` exists
//! nothing waits.

use std::{
    env, fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("gcc (GCC) 13.2.0");
        return;
    }
    let after = |flag: &str| {
        let at = args.iter().position(|a| a == flag)?;
        args.get(at + 1)
    };
    let output = after("-o").expect("no -o");
    if let Some(source) = after("-c") {
        let text = fs::read_to_string(source).unwrap();
        let stuck = text.contains("stuck");
        let slow = stuck || text.contains("slow") || (text.contains("queued") && !one_of_two());
        if slow && !Path::new("fast").exists() {
            wait(source, stuck);
        }
        let depfile = after("-MF").expect("no -MF");
        fs::write(depfile, format!("{output}: {source}\n")).unwrap();
    }
    fs::write(output, "").unwrap();
}

/// Takes one of two places, if one is free; creating a directory does that in
/// one step.
fn one_of_two() -> bool {
    ["first", "second"]
        .iter()
        .any(|place| fs::create_dir(place).is_ok())
}

/// Marks that it runs, then waits for `release`. It gives up in the end, so
/// that a failed test leaves no process behind for good.
fn wait(source: &str, stuck: bool) {
    if stuck {
        ignore_ctrl_c();
    }
    // With the process id, and whole from the moment it is there.
    let marker = format!("started-{source}");
    fs::write(format!("{marker}.new"), std::process::id().to_string()).unwrap();
    fs::rename(format!("{marker}.new"), marker).unwrap();
    let give_up = Instant::now() + Duration::from_secs(300);
    while !Path::new("release").exists() {
        assert!(Instant::now() < give_up, "never released");
        thread::sleep(Duration::from_millis(10));
    }
    fs::write(format!("released-{source}"), "").unwrap();
}

#[cfg(unix)]
fn ignore_ctrl_c() {
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    const SIGINT: i32 = 2;
    const SIG_IGN: usize = 1;
    // SAFETY: plain integers; ignoring a signal runs no code of ours.
    unsafe { signal(SIGINT, SIG_IGN) };
}

#[cfg(windows)]
fn ignore_ctrl_c() {
    type Handler = unsafe extern "system" fn(u32) -> i32;
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<Handler>, add: i32) -> i32;
    }
    /// Says the event is handled, so the process is not ended.
    unsafe extern "system" fn handled(_event: u32) -> i32 {
        1
    }
    // SAFETY: the handler has the signature the API asks for and lives as
    // long as the program.
    assert_ne!(unsafe { SetConsoleCtrlHandler(Some(handled), 1) }, 0);
}
