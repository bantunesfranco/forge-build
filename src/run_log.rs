//! The log directory of one command run (design, "Logs").
//!
//! A command that builds makes `<build dir>/logs/<YYYYMMDDTHHMMSSZ>/` holding
//! `build.log`, `timings.tsv` and a `deps/` directory of per-dependency
//! logs. The newest [`KEEP_RUNS`] run directories are kept.
//!
//! Logs never make a build fail: if the directory cannot be created or a write
//! fails, one warning goes to stderr and the log turns into a no-op for the
//! rest of the run. Nothing here returns an error to the caller.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// How many run directories stay in `logs/`.
pub const KEEP_RUNS: usize = 5;

/// The directory of the dependency logs, in the run directory.
const DEPS_DIR: &str = "deps";

/// How many `-N` suffixes are tried before giving up on a second's name.
const MAX_SUFFIX: u32 = 10_000;

/// What `build.log` says about the run before the first entry. The forge
/// version and the start time are filled in by [`RunLog::attach`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunHeader {
    /// The command line as the user typed it.
    pub command_line: String,
    /// The build profile (`debug`, `release`, ...).
    pub profile: String,
    /// The target platform, for example `x86_64-linux`.
    pub target: String,
}

impl RunHeader {
    pub fn new(
        command_line: impl Into<String>,
        profile: impl Into<String>,
        target: impl Into<String>,
    ) -> RunHeader {
        RunHeader {
            command_line: command_line.into(),
            profile: profile.into(),
            target: target.into(),
        }
    }
}

/// This process's command line, arguments with spaces in double quotes. An
/// argument that is not valid Unicode is shown with replacement characters.
pub fn command_line_from_args() -> String {
    std::env::args_os()
        .map(|a| {
            let a = a.to_string_lossy().into_owned();
            if a.is_empty() || a.contains(char::is_whitespace) {
                format!("\"{a}\"")
            } else {
                a
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a `timings.tsv` row measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingKind {
    Compile,
    Archive,
    Link,
    Copy,
    CmakeConfigure,
    CmakeBuild,
    Probe,
    Test,
}

impl TimingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TimingKind::Compile => "compile",
            TimingKind::Archive => "archive",
            TimingKind::Link => "link",
            TimingKind::Copy => "copy",
            TimingKind::CmakeConfigure => "cmake-configure",
            TimingKind::CmakeBuild => "cmake-build",
            TimingKind::Probe => "probe",
            TimingKind::Test => "test",
        }
    }
}

/// How a `timings.tsv` row ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingResult {
    Ok,
    Failed,
    /// Skipped by early cutoff.
    Cutoff,
    /// A dependency result that was reused.
    Cached,
    /// Stopped by Ctrl-C.
    Interrupted,
}

impl TimingResult {
    pub fn as_str(self) -> &'static str {
        match self {
            TimingResult::Ok => "ok",
            TimingResult::Failed => "failed",
            TimingResult::Cutoff => "cutoff",
            TimingResult::Cached => "cached",
            TimingResult::Interrupted => "interrupted",
        }
    }
}

/// One line of `timings.tsv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimingRow {
    /// Milliseconds from the start of the run to the start of this step
    /// (see [`RunLog::elapsed_ms`]).
    pub start_ms: u64,
    pub duration_ms: u64,
    pub kind: TimingKind,
    /// The output path, or the dependency or program name.
    pub name: String,
    pub result: TimingResult,
}

type Sink = Box<dyn Write + Send>;

/// One thing to write, kept while the log has no directory yet.
enum Item {
    /// A block of text for `build.log`.
    Entry(String),
    /// A finished `timings.tsv` line.
    Timing(String),
    /// Text for the end of a named file of the run directory.
    File { name: String, text: String },
    /// A whole file of `deps/`.
    Dep { file: String, text: String },
}

struct State {
    build: Sink,
    timings: Sink,
    /// Files made by [`RunLog::append_file`], by name.
    files: BTreeMap<String, File>,
}

