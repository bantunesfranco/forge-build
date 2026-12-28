//! Ctrl-C (`docs/superpowers/specs/2026-12-25-ctrl-c-design.md`), and on Unix
//! `SIGTERM` and `SIGHUP`. The first signal sets a flag that the loops which
//! start work read through an [`Interrupt`], and is sent on to the processes
//! forge has started: one sent to forge alone would not reach them. A second
//! `SIGINT` kills them, the test programs with all theirs, and ends forge. A
//! second `SIGTERM` or `SIGHUP` is ignored, as one request to stop often arrives
//! as two signals. forge exits with 128 plus the number of the first signal.
//! While a [`PassThrough`] guard is alive a signal only sets the flag. Nothing
//! changes until [`install`] is called, nor then for a signal that forge was
//! started with ignored.
//!
//! A caller that cannot send forge a signal can have it watch an input
//! instead ([`set_on_eof`]), whose end stops it as a first `SIGINT` would.
//!
//! On Windows the console sends these events to every process that shares it,
//! so none is passed on. The closing of the console and a shutdown set the flag
//! as Ctrl-C does, but never end forge at once.
//!
//! On Unix the handler runs in signal context, so everything it reaches is
//! limited to atomics, `kill` and `_exit`: no allocation, lock or output.

use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
    },
    thread,
};

use crate::executor::exit_signal;

/// The exit code of a forge that `SIGINT` interrupted, or that was stopped
/// with no signal to go by: what shells report for `SIGINT`.
pub const EXIT_CODE: i32 = 130;

/// The exit code Windows gives a process that Ctrl-C ended.
pub const STATUS_CONTROL_C_EXIT: i32 = 0xC000_013A_u32 as i32;

/// The number of `SIGINT`, the same on every Unix.
const SIGINT: i32 = 2;

/// Whether a process that ended with exit `code`, or (Unix) by `signal`, was
/// stopped by Ctrl-C.
pub fn ended_by_ctrl_c(code: Option<i32>, signal: Option<i32>) -> bool {
    signal == Some(SIGINT) || code == Some(STATUS_CONTROL_C_EXIT)
}

/// For tests that need a child to die of `SIGINT`: children inherit an ignore.
#[cfg(all(test, unix))]
pub(crate) fn sigint_is_ignored() -> bool {
    // SAFETY: the struct is integers, a signal set and an optional pointer,
    // for all of which zero is valid; no new action is passed.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: `current` is ours to write.
    let rc = unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut current) };
    rc == 0 && current.sa_sigaction == libc::SIG_IGN
}

/// The registered process groups, for the tests of what registers them.
#[cfg(all(test, unix))]
pub(crate) fn registered_groups() -> Vec<i32> {
    let mut found = Vec::new();
    PROCESSES.groups.for_each(|pgid| found.push(pgid));
    found
}

/// The recorded child processes, for the tests of what records them.
#[cfg(all(test, unix))]
pub(crate) fn recorded_children() -> Vec<i32> {
    let mut found = Vec::new();
    PROCESSES.children.for_each(|pid| found.push(pid));
    found
}

/// What the signals that one flag has had come to. [`Interrupt::set`] is not
/// one.
#[derive(Debug)]
struct State {
    interrupted: AtomicBool,
    /// The number of the first signal; 0 before there is one.
    first: AtomicI32,
    /// Whether there was a `SIGINT`: the next one ends forge.
    sigint: AtomicBool,
    /// How many [`PassThrough`] guards are alive.
    pass_through: AtomicUsize,
}

impl State {
    const fn new() -> State {
        State {
            interrupted: AtomicBool::new(false),
            first: AtomicI32::new(0),
            sigint: AtomicBool::new(false),
            pass_through: AtomicUsize::new(0),
        }
    }

    fn receive(&self, signal: i32) -> Press {
        if self.pass_through.load(Ordering::SeqCst) > 0 {
            self.interrupted.store(true, Ordering::SeqCst);
            return Press::PassedThrough;
        }
        let first = self
            .first
            .compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        // After the number, so that whoever sees the flag sees it too.
        self.interrupted.store(true, Ordering::SeqCst);
        if signal == SIGINT && self.sigint.swap(true, Ordering::SeqCst) {
            Press::Second
        } else if first {
            Press::First
        } else {
            Press::Ignored
        }
    }

    /// The end of a watched input: the first `SIGINT` if no signal has come,
    /// and else nothing, so that it is never the second press. True if it was
    /// taken as the first.
    fn end_of_input(&self) -> bool {
        // In one step, against a signal that arrives now.
        let first = self
            .first
            .compare_exchange(0, SIGINT, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        if first {
            // Before the flag: whoever sees that may press Ctrl-C at once, and
            // theirs has to count as the second.
            self.sigint.store(true, Ordering::SeqCst);
            self.interrupted.store(true, Ordering::SeqCst);
        }
        first
    }

    fn exit_code(&self) -> i32 {
        match self.first.load(Ordering::SeqCst) {
            0 => EXIT_CODE,
            signal => 128 + signal,
        }
    }
}

/// The flag the installed handler sets.
static PROCESS: State = State::new();

/// What a signal did: a press of Ctrl-C, or on Unix a `SIGTERM` or `SIGHUP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// A [`PassThrough`] guard is alive: it set the flag, and does not count
    /// toward the press that ends the process.
    PassedThrough,
    /// The first: it set the flag.
    First,
    /// A `SIGINT` after a `SIGINT`: the handler ends the process on this.
    Second,
    /// Any other after the first: it changes nothing.
    Ignored,
}

