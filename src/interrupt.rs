//! Ctrl-C (`docs/superpowers/specs/2026-12-25-ctrl-c-design.md`). The first
//! press sets a flag that the loops which start work read through an
//! [`Interrupt`]; a second press kills the processes forge has started, the
//! test programs with all theirs, and ends forge with code 130. While a [`PassThrough`] guard is alive a press
//! only sets the flag. Nothing changes until [`install`] is called, nor then
//! if forge was started with `SIGINT` ignored.
//!
//! On Unix the handler runs in signal context, so everything it reaches is
//! limited to atomics, `kill` and `_exit`: no allocation, lock or output.

use std::{
    io,
    process::{Command, ExitStatus, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[cfg(unix)]
use std::sync::atomic::AtomicI32;

use crate::executor::exit_signal;

/// The exit code of an interrupted forge: what shells report for `SIGINT`.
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

/// What the presses of one flag have come to.
#[derive(Debug)]
struct State {
    interrupted: AtomicBool,
    /// Whether there was a press: [`Interrupt::set`] does not count as one.
    pressed: AtomicBool,
    /// How many [`PassThrough`] guards are alive.
    pass_through: AtomicUsize,
}

impl State {
    const fn new() -> State {
        State {
            interrupted: AtomicBool::new(false),
            pressed: AtomicBool::new(false),
            pass_through: AtomicUsize::new(0),
        }
    }

    fn press(&self) -> Press {
        self.interrupted.store(true, Ordering::SeqCst);
        if self.pass_through.load(Ordering::SeqCst) > 0 {
            return Press::PassedThrough;
        }
        if self.pressed.swap(true, Ordering::SeqCst) {
            Press::Second
        } else {
            Press::First
        }
    }
}

/// The flag the installed handler sets.
static PROCESS: State = State::new();

/// What a press did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// A [`PassThrough`] guard is alive: it set the flag, and does not count
    /// toward the press that ends the process.
    PassedThrough,
    /// It set the flag.
    First,
    /// The flag was set already: the handler ends the process on this.
    Second,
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

    /// What one Ctrl-C does to the flag; the handler calls this. It never
    /// ends the process itself: on [`Press::Second`] that is the caller's job.
    pub fn press(&self) -> Press {
        self.state().press()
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

/// What forge has started and the second press kills, and what it has to know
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

    /// Kills every group and child with `kill`, which takes what `kill(2)`
    /// does.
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
/// such guard kills all that is recorded and ends forge. For a test, take the
/// guard before the last look at the flag, so that no start begins unseen. On
/// Windows this does nothing.
pub fn spawning() -> Spawning {
    #[cfg(unix)]
    PROCESSES.start();
    Spawning {}
}

/// Runs `command` as [`Command::output`] does (no input, both outputs
/// captured), and has the process recorded while it runs, so that forge can
/// signal it (Unix). Every process forge waits for is started through this, but
/// for the test programs, which have a group each.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let spawning = spawning();
    let child = command.spawn()?;
    #[cfg(unix)]
    let recorded = PROCESSES.children.take(child.id() as i32);
    drop(spawning);
    let out = child.wait_with_output();
    // Right after the wait has reaped it, its id is free for another process.
    #[cfg(unix)]
    drop(recorded);
    out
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
    // SAFETY: `_exit` takes a plain integer and, unlike `exit`, is safe to
    // call from a signal handler.
    unsafe { libc::_exit(EXIT_CODE) }
}

/// Installs the Ctrl-C handler; calling it again changes nothing. Unix:
/// `SIGINT`, unless it is ignored (as for `cmd &` in a script): then the
/// ignore is kept, as make does, and the flag is never set. Windows: Ctrl-C
/// and Ctrl-Break.
pub fn install() -> io::Result<()> {
    handler::install()
}

/// Puts `SIGINT` back to its default action, for just before `exec`: from
/// here on a Ctrl-C ends the process, and one that came earlier has set the
/// flag, so a look at the flag after this misses none. An inherited ignore is
/// kept, as by [`install`].
#[cfg(unix)]
pub fn restore_default() -> io::Result<()> {
    handler::restore_default()
}

#[cfg(unix)]
mod handler {
    use std::{io, mem, ptr};

    use super::{PROCESS, PROCESSES, Press, end_at_once, send};

    /// Runs in signal context: atomics, `kill` and `_exit` only.
    extern "C" fn on_sigint(_signal: libc::c_int) {
        if PROCESS.press() == Press::Second && PROCESSES.second_press(send) {
            end_at_once();
        }
    }

    pub fn install() -> io::Result<()> {
        unless_ignored(on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t)
    }

    pub fn restore_default() -> io::Result<()> {
        unless_ignored(libc::SIG_DFL)
    }

    /// Makes `to` (`on_sigint` or `SIG_DFL`) what `SIGINT` does, unless it
    /// is ignored.
    fn unless_ignored(to: libc::sighandler_t) -> io::Result<()> {
        // SAFETY: the struct is integers, a signal set and an optional
        // pointer, for all of which zero is valid.
        let mut current: libc::sigaction = unsafe { mem::zeroed() };
        // SAFETY: no new action is passed and `current` is ours to write.
        if unsafe { libc::sigaction(libc::SIGINT, ptr::null(), &mut current) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // Whoever ignored it meant this process, and what it starts, not to
        // be stopped by Ctrl-C.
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
        let rc = unsafe { libc::sigaction(libc::SIGINT, &action, ptr::null_mut()) };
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
    };

    use windows_sys::{
        Win32::{
            Foundation::{FALSE, TRUE},
            System::{
                Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
                Threading::ExitProcess,
            },
        },
        core::BOOL,
    };

    use super::{EXIT_CODE, PROCESS, Press};

    /// Runs on a thread Windows starts for the event.
    unsafe extern "system" fn on_console_event(event: u32) -> BOOL {
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            return FALSE;
        }
        if PROCESS.press() == Press::Second {
            // SAFETY: plain Win32 call without pointers. The job objects close
            // with the process, which kills the tests.
            unsafe { ExitProcess(EXIT_CODE as u32) };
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
}

#[cfg(test)]
mod tests {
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
            let while_running = recorded_children();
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