impl State {
    fn write(&mut self, dir: &Path, item: Item) -> io::Result<()> {
        match item {
            Item::Entry(text) => {
                self.build.write_all(text.as_bytes())?;
                if !text.ends_with('\n') {
                    self.build.write_all(b"\n")?;
                }
                self.build.flush()
            }
            Item::Timing(line) => {
                self.timings.write_all(line.as_bytes())?;
                self.timings.flush()
            }
            Item::File { name, text } => {
                let file = match self.files.entry(name) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => {
                        let file = open_append(&dir.join(e.key()))?;
                        e.insert(file)
                    }
                };
                file.write_all(text.as_bytes())?;
                if !text.ends_with('\n') {
                    file.write_all(b"\n")?;
                }
                Ok(())
            }
            Item::Dep { file, text } => {
                let deps = dir.join(DEPS_DIR);
                fs::create_dir_all(&deps)?;
                fs::write(deps.join(file), text)
            }
        }
    }
}

struct Inner {
    dir: PathBuf,
    state: Mutex<State>,
    /// Set by the first failure; the log does nothing from then on.
    disabled: AtomicBool,
    #[cfg(test)]
    warnings: std::sync::atomic::AtomicUsize,
}

impl Inner {
    fn new(dir: PathBuf, build: Sink, timings: Sink) -> Inner {
        Inner {
            dir,
            state: Mutex::new(State {
                build,
                timings,
                files: BTreeMap::new(),
            }),
            disabled: AtomicBool::new(false),
            #[cfg(test)]
            warnings: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn live(&self) -> bool {
        !self.disabled.load(Ordering::Acquire)
    }

    fn write(&self, item: Item) {
        if !self.live() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Another thread may have failed while this one waited for the lock.
        if !self.live() {
            return;
        }
        if let Err(e) = state.write(&self.dir, item) {
            self.fail(&e);
        }
    }

    /// Warns (the first time only) and turns the log off.
    fn fail(&self, err: &io::Error) {
        if !self.disabled.swap(true, Ordering::AcqRel) {
            #[cfg(test)]
            self.warnings.fetch_add(1, Ordering::Relaxed);
            warn(&self.dir, err);
        }
    }
}

/// The log of one run. All methods take `&self` and may be called from
/// several threads.
///
/// A log is made [`pending`](RunLog::pending) as soon as the command starts,
/// before the build directory is known: what is recorded until
/// [`attach`](RunLog::attach) is kept in memory and written, in order, once the
/// run directory exists. A log that is never attached writes nothing.
pub struct RunLog {
    started: Instant,
    /// The wall-clock time of `started`, in seconds since the epoch: it names
    /// the run directory and is the header's start time.
    started_secs: u64,
    /// What was recorded before `attach`. `None` for a log that is disabled,
    /// attached or failed to attach.
    pending: Mutex<Option<Vec<Item>>>,
    /// Set once by `attach`, while `pending` is held.
    inner: OnceLock<Inner>,
    /// The dependency step that failed (its dependency and step names), for
    /// the closing note. Kept by name: the step may have failed before the
    /// run directory existed.
    failed_step: Mutex<Option<(String, String)>>,
}

impl fmt::Debug for RunLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunLog").finish_non_exhaustive()
    }
}

impl RunLog {
    fn new(started_secs: u64, pending: bool) -> RunLog {
        RunLog {
            started: Instant::now(),
            started_secs,
            pending: Mutex::new(pending.then(Vec::new)),
            inner: OnceLock::new(),
            failed_step: Mutex::new(None),
        }
    }

    /// A log that records nothing, for commands that don't log and for tests.
    pub fn disabled() -> RunLog {
        RunLog::new(0, false)
    }

    /// A log that has no directory yet. Its clock starts now, and the run is
    /// named after this moment.
    pub fn pending() -> RunLog {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        RunLog::new(secs, true)
    }