/// A handle on an "interrupted" flag. Clones share the flag.
#[derive(Debug, Clone)]
pub struct Interrupt(Source);

#[derive(Debug, Clone)]
enum Source {
    Process,
    Own(Arc<State>),
}

impl Interrupt {
    /// The process-wide flag, set by the handler that [`install`] installs.
    pub fn process() -> Interrupt {
        Interrupt(Source::Process)
    }

    /// A flag of its own, which no signal sets: for tests.
    pub fn new() -> Interrupt {
        Interrupt(Source::Own(Arc::new(State::new())))
    }

    fn state(&self) -> &State {
        match &self.0 {
            Source::Process => &PROCESS,
            Source::Own(state) => state,
        }
    }

    /// Whether forge has been interrupted.
    pub fn is_set(&self) -> bool {
        self.state().interrupted.load(Ordering::SeqCst)
    }

    /// Sets the flag, also while passing through. This is not a press: the
    /// next Ctrl-C is still the first. A child can report a Ctrl-C before the
    /// handler has run for it, and that run must not end forge.
    pub fn set(&self) {
        self.state().interrupted.store(true, Ordering::SeqCst);
    }

    /// Sets the flag if `status` is that of a process that Ctrl-C ended.
    pub(crate) fn note_exit(&self, status: ExitStatus) {
        if ended_by_ctrl_c(status.code(), exit_signal(status)) {
            self.set();
        }
    }

    /// What one Ctrl-C does to the flag: [`Interrupt::receive`] of `SIGINT`.
    pub fn press(&self) -> Press {
        self.receive(SIGINT)
    }

    /// What the signal numbered `signal` does to the flag. It never ends the
    /// process itself: on [`Press::Second`] that is the caller's job.
    pub fn receive(&self, signal: i32) -> Press {
        self.state().receive(signal)
    }

    /// What the end of a watched input does ([`set_on_eof`]).
    fn end_of_input(&self) {
        let first = self.state().end_of_input();
        // As the handler does for a first press: to what is recorded by now,
        // and `Processes::record` sends it to what is recorded later.
        #[cfg(unix)]
        if first && matches!(self.0, Source::Process) {
            PROCESSES.children.for_each(|pid| send(pid, SIGINT));
        }
        #[cfg(windows)]
        let _ = first;
    }

    /// The exit code of a forge that this flag stopped: 128 plus the number
    /// of the first signal, [`EXIT_CODE`] if there was none.
    pub fn exit_code(&self) -> i32 {
        self.state().exit_code()
    }

    /// Until the guard is dropped, presses only set the flag and never end
    /// forge, for while `forge run` starts and waits for its program (Windows;
    /// on Unix forge becomes the program): once the program runs, it gets
    /// Ctrl-C from the console and decides. Before that, the flag says not to
    /// start it.
    pub fn pass_through(&self) -> PassThrough {
        self.state().pass_through.fetch_add(1, Ordering::SeqCst);
        PassThrough(self.clone())
    }
}

impl Default for Interrupt {
    /// Like [`Interrupt::new`].
    fn default() -> Self {
        Interrupt::new()
    }
}

/// Presses do not end forge while this is alive ([`Interrupt::pass_through`]).
#[derive(Debug)]
#[must_use = "presses are passed through only while the guard is alive"]
pub struct PassThrough(Interrupt);

