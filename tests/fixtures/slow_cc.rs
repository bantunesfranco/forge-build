//! The compiler and linker of `tests/interrupt_cli.rs`, which builds it with
//! rustc: it has to die of Ctrl-C, or ignore it, on Unix and on Windows. It
//! writes whatever output it is asked for. A source that says `slow` or
//! `stuck` keeps it running until the file `release` appears, a `stuck` one
//! through Ctrl-C too, and on Unix through `SIGTERM` and `SIGHUP`. A waiting
//! one on Unix leaves the number of the signal it gets in `signalled-<source>`.
//! Of the sources that say `queued`, the first two to be compiled finish and
//! the later ones are slow, or stuck if they say that too. While the file
//! `fast` exists nothing waits. What it links is a copy of itself: run with no
//! arguments, as `forge test` runs a program, it waits like a `slow` compile of
//! `test`.

use std::{
    env, fs,
    io::{self, Read},
    path::Path,
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};

fn main() {
    // forge gives what it starts no input. An inherited stdin that is still
    // open would keep this from going on.
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        wait("test", false);
        return;
    }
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
        let queued = text.contains("queued");
        let first_queued = queued && one_of_two();
        let slow = !first_queued && (stuck || queued || text.contains("slow"));
        if slow && !Path::new("fast").exists() {
            wait(source, stuck);
        }
        let depfile = after("-MF").expect("no -MF");
        fs::write(depfile, format!("{output}: {source}\n")).unwrap();
        fs::write(output, "").unwrap();
    } else {
        fs::copy(env::current_exe().unwrap(), output).unwrap();
    }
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
    #[cfg(unix)]
    watch_signals();
    #[cfg(windows)]
    if stuck {
        ignore_ctrl_c();
    }
    mark(
        &format!("started-{source}"),
        &std::process::id().to_string(),
    );
    let give_up = Instant::now() + Duration::from_secs(300);
    while !Path::new("release").exists() {
        assert!(Instant::now() < give_up, "never released");
        thread::sleep(Duration::from_millis(10));
        #[cfg(unix)]
        take_signal(source, stuck);
    }
    fs::write(format!("released-{source}"), "").unwrap();
}

/// Writes `name`, which is whole from the moment it is there.
fn mark(name: &str, contents: &str) {
    let new = format!("{name}.new");
    fs::write(&new, contents).unwrap();
    fs::rename(new, name).unwrap();
}

/// The signal that has come and is not yet dealt with; 0 if none has.
#[cfg(unix)]
static SIGNAL: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
unsafe extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn raise(signum: i32) -> i32;
}

/// Catches `SIGHUP`, `SIGINT` and `SIGTERM`.
#[cfg(unix)]
fn watch_signals() {
    extern "C" fn note(signum: i32) {
        SIGNAL.store(signum, Ordering::SeqCst);
    }
    for signum in [1, 2, 15] {
        // SAFETY: the handler has the signature `signal` asks for, lives as
        // long as the program and only stores to an atomic.
        unsafe { signal(signum, note as extern "C" fn(i32) as usize) };
    }
}

/// Records the signal that came, then dies of it, unless it is `stuck`.
#[cfg(unix)]
fn take_signal(source: &str, stuck: bool) {
    let signum = SIGNAL.swap(0, Ordering::SeqCst);
    if signum == 0 {
        return;
    }
    mark(&format!("signalled-{source}"), &signum.to_string());
    if !stuck {
        const SIG_DFL: usize = 0;
        // SAFETY: plain integers; the default action runs no code of ours.
        unsafe {
            signal(signum, SIG_DFL);
            raise(signum);
        }
    }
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