    /// Makes a pending log and attaches it to `build_dir`.
    pub fn start(build_dir: &Path, header: RunHeader) -> RunLog {
        let log = RunLog::pending();
        log.attach(build_dir, header);
        log
    }

    /// Creates the run directory below `<build_dir>/logs/`, writes the header,
    /// then what was recorded so far, and prunes old runs; from here on
    /// everything is written as it comes. If that fails, warns once and the log
    /// turns into a no-op. Does nothing to a log that is disabled or already
    /// attached.
    pub fn attach(&self, build_dir: &Path, header: RunHeader) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(buffered) = pending.take() else {
            return;
        };
        let secs = self.started_secs;
        let logs = build_dir.join("logs");
        let opened = (|| -> io::Result<(PathBuf, Sink, Sink)> {
            fs::create_dir_all(&logs)?;
            let dir = create_run_dir(&logs, &run_dir_stamp(secs))?;
            let mut build = open_append(&dir.join("build.log"))?;
            build.write_all(header_text(&header, secs).as_bytes())?;
            let mut timings = open_append(&dir.join("timings.tsv"))?;
            timings.write_all(TIMINGS_HEADER.as_bytes())?;
            Ok((dir, Box::new(build), Box::new(timings)))
        })();
        match opened {
            Ok((dir, build, timings)) => {
                prune(&logs, KEEP_RUNS, &dir);
                let inner = Inner::new(dir, build, timings);
                for item in buffered {
                    inner.write(item);
                }
                // `pending` is held, so nothing sets it in between.
                let _ = self.inner.set(inner);
            }
            Err(e) => warn(&logs, &e),
        }
    }

    #[cfg(test)]
    fn with_sinks(started: Instant, dir: PathBuf, build: Sink, timings: Sink) -> RunLog {
        let mut log = RunLog::new(0, false);
        log.started = started;
        let _ = log.inner.set(Inner::new(dir, build, timings));
        log
    }

    /// The run directory, or `None` if the log is off or not attached yet (so
    /// a message never points at a log that isn't there).
    pub fn dir(&self) -> Option<&Path> {
        self.live().map(|i| i.dir.as_path())
    }

    /// The path of this run's `build.log`, or `None` if there is no log.
    pub fn build_log_path(&self) -> Option<PathBuf> {
        self.dir().map(|d| d.join("build.log"))
    }

    /// Milliseconds since the log was made, for [`TimingRow::start_ms`].
    pub fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Appends a block of text to `build.log`; a newline is added if the text
    /// doesn't end with one.
    pub fn entry(&self, text: &str) {
        self.record(Item::Entry(text.to_string()));
    }

    /// Appends one row to `timings.tsv`.
    pub fn timing(&self, row: TimingRow) {
        self.record(Item::Timing(timing_line(&row)));
    }

    /// Appends `text` to the file `name` in the run directory (`test.log`),
    /// creating it first. A newline is added if the text doesn't end with one.
    pub fn append_file(&self, name: &str, text: &str) {
        self.record(Item::File {
            name: sanitize_file_name(name),
            text: text.to_string(),
        });
    }

    /// The name of the log of `step` (`configure`, `build`, `probe`) of
    /// dependency `name`, relative to the run directory, as `build.log` names
    /// it. `name` and `step` are made safe for a file name.
    pub fn dep_log_name(&self, name: &str, step: &str) -> String {
        format!("{DEPS_DIR}/{}", dep_file_name(name, step))
    }

    /// Where the log of `step` of dependency `name` is, or `None` if there is
    /// no run directory (the log is off, or not attached yet).
    pub fn dep_log_path(&self, name: &str, step: &str) -> Option<PathBuf> {
        Some(self.dir()?.join(DEPS_DIR).join(dep_file_name(name, step)))
    }

    /// Writes `text` as the log of `step` of dependency `name`, replacing an
    /// earlier one, and returns where it went. That is `None` if logging is
    /// off or the file cannot be written (which warns once and turns logging
    /// off), and while the log is pending: the file is written on attach.
    pub fn dep_output(&self, name: &str, step: &str, text: &str) -> Option<PathBuf> {
        self.record(Item::Dep {
            file: dep_file_name(name, step),
            text: text.to_string(),
        });
        self.dep_log_path(name, step)
    }

    /// Remembers that `step` of dependency `name` failed: its log, not
    /// `build.log`, is what the closing note names.
    pub fn note_failed_step(&self, name: &str, step: &str) {
        *self
            .failed_step
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((name.to_string(), step.to_string()));
    }

    /// The log of the failed dependency step, if one was noted and its file
    /// can exist (logging is on and the run directory is made).
    pub fn failed_step_log(&self) -> Option<PathBuf> {
        let (name, step) = self
            .failed_step
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        self.dep_log_path(&name, &step)
    }

    fn live(&self) -> Option<&Inner> {
        self.inner.get().filter(|i| i.live())
    }

    /// Writes `item`, or keeps it if the log is pending.
    fn record(&self, item: Item) {
        if let Some(inner) = self.inner.get() {
            return inner.write(item);
        }
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        // `attach` may have finished while this waited for the lock.
        if let Some(inner) = self.inner.get() {
            drop(pending);
            return inner.write(item);
        }
        if let Some(buffer) = pending.as_mut() {
            buffer.push(item);
        }
    }
}