impl Drop for PassThrough {
    fn drop(&mut self) {
        self.0.state().pass_through.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How many test process groups can be registered at once. The test runner
/// runs no more programs than this, so that none goes unregistered.
pub const MAX_GROUPS: usize = 256;

/// How many child processes can be recorded at once: far above any number of
/// jobs that helps, for 4 KiB of memory. The build runs no more tasks than this
/// at once, so that no compile goes unrecorded.
pub const MAX_CHILDREN: usize = 1024;

/// A table of process or group ids that the signal handler can read. 0 is a
/// free slot.
#[cfg(unix)]
struct Slots<const N: usize>([AtomicI32; N]);

#[cfg(unix)]
impl<const N: usize> Slots<N> {
    const fn new() -> Slots<N> {
        Slots([const { AtomicI32::new(0) }; N])
    }

    /// Puts `id` in a free slot. It gets none if all are taken, or if it is
    /// not one that `kill` can be given: negated, 1 would be every process and
    /// 0 forge's own group.
    fn take(&'static self, id: i32) -> Slot {
        let slot = (id > 1)
            .then(|| {
                self.0.iter().find(|slot| {
                    slot.compare_exchange(0, id, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                })
            })
            .flatten();
        Slot(slot)
    }

    fn for_each(&self, mut f: impl FnMut(i32)) {
        for slot in &self.0 {
            let id = slot.load(Ordering::SeqCst);
            if id != 0 {
                f(id);
            }
        }
    }
}

/// A taken slot of a table, or none; dropping this frees it.
#[derive(Debug)]
struct Slot(#[cfg(unix)] Option<&'static AtomicI32>);

impl Drop for Slot {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(slot) = self.0 {
            slot.store(0, Ordering::SeqCst);
        }
    }
}

/// What forge has started and the handler signals, and what it has to know
/// about what is still to be recorded.
#[cfg(unix)]
struct Processes {
    /// The process groups of the test programs.
    groups: Slots<MAX_GROUPS>,
    /// Every other process, all in forge's own group.
    children: Slots<MAX_CHILDREN>,
    /// How many processes are being started: one may run without a slot yet.
    spawning: AtomicUsize,
    /// The second press has come; with `spawning` above 0 it could not end
    /// forge, and the last start to finish does.
    exit_pending: AtomicBool,
}

#[cfg(unix)]
impl Processes {
    const fn new() -> Processes {
        Processes {
            groups: Slots::new(),
            children: Slots::new(),
            spawning: AtomicUsize::new(0),
            exit_pending: AtomicBool::new(false),
        }
    }

    /// What the handler does with `signal`, `kill` taking what `kill(2)`
    /// does. True if forge is to end at once.
    fn on_signal(&self, state: &State, signal: i32, mut kill: impl FnMut(i32, i32)) -> bool {
        match state.receive(signal) {
            // A test runner sees the flag and kills the groups itself.
            Press::First => {
                self.children.for_each(|pid| kill(pid, signal));
                false
            }
            Press::Second => self.second_press(kill),
            Press::PassedThrough | Press::Ignored => false,
        }
    }

    /// Records a child that has just been started. A signal that came before
    /// was not sent to it, so it is now. The handler can have sent it too: a
    /// child in forge's group gets a terminal's Ctrl-C twice over as it is.
    fn record(&'static self, state: &State, pid: i32, mut kill: impl FnMut(i32, i32)) -> Slot {
        // In this order, against the handler's: the number, then the table.
        // So one of the two sends it.
        let slot = self.children.take(pid);
        let signal = state.first.load(Ordering::SeqCst);
        if signal != 0 {
            kill(pid, signal);
        }
        slot
    }

    /// Kills every group and child with `kill`.
    fn kill_all(&self, mut kill: impl FnMut(i32, i32)) {
        self.groups.for_each(|pgid| kill(-pgid, libc::SIGKILL));
        self.children.for_each(|pid| kill(pid, libc::SIGKILL));
    }

    /// Kills all there is with `kill`. True if forge is to end now, false if
    /// a start is under way and ends forge when it is over.
    fn second_press(&self, kill: impl FnMut(i32, i32)) -> bool {
        // Both before the tables are read. A start that is over by now has its
        // process in one, and one that is not will see `exit_pending`.
        self.exit_pending.store(true, Ordering::SeqCst);
        let end = self.spawning.load(Ordering::SeqCst) == 0;
        self.kill_all(kill);
        end
    }

    fn start(&self) {
        self.spawning.fetch_add(1, Ordering::SeqCst);
    }

    /// One start is over. True if the caller is to kill all there is and end
    /// forge.
    fn started(&self) -> bool {
        self.spawning.fetch_sub(1, Ordering::SeqCst) == 1
            && self.exit_pending.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
static PROCESSES: Processes = Processes::new();

/// A registered process group; dropping this unregisters it.
#[derive(Debug)]
#[must_use = "the group is unregistered when the guard is dropped"]
pub struct GroupGuard {
    _slot: Slot,
}

/// Registers a test's process group (Unix), so that a second Ctrl-C kills it
/// too: it is not in the terminal's group. There are [`MAX_GROUPS`] slots; when
/// all are taken the group is left out, and would outlive a second press. On
/// Windows this does nothing: the job objects kill the tests when forge exits.
pub fn register_group(pgid: i32) -> GroupGuard {
    #[cfg(unix)]
    {
        GroupGuard {
            _slot: PROCESSES.groups.take(pgid),
        }
    }
    #[cfg(windows)]
    {
        let _ = pgid;
        GroupGuard { _slot: Slot() }
    }
}

/// A program being started; dropping this says that it is over.
#[derive(Debug)]
#[must_use = "the start is over when the guard is dropped"]
pub struct Spawning {}

impl Drop for Spawning {
    fn drop(&mut self) {
        #[cfg(unix)]
        if PROCESSES.started() {
            PROCESSES.kill_all(send);
            end_at_once();
        }
    }
}

/// Holds off a second Ctrl-C while a process is started (Unix): from before it
/// exists until it is recorded ([`register_group`] for a test), a press that
/// ended forge would leave it running. Drop the guard once it is recorded, or
/// the start has failed. If the second press came meanwhile, dropping the last
/// such guard kills all that is recorded and ends forge. Take the guard before
/// the last look at the flag, so that no start begins unseen. On Windows this
/// does nothing.
pub fn spawning() -> Spawning {
    #[cfg(unix)]
    PROCESSES.start();
    Spawning {}
}

/// Stops forge once `input` ends, or cannot be read any more, as a first
/// `SIGINT` sent to forge alone does; once a signal has come it changes nothing.
/// What `input` gives until then is read and ignored. The thread that reads it
/// is never waited for, so it does not keep forge from exiting.
pub fn set_on_eof(mut input: impl Read + Send + 'static, interrupt: Interrupt) {
    thread::spawn(move || {
        // An error is the end too.
        let _ = io::copy(&mut input, &mut io::sink());
        interrupt.end_of_input();
    });
}

/// Runs `command` as [`Command::output`] does (no input, both outputs
/// captured), and has the process recorded while it runs, so that forge can
/// signal it (Unix). Every process forge waits for is started through this, but
/// for the test programs, which have a group each. Once forge is interrupted
/// nothing is started, and the error says so.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    output_unless(command, &Interrupt::process())
}

/// [`output`], with `interrupt` as the flag that stops the start.
fn output_unless(command: &mut Command, interrupt: &Interrupt) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let spawning = spawning();
    // The caller looked at the flag before this start was counted: a second
    // press since then may have found none under way, and be ending forge.
    let stopping = interrupt.is_set();
    #[cfg(unix)]
    let stopping = stopping || PROCESSES.exit_pending.load(Ordering::SeqCst);
    if stopping {
        return Err(io::Error::other("interrupted"));
    }
    let child = start(command)?;
    #[cfg(unix)]
    let recorded = PROCESSES.record(&PROCESS, child.id() as i32, send);
    drop(spawning);
    let out = child.wait_with_output();
    // Right after the wait has reaped it, its id is free for another process.
    #[cfg(unix)]
    drop(recorded);
    out
}

/// Starts `command`; every process forge captures the output of is started by
/// this. On macOS one start waits for another: a pipe is created there and only
/// then kept from other processes, so one started in between would hold it
/// open, and forge would wait for that process too.
pub(crate) fn start(command: &mut Command) -> io::Result<Child> {
    static STARTING: Mutex<()> = Mutex::new(());
    let _one = cfg!(target_vendor = "apple")
        .then(|| STARTING.lock().unwrap_or_else(PoisonError::into_inner));
    command.spawn()
}

/// `kill(2)`. Safe to call from the signal handler.
#[cfg(unix)]
fn send(target: i32, signal: i32) {
    // SAFETY: `kill` takes plain integers and touches no memory of ours.
    unsafe { libc::kill(target, signal) };
}

/// Ends forge as the second press does. Safe to call from the signal handler.
#[cfg(unix)]
fn end_at_once() -> ! {
    let code = PROCESS.exit_code();
    // SAFETY: `_exit` takes a plain integer and, unlike `exit`, is safe to
    // call from a signal handler.
    unsafe { libc::_exit(code) }
}

/// Installs the Ctrl-C handler; calling it again changes nothing. Unix:
/// `SIGINT`, `SIGTERM` and `SIGHUP`, each unless it is ignored (as `SIGINT` is
/// for `cmd &` in a script, `SIGHUP` under `nohup`): then the ignore is kept, as
/// make does. Windows: Ctrl-C and Ctrl-Break, and the console events for its
/// closing and a shutdown.
pub fn install() -> io::Result<()> {
    handler::install()
}

/// Puts `SIGINT`, `SIGTERM` and `SIGHUP` back to their default action, for
/// just before `exec`: from here on one ends the process, and one that came
/// earlier has set the flag, so a look at the flag after this misses none. An
/// inherited ignore is kept, as by [`install`].
#[cfg(unix)]
pub fn restore_default() -> io::Result<()> {
    handler::restore_default()
}

#[cfg(unix)]
mod handler {
    use std::{io, mem, ptr};

    use super::{PROCESS, PROCESSES, end_at_once, send};

    /// The signals that ask forge to stop.
    const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    #[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
    use libc::__errno as errno_location;
    #[cfg(any(target_os = "linux", target_os = "emscripten"))]
    use libc::__errno_location as errno_location;
    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    use libc::__error as errno_location;

    /// Where there is no knowing where `errno` is, somewhere harmless.
    #[cfg(not(any(
        target_os = "linux",
        target_os = "emscripten",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "android",
        target_os = "netbsd",
        target_os = "openbsd"
    )))]
    unsafe fn errno_location() -> *mut libc::c_int {
        static NONE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
        NONE.as_ptr()
    }

    /// Runs in signal context: atomics, `kill` and `_exit` only.
    extern "C" fn on_signal(signal: libc::c_int) {
        // What was interrupted may be about to read `errno`, which `kill`
        // writes.
        // SAFETY: it is this thread's `errno`, there as long as the thread.
        let errno = unsafe { *errno_location() };
        if PROCESSES.on_signal(&PROCESS, signal, send) {
            end_at_once();
        }
        // SAFETY: as above.
        unsafe { *errno_location() = errno };
    }

    pub fn install() -> io::Result<()> {
        let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
        SIGNALS
            .iter()
            .try_for_each(|&signal| unless_ignored(signal, handler))
    }

    pub fn restore_default() -> io::Result<()> {
        SIGNALS
            .iter()
            .try_for_each(|&signal| unless_ignored(signal, libc::SIG_DFL))
    }

    /// Makes `to` (`on_signal` or `SIG_DFL`) what `signal` does, unless it is
    /// ignored.
    fn unless_ignored(signal: libc::c_int, to: libc::sighandler_t) -> io::Result<()> {
        // SAFETY: the struct is integers, a signal set and an optional
        // pointer, for all of which zero is valid.
        let mut current: libc::sigaction = unsafe { mem::zeroed() };
        // SAFETY: no new action is passed and `current` is ours to write.
        if unsafe { libc::sigaction(signal, ptr::null(), &mut current) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Whoever ignored it meant this process, and what it starts, not to
        // be stopped by it.
        if current.sa_sigaction == libc::SIG_IGN {
            return Ok(());
        }
        // SAFETY: as for `current`.
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        action.sa_sigaction = to;
        // Interrupted calls are restarted rather than failing with `EINTR`.
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: the set is ours to write.
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        // SAFETY: `action` is filled in and outlives the call, `to` is the
        // default or a handler that is async-signal-safe, and the old action
        // is not asked for.
        let rc = unsafe { libc::sigaction(signal, &action, ptr::null_mut()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod handler {
    use std::{
        io,
        sync::{Mutex, PoisonError},
        thread,
        time::Duration,
    };

    use windows_sys::{
        Win32::{
            Foundation::{FALSE, TRUE},
            System::{
                Console::{
                    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
                    CTRL_SHUTDOWN_EVENT, SetConsoleCtrlHandler,
                },
                Threading::ExitProcess,
            },
        },
        core::BOOL,
    };

    use super::{EXIT_CODE, Interrupt, Press};

    /// How long the handler waits for forge to end by itself when Windows is
    /// about to end it. Longer than Windows waits by default (5 s), so that
    /// it is Windows that decides.
    const CLOSING_WAIT: Duration = Duration::from_secs(10);

    /// Runs on a thread Windows starts for the event.
    unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
        on_event(
            &Interrupt::process(),
            event,
            // SAFETY: plain Win32 call without pointers. The job objects close
            // with the process, which kills the tests.
            || unsafe { ExitProcess(EXIT_CODE as u32) },
            || thread::sleep(CLOSING_WAIT),
        )
    }

    /// What the handler does with `event`: `end` is what ends forge at once,
    /// `wait` what gives the rest of it time.
    fn on_event(
        interrupt: &Interrupt,
        event: u32,
        end: impl FnOnce(),
        wait: impl FnOnce(),
    ) -> BOOL {
        match event {
            CTRL_C_EVENT | CTRL_BREAK_EVENT => {
                if interrupt.press() == Press::Second {
                    end();
                }
            }
            // A logoff is left to the default handler: only services are sent
            // this event, it does not say who logs off, and Windows does not
            // end a service for it. Handled, the logoff of any user would
            // stop a build that a service runs.
            CTRL_LOGOFF_EVENT => return FALSE,
            // For these Windows ends the process as soon as the handler
            // returns, whatever it returns, and after some seconds if it does
            // not. So it stays, while the other threads stop as for Ctrl-C,
            // save what finished and exit, which ends this one too.
            CTRL_CLOSE_EVENT | CTRL_SHUTDOWN_EVENT => {
                // Not a press: it never counts toward ending forge at once.
                interrupt.set();
                wait();
            }
            _ => return FALSE,
        }
        // Handled: the default handler, which ends the process, is not run.
        TRUE
    }

    pub fn install() -> io::Result<()> {
        // Every registration adds another handler, so only one is made.
        static INSTALLED: Mutex<bool> = Mutex::new(false);
        let mut installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
        if !*installed {
            // SAFETY: the handler has the signature the API asks for and lives
            // as long as the program.
            if unsafe { SetConsoleCtrlHandler(Some(on_console_event), TRUE) } == 0 {
                return Err(io::Error::last_os_error());
            }
            *installed = true;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// What the handler returned, and whether it ended forge or waited.
        fn handled(interrupt: &Interrupt, event: u32) -> (BOOL, bool, bool) {
            let (mut ended, mut waited) = (false, false);
            let result = on_event(interrupt, event, || ended = true, || waited = true);
            (result, ended, waited)
        }

        #[test]
        fn a_second_ctrl_c_or_break_ends_forge_at_once() {
            for second in [CTRL_C_EVENT, CTRL_BREAK_EVENT] {
                let interrupt = Interrupt::new();
                assert_eq!(handled(&interrupt, CTRL_C_EVENT), (TRUE, false, false));
                assert!(interrupt.is_set());
                assert_eq!(handled(&interrupt, second), (TRUE, true, false));
            }
        }

        #[test]
        fn a_closing_console_sets_the_flag_and_waits_and_is_no_press() {
            for event in [CTRL_CLOSE_EVENT, CTRL_SHUTDOWN_EVENT] {
                let interrupt = Interrupt::new();
                assert_eq!(handled(&interrupt, event), (TRUE, false, true), "{event}");
                assert!(interrupt.is_set());
                assert_eq!(interrupt.exit_code(), 130);
                // it was not the first press
                assert_eq!(handled(&interrupt, CTRL_C_EVENT), (TRUE, false, false));
                // and after a press it is not the second
                assert_eq!(handled(&interrupt, event), (TRUE, false, true), "{event}");
            }
        }

        /// A service is sent a logoff whoever logs off, and goes on.
        #[test]
        fn a_logoff_and_an_unknown_event_are_left_to_the_next_handler() {
            for event in [CTRL_LOGOFF_EVENT, 99] {
                let interrupt = Interrupt::new();
                assert_eq!(handled(&interrupt, event), (FALSE, false, false));
                assert!(!interrupt.is_set(), "{event}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn a_new_flag_is_unset_until_set_and_its_clones_share_it() {
        let interrupt = Interrupt::new();
        let clone = interrupt.clone();
        let other = Interrupt::new();
        assert!(!interrupt.is_set() && !clone.is_set());
        clone.set();
        assert!(interrupt.is_set() && clone.is_set());
        assert!(!other.is_set());
    }

    #[test]
    fn the_first_press_sets_the_flag_and_a_later_one_is_the_second() {
        let interrupt = Interrupt::new();
        assert_eq!(interrupt.press(), Press::First);
        assert!(interrupt.is_set());
        assert_eq!(interrupt.press(), Press::Second);
        assert_eq!(interrupt.press(), Press::Second);
        assert!(interrupt.is_set());
    }

    #[test]
    fn a_process_that_ctrl_c_ended_is_told_by_its_signal_or_its_code() {
        assert_eq!(STATUS_CONTROL_C_EXIT, -1_073_741_510);
        // Unix: `SIGINT`. Windows: the exit code.
        assert!(ended_by_ctrl_c(None, Some(2)));
        assert!(ended_by_ctrl_c(Some(STATUS_CONTROL_C_EXIT), None));
        // Any other way to end is the program's own failure.
        for (code, signal) in [
            (Some(0), None),
            (Some(1), None),
            (Some(130), None),
            (None, Some(9)),
            (None, Some(11)),
            (None, Some(15)),
            (None, None),
        ] {
            assert!(!ended_by_ctrl_c(code, signal), "{code:?} {signal:?}");
        }
    }

    /// A program that has ended is not waited for longer because another one,
    /// started at the same moment, still runs.
    #[cfg(unix)]
    #[test]
    fn a_program_that_ended_does_not_wait_for_one_started_with_it() {
        const SLOW: usize = 8;
        let dir = tempfile::tempdir().unwrap();
        let interrupt = Interrupt::new();
        let (done, finished) = mpsc::channel();
        thread::scope(|s| {
            for i in 0..2 * SLOW {
                let (dir, interrupt, done) = (dir.path(), &interrupt, done.clone());
                s.spawn(move || {
                    if i % 2 == 0 {
                        let wait = "until [ -e go ]; do sleep 0.05; done";
                        let mut slow = Command::new("sh");
                        slow.args(["-c", wait]).current_dir(dir);
                        output_unless(&mut slow, interrupt).unwrap();
                    } else {
                        for _ in 0..20 {
                            output_unless(&mut Command::new("true"), interrupt).unwrap();
                        }
                        done.send(()).unwrap();
                    }
                });
            }
            let ended = (0..SLOW)
                .filter(|_| finished.recv_timeout(Duration::from_secs(60)).is_ok())
                .count();
            std::fs::write(dir.path().join("go"), "").unwrap();
            assert_eq!(ended, SLOW);
        });
    }

    /// The loops set the flag when a child reports a Ctrl-C before the handler
    /// has run for it; that run of the handler must not end forge.
    #[test]
    fn setting_the_flag_is_not_a_press() {
        let interrupt = Interrupt::new();
        interrupt.set();
        assert_eq!(interrupt.press(), Press::First);
        assert_eq!(interrupt.press(), Press::Second);
    }

    #[test]
    fn presses_while_passing_through_set_the_flag_and_none_is_the_second() {
        let interrupt = Interrupt::new();
        let outer = interrupt.pass_through();
        let inner = interrupt.clone().pass_through();
        assert!(!interrupt.is_set());
        assert_eq!(interrupt.press(), Press::PassedThrough);
        assert!(interrupt.is_set());
        assert_eq!(interrupt.press(), Press::PassedThrough);
        drop(inner);
        assert_eq!(interrupt.press(), Press::PassedThrough);
        drop(outer);
        assert_eq!(interrupt.press(), Press::First);
        assert_eq!(interrupt.press(), Press::Second);
    }

    #[test]
    fn passing_through_keeps_an_earlier_press() {
        let interrupt = Interrupt::new();
        interrupt.press();
        let guard = interrupt.pass_through();
        assert_eq!(interrupt.press(), Press::PassedThrough);
        assert!(interrupt.is_set());
        drop(guard);
        assert_eq!(interrupt.press(), Press::Second);
    }

    #[test]
    fn the_exit_code_is_128_plus_the_first_signal() {
        for (signal, code) in [(2, 130), (15, 143), (1, 129)] {
            let interrupt = Interrupt::new();
            assert_eq!(interrupt.exit_code(), 130, "before any");
            assert_eq!(interrupt.receive(signal), Press::First);
            assert!(interrupt.is_set());
            assert_eq!(interrupt.exit_code(), code);
            for later in [2, 15, 1] {
                interrupt.receive(later);
                assert_eq!(interrupt.exit_code(), code, "{signal}, then {later}");
            }
        }
        // a child that reported the Ctrl-C first
        let interrupt = Interrupt::new();
        interrupt.set();
        assert_eq!(interrupt.exit_code(), 130);
    }

    #[test]
    fn only_a_second_sigint_is_the_second_press() {
        for stop in [15, 1] {
            let interrupt = Interrupt::new();
            assert_eq!(interrupt.receive(stop), Press::First);
            assert_eq!(interrupt.receive(stop), Press::Ignored);
            assert_eq!(interrupt.receive(15), Press::Ignored);
            assert_eq!(interrupt.receive(1), Press::Ignored);
            // the first Ctrl-C, whatever came before it
            assert_eq!(interrupt.press(), Press::Ignored);
            assert_eq!(interrupt.receive(stop), Press::Ignored);
            assert_eq!(interrupt.press(), Press::Second);
        }
        let interrupt = Interrupt::new();
        assert_eq!(interrupt.press(), Press::First);
        assert_eq!(interrupt.receive(15), Press::Ignored);
        assert_eq!(interrupt.receive(1), Press::Ignored);
        assert_eq!(interrupt.press(), Press::Second);
    }

    /// What the handler sends for each of `signals`, and after which it ends
    /// forge.
    #[cfg(unix)]
    fn handled(
        processes: &Processes,
        state: &State,
        signals: &[i32],
    ) -> Vec<(Vec<(i32, i32)>, bool)> {
        signals
            .iter()
            .map(|&signal| {
                let mut sent = Vec::new();
                let end = processes.on_signal(state, signal, |target, signal| {
                    sent.push((target, signal));
                });
                (sent, end)
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn the_handler_sends_the_first_signal_to_the_children_and_no_other() {
        use libc::{SIGHUP, SIGINT, SIGTERM};
        for first in [SIGINT, SIGTERM, SIGHUP] {
            static TABLE: Processes = Processes::new();
            let _group = TABLE.groups.take(100);
            let _children = [TABLE.children.take(200), TABLE.children.take(201)];
            let state = State::new();
            assert_eq!(
                handled(&TABLE, &state, &[first, SIGTERM, SIGHUP]),
                [
                    (vec![(200, first), (201, first)], false),
                    (vec![], false),
                    (vec![], false),
                ]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_handler_kills_all_and_ends_forge_on_a_second_sigint_only() {
        use libc::{SIGINT, SIGKILL, SIGTERM};
        static TABLE: Processes = Processes::new();
        let _group = TABLE.groups.take(100);
        let _child = TABLE.children.take(200);
        let all = vec![(-100, SIGKILL), (200, SIGKILL)];
        assert_eq!(
            handled(&TABLE, &State::new(), &[SIGINT, SIGINT]),
            [(vec![(200, SIGINT)], false), (all.clone(), true)]
        );
        static AGAIN: Processes = Processes::new();
        let _group = AGAIN.groups.take(100);
        let _child = AGAIN.children.take(200);
        assert_eq!(
            handled(&AGAIN, &State::new(), &[SIGTERM, SIGINT, SIGTERM, SIGINT]),
            [
                (vec![(200, SIGTERM)], false),
                (vec![], false),
                (vec![], false),
                (all, true),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_child_recorded_after_the_signal_is_sent_it() {
        static TABLE: Processes = Processes::new();
        let state = State::new();
        let mut sent = Vec::new();
        let early = TABLE.record(&state, 100, |pid, signal| sent.push((pid, signal)));
        assert!(sent.is_empty(), "nothing has come");
        state.receive(libc::SIGTERM);
        // a later one does not change what is sent
        state.receive(libc::SIGHUP);
        let _late = TABLE.record(&state, 200, |pid, signal| sent.push((pid, signal)));
        assert_eq!(sent, [(200, libc::SIGTERM)]);
        assert_eq!(held(&TABLE.children), [100, 200]);
        drop(early);
    }

    #[cfg(unix)]
    fn held<const N: usize>(slots: &Slots<N>) -> Vec<i32> {
        let mut found = Vec::new();
        slots.for_each(|id| found.push(id));
        found
    }

    #[cfg(unix)]
    #[test]
    fn an_id_is_held_until_its_slot_is_dropped() {
        static TABLE: Slots<4> = Slots::new();
        let a = TABLE.take(100);
        let b = TABLE.take(200);
        assert_eq!(held(&TABLE), [100, 200]);
        drop(a);
        assert_eq!(held(&TABLE), [200]);
        // the freed slot is used again
        let c = TABLE.take(300);
        assert_eq!(held(&TABLE), [300, 200]);
        drop((b, c));
        assert!(held(&TABLE).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_full_table_leaves_further_ids_out() {
        static TABLE: Slots<MAX_CHILDREN> = Slots::new();
        let mut slots: Vec<_> = (0..MAX_CHILDREN as i32)
            .map(|i| TABLE.take(1000 + i))
            .collect();
        let extra = TABLE.take(5);
        assert_eq!(held(&TABLE).len(), MAX_CHILDREN);
        assert!(!held(&TABLE).contains(&5));
        // dropping one that never got a slot frees none
        drop(extra);
        assert_eq!(held(&TABLE).len(), MAX_CHILDREN);
        slots.pop();
        let _late = TABLE.take(5);
        assert!(held(&TABLE).contains(&5));
    }

    #[cfg(unix)]
    #[test]
    fn an_id_that_kill_reads_as_many_processes_is_never_held() {
        static TABLE: Slots<4> = Slots::new();
        let slots = [TABLE.take(0), TABLE.take(1), TABLE.take(-1)];
        assert!(held(&TABLE).is_empty(), "{slots:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_second_press_kills_all_and_ends_forge_when_nothing_is_being_started() {
        static TABLE: Processes = Processes::new();
        let _group = TABLE.groups.take(100);
        let _child = TABLE.children.take(200);
        TABLE.start();
        assert!(!TABLE.started(), "no press: nothing to end");
        let mut killed = Vec::new();
        assert!(TABLE.second_press(|target, signal| killed.push((target, signal))));
        assert_eq!(killed, [(-100, libc::SIGKILL), (200, libc::SIGKILL)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_second_press_during_a_start_leaves_the_end_to_the_last_one() {
        static TABLE: Processes = Processes::new();
        let _early = TABLE.children.take(100);
        TABLE.start();
        TABLE.start();
        let mut killed = Vec::new();
        assert!(!TABLE.second_press(|target, _| killed.push(target)));
        assert_eq!(killed, [100]);

        // the two that were starting now record their processes
        let _late = TABLE.children.take(200);
        assert!(!TABLE.started(), "one is still starting");
        let _last = TABLE.groups.take(300);
        assert!(TABLE.started());
        killed.clear();
        TABLE.kill_all(|target, _| killed.push(target));
        assert_eq!(killed, [-300, 100, 200]);
    }

    /// Gives what is sent to it, and ends when the sender is gone.
    struct Sent(mpsc::Receiver<io::Result<&'static [u8]>>);

    impl Read for Sent {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Ok(sent) = self.0.recv() else {
                return Ok(0);
            };
            let bytes = sent?;
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    #[test]
    fn a_watched_input_sets_the_flag_at_its_end_or_an_error_and_not_before() {
        for fails in [false, true] {
            // a send returns once a read takes it
            let (input, reads) = mpsc::sync_channel(0);
            let interrupt = Interrupt::new();
            set_on_eof(Sent(reads), interrupt.clone());
            // the second shows that the reader went on after the first
            input.send(Ok(b"q\n")).unwrap();
            input.send(Ok(b"\x03")).unwrap();
            assert!(!interrupt.is_set(), "{fails}");
            if fails {
                input.send(Err(io::Error::other("broken"))).unwrap();
            } else {
                drop(input);
            }
            let give_up = Instant::now() + Duration::from_secs(60);
            while !interrupt.is_set() {
                assert!(Instant::now() < give_up, "not set: {fails}");
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn the_end_of_a_watched_input_is_a_first_ctrl_c() {
        let interrupt = Interrupt::new();
        interrupt.end_of_input();
        assert!(interrupt.is_set());
        // a later signal is not the first one
        assert_eq!(interrupt.receive(15), Press::Ignored);
        assert_eq!(interrupt.exit_code(), 130);
        assert_eq!(interrupt.press(), Press::Second);
    }

    #[test]
    fn the_end_of_a_watched_input_after_a_signal_changes_nothing() {
        for signal in [15, 1] {
            let interrupt = Interrupt::new();
            interrupt.receive(signal);
            interrupt.end_of_input();
            assert_eq!(interrupt.exit_code(), 128 + signal);
            // it was no Ctrl-C: it still takes two to end forge
            assert_eq!(interrupt.press(), Press::Ignored);
            assert_eq!(interrupt.press(), Press::Second);
        }
    }

    #[test]
    fn nothing_is_started_once_interrupted() {
        let interrupt = Interrupt::new();
        interrupt.set();
        // a start would fail too, but not with this
        let mut command = Command::new("forge-test-no-such-program");
        let error = output_unless(&mut command, &interrupt).unwrap_err();
        assert_eq!(error.to_string(), "interrupted");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_is_recorded_while_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let script = "echo $$ > pid.new && mv pid.new pid
            until [ -e go ]; do sleep 0.01; done
            echo out; echo err >&2; cat";
        let out = std::thread::scope(|s| {
            let run = s.spawn(|| {
                let mut command = Command::new("sh");
                output(command.args(["-c", script]).current_dir(dir.path()))
            });
            let file = dir.path().join("pid");
            let give_up = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !file.exists() {
                assert!(std::time::Instant::now() < give_up, "did not start");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let pid: i32 = std::fs::read_to_string(file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // the child can write this before `output` has recorded it
            let while_running = loop {
                let found = recorded_children();
                if found.contains(&pid) || std::time::Instant::now() >= give_up {
                    break found;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            std::fs::write(dir.path().join("go"), "").unwrap();
            assert!(while_running.contains(&pid), "{pid} {while_running:?}");
            let out = run.join().unwrap().unwrap();
            assert!(!recorded_children().contains(&pid));
            out
        });
        // as `Command::output`: both captured, and no input for `cat` to copy
        assert!(out.status.success());
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
    }
}
