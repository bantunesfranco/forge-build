//! Ctrl-C (`docs/superpowers/specs/2026-12-25-ctrl-c-design.md`). The first
//! press sets a flag that the loops which start work read through an
//! [`Interrupt`]; a second press kills the registered test process groups and
//! ends forge with code 130. While a [`PassThrough`] guard is alive a press
//! only sets the flag. Nothing changes until [`install`] is called, nor then
//! if forge was started with `SIGINT` ignored.
//!
//! On Unix the handler runs in signal context, so everything it reaches is
//! limited to atomics, `kill` and `_exit`: no allocation, lock or output.

use std::{
    io,
    process::ExitStatus,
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
    GROUPS.for_each(|pgid| found.push(pgid));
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

/// The process groups the second press kills, and what it has to know about
/// those that are still to be registered.
#[cfg(unix)]
struct Groups {
    /// 0 is a free slot.
    slots: [AtomicI32; MAX_GROUPS],
    /// How many programs are being started: one may run without a slot yet.
    spawning: AtomicUsize,
    /// The second press has come; with `spawning` above 0 it could not end
    /// forge, and the last start to finish does.
    exit_pending: AtomicBool,
}

#[cfg(unix)]
impl Groups {
    const fn new() -> Groups {
        Groups {
            slots: [const { AtomicI32::new(0) }; MAX_GROUPS],
            spawning: AtomicUsize::new(0),
            exit_pending: AtomicBool::new(false),
        }
    }

    /// Kills the registered groups with `kill`. True if forge is to end now,
    /// false if a start is under way and ends forge when it is over.
    fn second_press(&self, kill: impl FnMut(i32)) -> bool {
        // Both before the table is read. A start that is over by now has its
        // group in it, and one that is not will see `exit_pending`.
        self.exit_pending.store(true, Ordering::SeqCst);
        let end = self.spawning.load(Ordering::SeqCst) == 0;
        self.for_each(kill);
        end
    }

    fn start(&self) {
        self.spawning.fetch_add(1, Ordering::SeqCst);
    }

    /// One start is over. True if the caller is to kill the registered groups
    /// and end forge.
    fn started(&self) -> bool {
        self.spawning.fetch_sub(1, Ordering::SeqCst) == 1
            && self.exit_pending.load(Ordering::SeqCst)
    }

    fn register(&'static self, pgid: i32) -> GroupGuard {
        // Negated for `kill`, 1 would be every process and 0 forge's own group.
        let slot = (pgid > 1)
            .then(|| {
                self.slots.iter().find(|slot| {
                    slot.compare_exchange(0, pgid, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                })
            })
            .flatten();
        GroupGuard { slot }
    }

    fn for_each(&self, mut f: impl FnMut(i32)) {
        for slot in &self.slots {
            let pgid = slot.load(Ordering::SeqCst);
            if pgid != 0 {
                f(pgid);
            }
        }
    }
}

#[cfg(unix)]
static GROUPS: Groups = Groups::new();

/// A registered process group; dropping this unregisters it.
#[derive(Debug)]
#[must_use = "the group is unregistered when the guard is dropped"]
pub struct GroupGuard {
    /// `None`: the group got no slot.
    #[cfg(unix)]
    slot: Option<&'static AtomicI32>,
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(slot) = self.slot {
            slot.store(0, Ordering::SeqCst);
        }
    }
}

/// Registers a test's process group (Unix), so that a second Ctrl-C kills it
/// too: it is not in the terminal's group. There are [`MAX_GROUPS`] slots; when
/// all are taken the group is left out, and would outlive a second press. On
/// Windows this does nothing: the job objects kill the tests when forge exits.
pub fn register_group(pgid: i32) -> GroupGuard {
    #[cfg(unix)]
    {
        GROUPS.register(pgid)
    }
    #[cfg(windows)]
    {
        let _ = pgid;
        GroupGuard {}
    }
}

/// A program being started; dropping this says that it is over.
#[derive(Debug)]
#[must_use = "the start is over when the guard is dropped"]
pub struct Spawning {}

impl Drop for Spawning {
    fn drop(&mut self) {
        #[cfg(unix)]
        if GROUPS.started() {
            GROUPS.for_each(kill_group);
            end_at_once();
        }
    }
}

/// Holds off a second Ctrl-C while a test is started (Unix): from before the
/// program exists until [`register_group`] has its group, a press that ended
/// forge would leave it running. Drop the guard once the group is registered,
/// or the start has failed. If the second press came meanwhile, dropping the
/// last such guard kills the registered groups and ends forge. Take the guard
/// before the last look at the flag, so that no start begins unseen. On
/// Windows this does nothing: the job objects kill the tests.
pub fn spawning() -> Spawning {
    #[cfg(unix)]
    GROUPS.start();
    Spawning {}
}

/// Kills the process group `pgid`. Safe to call from the signal handler.
#[cfg(unix)]
fn kill_group(pgid: i32) {
    // SAFETY: `kill` takes plain integers and touches no memory of ours. A
    // negative pid addresses the process group.
    unsafe { libc::kill(-pgid, libc::SIGKILL) };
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

    use super::{GROUPS, PROCESS, Press, end_at_once, kill_group};

    /// Runs in signal context: atomics, `kill` and `_exit` only.
    extern "C" fn on_sigint(_signal: libc::c_int) {
        if PROCESS.press() == Press::Second && GROUPS.second_press(kill_group) {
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
    fn registered(groups: &Groups) -> Vec<i32> {
        let mut found = Vec::new();
        groups.for_each(|pgid| found.push(pgid));
        found
    }

    #[cfg(unix)]
    #[test]
    fn a_group_is_registered_until_its_guard_is_dropped() {
        static TABLE: Groups = Groups::new();
        let a = TABLE.register(100);
        let b = TABLE.register(200);
        assert_eq!(registered(&TABLE), [100, 200]);
        drop(a);
        assert_eq!(registered(&TABLE), [200]);
        // the freed slot is used again
        let c = TABLE.register(300);
        assert_eq!(registered(&TABLE), [300, 200]);
        drop((b, c));
        assert!(registered(&TABLE).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_full_table_leaves_further_groups_out() {
        static TABLE: Groups = Groups::new();
        let mut guards: Vec<_> = (0..MAX_GROUPS as i32)
            .map(|i| TABLE.register(1000 + i))
            .collect();
        let extra = TABLE.register(5);
        assert_eq!(registered(&TABLE).len(), MAX_GROUPS);
        assert!(!registered(&TABLE).contains(&5));
        // dropping the guard of a group that never got a slot frees none
        drop(extra);
        assert_eq!(registered(&TABLE).len(), MAX_GROUPS);
        guards.pop();
        let _late = TABLE.register(5);
        assert!(registered(&TABLE).contains(&5));
    }

    #[cfg(unix)]
    #[test]
    fn a_second_press_ends_forge_at_once_when_nothing_is_being_started() {
        static TABLE: Groups = Groups::new();
        let _group = TABLE.register(100);
        TABLE.start();
        assert!(!TABLE.started(), "no press: nothing to end");
        let mut killed = Vec::new();
        assert!(TABLE.second_press(|pgid| killed.push(pgid)));
        assert_eq!(killed, [100]);
    }

    #[cfg(unix)]
    #[test]
    fn a_second_press_during_a_start_leaves_the_end_to_the_last_one() {
        static TABLE: Groups = Groups::new();
        let _earlier = TABLE.register(100);
        TABLE.start();
        TABLE.start();
        let mut killed = Vec::new();
        assert!(!TABLE.second_press(|pgid| killed.push(pgid)));
        assert_eq!(killed, [100]);
        let _first = TABLE.register(200);
        assert!(!TABLE.started(), "another start is under way");
        let _second = TABLE.register(300);
        assert!(TABLE.started());
        assert_eq!(registered(&TABLE), [100, 200, 300]);
    }

    #[cfg(unix)]
    #[test]
    fn ids_that_would_signal_more_than_one_group_are_not_registered() {
        static TABLE: Groups = Groups::new();
        // `kill(-1, ..)` is every process, `kill(0, ..)` forge's own group.
        let _guards = [-7, 0, 1].map(|pgid| TABLE.register(pgid));
        assert!(registered(&TABLE).is_empty());
    }
}