fn warn(dir: &Path, err: &io::Error) {
    eprintln!(
        "warning: cannot write build logs in {}: {err}; continuing without them",
        crate::executor::path_arg(dir)
    );
}

/// `<name>-<step>.log`, both parts made safe for a file name.
fn dep_file_name(name: &str, step: &str) -> String {
    format!(
        "{}-{}.log",
        sanitize_file_name(name),
        sanitize_file_name(step)
    )
}

const TIMINGS_HEADER: &str = "start_ms\tduration_ms\tkind\tname\tresult\n";

fn open_append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

fn header_text(h: &RunHeader, secs: u64) -> String {
    format!(
        "forge {}\ncommand: {}\nprofile: {}\ntarget: {}\nstarted: {}\n\n",
        env!("CARGO_PKG_VERSION"),
        h.command_line,
        h.profile,
        h.target,
        iso_timestamp(secs),
    )
}

fn timing_line(row: &TimingRow) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\n",
        row.start_ms,
        row.duration_ms,
        row.kind.as_str(),
        escape_field(&row.name),
        row.result.as_str(),
    )
}

/// Tabs and line breaks would break the row apart, so they become `\t`, `\n`
/// and `\r`. Backslashes are left as they are: Windows paths are full of them.
fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

/// ASCII letters, digits, `.`, `_` and `-` are kept; anything else (path
/// separators, spaces, `:`) becomes `_`. A name that would be empty or all
/// dots becomes `_`.
fn sanitize_file_name(s: &str) -> String {
    let mapped: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if mapped.chars().all(|c| c == '.') {
        "_".to_string()
    } else {
        mapped
    }
}

/// `(year, month, day)` of a day count since 1970-01-01 (proleptic Gregorian;
/// Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The calendar fields of a UTC time given as seconds since the epoch.
fn utc_fields(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    let (y, mo, d) = civil_from_days(days);
    (y, mo, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `20261223T190512Z`.
pub(crate) fn run_dir_stamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_fields(secs);
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z")
}

/// `2026-12-23T19:05:12Z`.
fn iso_timestamp(secs: u64) -> String {
    let (y, mo, d, h, mi, s) = utc_fields(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Creates `logs/<stamp>`, or `logs/<stamp>-2`, `-3`, ... if that exists.
/// The suffix goes after the highest one used for this stamp, so a name that
/// pruning freed is not reused and the newest run keeps the greatest name.
/// `create_dir` fails if the directory exists, so two runs never share one.
fn create_run_dir(logs: &Path, stamp: &str) -> io::Result<PathBuf> {
    let used = fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (s, n) = run_dir_key(&name)?;
            (s == stamp).then_some(n)
        })
        .max()
        .unwrap_or(0);
    for n in used.max(1) as u32..=MAX_SUFFIX {
        let name = if n == 1 {
            stamp.to_string()
        } else {
            format!("{stamp}-{n}")
        };
        let path = logs.join(name);
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("no free run directory name starting with {stamp}"),
    ))
}

