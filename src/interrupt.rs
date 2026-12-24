//! Ctrl-C (`docs/superpowers/specs/2026-12-25-ctrl-c-design.md`). The first
//! press sets a flag that the loops which start work read through an
//! [`Interrupt`]; a second press kills the registered test process groups and
//! ends forge with code 130. Nothing changes until [`install`] is called, nor
//! then if forge was started with `SIGINT` ignored.
//!
//! On Unix the handler runs in signal context, so everything it reaches is
//! limited to atomics, `kill` and `_exit`: no allocation, lock or output.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

#[cfg(unix)]
use std::sync::atomic::AtomicI32;

/// The exit code of an interrupted forge: what shells report for `SIGINT`.
pub const EXIT_CODE: i32 = 130;

/// What the presses of one flag have come to.
#[derive(Debug)]
struct State {
    pressed: AtomicBool,
    /// How many [`PassThrough`] guards are alive.
    pass_through: AtomicUsize,
}

impl State {
    const fn new() -> State {
        State {
            pressed: AtomicBool::new(false),
            pass_through: AtomicUsize::new(0),
        }
    }

    fn press(&self) -> Press {
        if self.pass_through.load(Ordering::SeqCst) > 0 {
            Press::Ignored
        } else if self.pressed.swap(true, Ordering::SeqCst) {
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
    /// A [`PassThrough`] guard is alive: nothing happened.
    Ignored,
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
        self.state().pressed.load(Ordering::SeqCst)
    }

    /// Sets the flag, also while passing through.
    pub fn set(&self) {
        self.state().pressed.store(true, Ordering::SeqCst);
    }

    /// What one Ctrl-C does to the flag; the handler calls this. It never
    /// ends the process itself: on [`Press::Second`] that is the caller's job.
    pub fn press(&self) -> Press {
        self.state().press()
    }

    /// Ignores presses until the guard is dropped, for while `forge run`'s
    /// program runs: the program gets Ctrl-C from the terminal and decides.
    /// A flag that is set already stays set.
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

/// Presses are ignored while this is alive ([`Interrupt::pass_through`]).
#[derive(Debug)]
#[must_use = "presses are ignored only while the guard is alive"]
pub struct PassThrough(Interrupt);

impl Drop for PassThrough {
    fn drop(&mut self) {
        self.0.state().pass_through.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How many test process groups can be registered at once.
#[cfg(unix)]
const SLOTS: usize = 256;

/// The process groups the second press kills; 0 is a free slot.
#[cfg(unix)]
struct Groups([AtomicI32; SLOTS]);

#[cfg(unix)]
impl Groups {
    const fn new() -> Groups {
        Groups([const { AtomicI32::new(0) }; SLOTS])
    }

    fn register(&'static self, pgid: i32) -> GroupGuard {
        // Negated for `kill`, 1 would be every process and 0 forge's own group.
        let slot = (pgid > 1)
            .then(|| {
                self.0.iter().find(|slot| {
                    slot.compare_exchange(0, pgid, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                })
            })
            .flatten();
        GroupGuard { slot }
    }

    fn for_each(&self, mut f: impl FnMut(i32)) {
        for slot in &self.0 {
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
/// too: it is not in the terminal's group. There are 256 slots; when all are
/// taken the group is left out, and would outlive a second press. On Windows
/// this does nothing: the job objects kill the tests when forge exits.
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

/// Installs the Ctrl-C handler; calling it again changes nothing. Unix:
/// `SIGINT`, unless it is ignored (as for `cmd &` in a script): then the
/// ignore is kept, as make does, and the flag is never set. Windows: Ctrl-C
/// and Ctrl-Break.
pub fn install() -> io::Result<()> {
    handler::install()
}

#[cfg(unix)]
mod handler {
    use std::{io, mem, ptr};

    use super::{EXIT_CODE, GROUPS, PROCESS, Press};

    /// Runs in signal context: atomics, `kill` and `_exit` only.
    extern "C" fn on_sigint(_signal: libc::c_int) {
        if PROCESS.press() == Press::Second {
            GROUPS.for_each(|pgid| {
                // SAFETY: `kill` takes plain integers and touches no memory of
                // ours. A negative pid addresses the process group.
                unsafe { libc::kill(-pgid, libc::SIGKILL) };
            });
            // SAFETY: `_exit` takes a plain integer and, unlike `exit`, is
            // safe to call from a signal handler.
            unsafe { libc::_exit(EXIT_CODE) };
        }
    }

    pub fn install() -> io::Result<()> {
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
        action.sa_sigaction = on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // Interrupted calls are restarted rather than failing with `EINTR`.
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: the set is ours to write.
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        // SAFETY: `action` is filled in and outlives the call, the handler is
        // async-signal-safe, and the old action is not asked for.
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
    fn presses_are_ignored_while_passing_through() {
        let interrupt = Interrupt::new();
        let outer = interrupt.pass_through();
        let inner = interrupt.clone().pass_through();
        assert_eq!(interrupt.press(), Press::Ignored);
        assert_eq!(interrupt.press(), Press::Ignored);
        drop(inner);
        assert_eq!(interrupt.press(), Press::Ignored);
        assert!(!interrupt.is_set());
        drop(outer);
        assert_eq!(interrupt.press(), Press::First);
        assert!(interrupt.is_set());
    }

    #[test]
    fn passing_through_keeps_an_earlier_press() {
        let interrupt = Interrupt::new();
        interrupt.press();
        let guard = interrupt.pass_through();
        assert_eq!(interrupt.press(), Press::Ignored);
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
        let mut guards: Vec<_> = (0..SLOTS as i32)
            .map(|i| TABLE.register(1000 + i))
            .collect();
        let extra = TABLE.register(5);
        assert_eq!(registered(&TABLE).len(), SLOTS);
        assert!(!registered(&TABLE).contains(&5));
        // dropping the guard of a group that never got a slot frees none
        drop(extra);
        assert_eq!(registered(&TABLE).len(), SLOTS);
        guards.pop();
        let _late = TABLE.register(5);
        assert!(registered(&TABLE).contains(&5));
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