/// Sort key of a run directory name `YYYYMMDDTHHMMSSZ[-N]`: the stamp, then
/// the suffix as a number (no suffix counts as 1) so `-10` follows `-9`.
/// `None` for any other name.
fn run_dir_key(name: &str) -> Option<(&str, u64)> {
    let stamp = name.get(..16)?;
    let b = stamp.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !(digits(0..8) && b[8] == b'T' && digits(9..15) && b[15] == b'Z') {
        return None;
    }
    let rest = &name[16..];
    if rest.is_empty() {
        return Some((stamp, 1));
    }
    let n = rest.strip_prefix('-')?;
    if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((stamp, n.parse().ok()?))
}

/// Deletes the run directories in `logs` beyond the newest `keep`. Only
/// directories whose names are run names are considered; `current` is never
/// deleted. Failures are ignored.
fn prune(logs: &Path, keep: usize, current: &Path) {
    let Ok(entries) = fs::read_dir(logs) else {
        return;
    };
    let mut runs: Vec<(String, u64, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let (stamp, n) = run_dir_key(&name)?;
            Some((stamp.to_string(), n, e.path()))
        })
        .collect();
    runs.sort();
    let excess = runs.len().saturating_sub(keep);
    for (_, _, path) in runs.into_iter().take(excess) {
        if path != current {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicUsize};

    #[test]
    fn civil_dates_on_known_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    /// Walks the calendar one day at a time (with the Gregorian leap rule:
    /// 2000 is a leap year, 2100 is not) and compares.
    #[test]
    fn civil_dates_match_a_day_by_day_calendar() {
        let leap = |y: i64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let (mut y, mut m, mut d) = (1970i64, 1u32, 1u32);
        for days in 0..70_000i64 {
            assert_eq!(civil_from_days(days), (y, m, d), "day {days}");
            let dim = match m {
                2 if leap(y) => 29,
                2 => 28,
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            d += 1;
            if d > dim {
                d = 1;
                m += 1;
                if m > 12 {
                    m = 1;
                    y += 1;
                }
            }
        }
        // The loop crossed 2100-02-28 -> 2100-03-01.
        assert!(y > 2100);
    }

    #[test]
    fn stamps_and_iso_times() {
        assert_eq!(run_dir_stamp(0), "19700101T000000Z");
        assert_eq!(run_dir_stamp(951_782_400), "20000229T000000Z");
        assert_eq!(run_dir_stamp(1_700_000_000), "20231114T221320Z");
        assert_eq!(run_dir_stamp(1_709_164_799), "20240228T235959Z");
        assert_eq!(run_dir_stamp(1_709_164_800), "20240229T000000Z");
        assert_eq!(iso_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(iso_timestamp(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn run_names_are_recognised_exactly() {
        assert_eq!(
            run_dir_key("20261223T190512Z"),
            Some(("20261223T190512Z", 1))
        );
        assert_eq!(
            run_dir_key("20261223T190512Z-2"),
            Some(("20261223T190512Z", 2))
        );
        assert_eq!(
            run_dir_key("20261223T190512Z-10"),
            Some(("20261223T190512Z", 10))
        );
        for bad in [
            "",
            "notes",
            "20261223T190512",
            "20261223T190512Z-",
            "20261223T190512Z-x",
            "20261223T190512Z-1x",
            "20261223T190512Z2",
            "2026122XT190512Z",
            "20261223t190512Z",
            "20261223T190512Z-99999999999999999999999",
            "20261223T19051é2Z",
        ] {
            assert_eq!(run_dir_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_numbered_suffix() {
        let tmp = tempfile::tempdir().unwrap();
        let a = create_run_dir(tmp.path(), "20261223T190512Z").unwrap();
        let b = create_run_dir(tmp.path(), "20261223T190512Z").unwrap();
        let c = create_run_dir(tmp.path(), "20261223T190512Z").unwrap();
        assert_eq!(a.file_name().unwrap(), "20261223T190512Z");
        assert_eq!(b.file_name().unwrap(), "20261223T190512Z-2");
        assert_eq!(c.file_name().unwrap(), "20261223T190512Z-3");
        assert!(a.is_dir() && b.is_dir() && c.is_dir());
    }

    #[test]
    fn a_name_that_pruning_freed_is_not_reused_in_the_same_second() {
        let tmp = tempfile::tempdir().unwrap();
        let stamp = "20261223T190512Z";
        let mut last = create_run_dir(tmp.path(), stamp).unwrap();
        for _ in 0..7 {
            prune(tmp.path(), 3, &last);
            let next = create_run_dir(tmp.path(), stamp).unwrap();
            assert!(
                next.file_name() > last.file_name(),
                "{next:?} after {last:?}"
            );
            last = next;
        }
        prune(tmp.path(), 3, &last);
        let mut left: Vec<String> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort_by_key(|n| run_dir_key(n).map(|(_, n)| n));
        assert_eq!(
            left,
            [
                "20261223T190512Z-6",
                "20261223T190512Z-7",
                "20261223T190512Z-8"
            ]
        );
    }

    #[test]
    fn pruning_orders_the_suffixes_numerically() {
        let tmp = tempfile::tempdir().unwrap();
        let logs = tmp.path();
        let names = [
            "20260101T000000Z",
            "20260101T000000Z-2",
            "20260101T000000Z-9",
            "20260101T000000Z-10",
            "20260101T000000Z-11",
            "20260102T000000Z",
        ];
        for n in names {
            fs::create_dir(logs.join(n)).unwrap();
        }
        prune(logs, 3, &logs.join("20260102T000000Z"));
        let mut left: Vec<String> = fs::read_dir(logs)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "20260101T000000Z-10",
                "20260101T000000Z-11",
                "20260102T000000Z"
            ]
        );
    }

    #[test]
    fn pruning_never_deletes_the_current_run() {
        let tmp = tempfile::tempdir().unwrap();
        // A clock that went backwards: the new run has the oldest name.
        for n in ["20260101T000000Z", "20260102T000000Z", "20260103T000000Z"] {
            fs::create_dir(tmp.path().join(n)).unwrap();
        }
        prune(tmp.path(), 2, &tmp.path().join("20260101T000000Z"));
        assert!(tmp.path().join("20260101T000000Z").is_dir());
        assert!(tmp.path().join("20260102T000000Z").is_dir());
        assert!(tmp.path().join("20260103T000000Z").is_dir());
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(sanitize_file_name("glfw"), "glfw");
        assert_eq!(sanitize_file_name("lib-z_1.3"), "lib-z_1.3");
        assert_eq!(sanitize_file_name("a/b\\c:d e"), "a_b_c_d_e");
        assert_eq!(sanitize_file_name("../x"), ".._x");
        assert_eq!(sanitize_file_name(".."), "_");
        assert_eq!(sanitize_file_name("."), "_");
        assert_eq!(sanitize_file_name(""), "_");
        assert_eq!(sanitize_file_name("é"), "_");
    }

    #[test]
    fn fields_are_escaped() {
        assert_eq!(escape_field("a\tb\nc\r"), "a\\tb\\nc\\r");
        assert_eq!(escape_field(r"C:\out\a.o"), r"C:\out\a.o");
    }

    /// Accepts `ok` bytes, then fails every write.
    struct Failing {
        ok: usize,
        writes: Arc<AtomicUsize>,
    }

    impl Write for Failing {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.ok >= buf.len() {
                self.ok -= buf.len();
                Ok(buf.len())
            } else {
                Err(io::Error::other("disk full"))
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A log made at the wall-clock time `secs`, attached to `build_dir`.
    fn start_at(build_dir: &Path, secs: u64) -> RunLog {
        let log = RunLog::new(secs, true);
        log.attach(
            build_dir,
            RunHeader::new("forge build", "debug", "linux-x86_64"),
        );
        log
    }

    fn row() -> TimingRow {
        TimingRow {
            start_ms: 0,
            duration_ms: 1,
            kind: TimingKind::Link,
            name: "app".into(),
            result: TimingResult::Ok,
        }
    }

    #[test]
    fn a_failed_write_warns_once_and_turns_the_log_off() {
        let tmp = tempfile::tempdir().unwrap();
        let build_writes = Arc::new(AtomicUsize::new(0));
        let timing_writes = Arc::new(AtomicUsize::new(0));
        let log = RunLog::with_sinks(
            Instant::now(),
            tmp.path().to_path_buf(),
            Box::new(Failing {
                ok: 0,
                writes: build_writes.clone(),
            }),
            Box::new(Failing {
                ok: usize::MAX,
                writes: timing_writes.clone(),
            }),
        );
        let warnings = || log.inner.get().unwrap().warnings.load(Ordering::SeqCst);
        assert!(log.dir().is_some());

        log.entry("first");
        assert_eq!(warnings(), 1);
        assert!(log.dir().is_none(), "no message may point at a dead log");

        // Everything after that is a no-op: no more warnings, no more writes,
        // not even to the sink that still works.
        log.entry("second");
        log.timing(row());
        assert!(log.dep_output("x", "y", "text").is_none());
        assert_eq!(warnings(), 1);
        assert_eq!(timing_writes.load(Ordering::SeqCst), 0);
        assert_eq!(build_writes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failing_timing_row_disables_the_build_log_too() {
        let tmp = tempfile::tempdir().unwrap();
        let build_writes = Arc::new(AtomicUsize::new(0));
        let log = RunLog::with_sinks(
            Instant::now(),
            tmp.path().to_path_buf(),
            Box::new(Failing {
                ok: usize::MAX,
                writes: build_writes.clone(),
            }),
            Box::new(Failing {
                ok: 0,
                writes: Arc::new(AtomicUsize::new(0)),
            }),
        );
        log.timing(row());
        log.entry("after");
        assert_eq!(build_writes.load(Ordering::SeqCst), 0);
        assert_eq!(log.inner.get().unwrap().warnings.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_dependency_log_that_cannot_be_created_warns_once() {
        let tmp = tempfile::tempdir().unwrap();
        let log = start_at(tmp.path(), 1_700_000_000);
        let dir = log.dir().unwrap().to_path_buf();
        assert_eq!(dir.file_name().unwrap(), "20231114T221320Z");
        // `deps` is a file, so nothing can be created in it.
        fs::write(dir.join("deps"), "in the way").unwrap();

        assert!(log.dep_output("zlib", "probe", "x").is_none());
        assert!(log.dir().is_none());
        assert!(log.dep_output("zlib", "build", "x").is_none());
        assert_eq!(log.inner.get().unwrap().warnings.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn two_starts_in_the_same_second_get_different_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let start = || start_at(tmp.path(), 1_700_000_000);
        let a = start();
        let b = start();
        assert_eq!(a.dir().unwrap().file_name().unwrap(), "20231114T221320Z");
        assert_eq!(b.dir().unwrap().file_name().unwrap(), "20231114T221320Z-2");
    }

    #[test]
    fn the_header_lists_version_command_profile_target_and_time() {
        let text = header_text(
            &RunHeader::new("forge build -j4", "release", "windows-x86_64"),
            1_700_000_000,
        );
        assert_eq!(
            text,
            format!(
                "forge {}\ncommand: forge build -j4\nprofile: release\n\
                 target: windows-x86_64\nstarted: 2023-11-14T22:13:20Z\n\n",
                env!("CARGO_PKG_VERSION")
            )
        );
    }
}
