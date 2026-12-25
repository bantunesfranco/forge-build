//! Dependency preparation per kind (spec 10).

pub mod cache;
pub mod cmake;
pub mod git;
pub mod local;
pub mod lockfile;
pub mod system;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    config::{
        ConfigError, Diagnostics,
        schema::{DepSource, Manifest},
        types::DepKind,
    },
    configure::model::{Configured, IncludeDir, Settings, UnitKind, reachable, test_roots},
    executor::Executor,
    fingerprint::compiler_identity,
    interrupt::Interrupt,
    project::Project,
    run_log::{RunLog, TimingKind, TimingResult, TimingRow},
};

use cache::DepCache;
use cmake::build_cmake;
use git::{checkout, pin};
use local::prepare_local;
use lockfile::{LOCK_FILE, Lockfile};
use system::prepare_system;

/// What an external dependency adds to its public interface once it is ready.
#[derive(Debug, Default, Clone)]
pub struct Prepared {
    pub include: Vec<IncludeDir>,
    pub lib_files: Vec<PathBuf>,
    pub lib_dirs: Vec<PathBuf>,
    pub libs: Vec<String>,
    pub extra: Settings,
    /// A `system` dependency that `pkg-config` found: the module name it was
    /// found by (what a `.pc` file lists in `Requires`).
    pub pkg_config: Option<String>,
    /// A `cmake` dependency that `Phase::Configure` has not built yet.
    pub not_built: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// `graph` and `explain`: dependencies are fetched and found, but none is
    /// built.
    Configure,
    /// `compdb`: like `Configure`, except that a `cmake` dependency that an
    /// earlier build left behind, and whose configuration still matches, is
    /// read from its build directory instead of being marked `not_built`.
    /// Nothing is run or written.
    Reuse,
    Build,
}

/// How a dependency step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepEnd {
    Ok,
    /// With the exit code of the program, if it ran and exited.
    Failed(Option<i32>),
    /// Ctrl-C was pressed while it ran: however it ended, its result is not
    /// used.
    Interrupted,
}

/// A finished dependency step, for the run log.
pub(crate) struct Step<'a> {
    /// `Probe`, `CmakeConfigure` or `CmakeBuild`.
    pub kind: TimingKind,
    /// The dependency's name.
    pub name: &'a str,
    /// [`RunLog::elapsed_ms`] when the step began.
    pub start_ms: u64,
    pub duration: Duration,
    pub end: StepEnd,
    /// Every command the step ran, with what it printed.
    pub output: &'a str,
}

/// What `build.log` calls a kind of step, and the suffix of its log file.
fn step_names(kind: TimingKind) -> (&'static str, &'static str) {
    match kind {
        TimingKind::CmakeConfigure => ("cmake configure", "configure"),
        TimingKind::CmakeBuild => ("cmake build", "build"),
        _ => ("probe", "probe"),
    }
}

impl Step<'_> {
    fn names(&self) -> (&'static str, &'static str) {
        step_names(self.kind)
    }

    /// The `build.log` line:
    /// `== probe zlib (2.31s, ok) -> deps/zlib-probe.log`.
    fn line(&self, log: &RunLog) -> String {
        let (label, file) = self.names();
        let result = match self.end {
            StepEnd::Ok => "ok".to_string(),
            StepEnd::Failed(Some(code)) => format!("FAILED (exit {code})"),
            StepEnd::Failed(None) => "FAILED".to_string(),
            StepEnd::Interrupted => "interrupted".to_string(),
        };
        format!(
            "== {label} {} ({:.2}s, {result}) -> {}",
            self.name,
            self.duration.as_secs_f64(),
            log.dep_log_name(self.name, file)
        )
    }
}

/// Writes the step's log file, its `build.log` line and its `timings.tsv`
/// row. Returns where the log file went, `None` if there is none (logging is
/// off, or the run directory does not exist yet). The log of a failed step is
/// the one the closing note points at.
pub(crate) fn record_step(log: &RunLog, step: &Step) -> Option<PathBuf> {
    let (_, file) = step.names();
    let path = log.dep_output(step.name, file, step.output);
    log.entry(&step.line(log));
    let result = match step.end {
        StepEnd::Ok => TimingResult::Ok,
        StepEnd::Failed(_) => TimingResult::Failed,
        StepEnd::Interrupted => TimingResult::Interrupted,
    };
    log.timing(TimingRow {
        start_ms: step.start_ms,
        duration_ms: u64::try_from(step.duration.as_millis()).unwrap_or(u64::MAX),
        kind: step.kind,
        name: step.name.to_string(),
        result,
    });
    if result == TimingResult::Failed {
        log.note_failed_step(step.name, file);
    }
    path
}

/// Records a step that was not run because its result was reused: a
/// `build.log` line, and a `timings.tsv` row that took no time. There is no
/// log file of the step.
pub(crate) fn record_cached(log: &RunLog, kind: TimingKind, name: &str) {
    let (label, _) = step_names(kind);
    log.entry(&format!("== {label} {name} (cached)"));
    log.timing(TimingRow {
        start_ms: log.elapsed_ms(),
        duration_ms: 0,
        kind,
        name: name.to_string(),
        result: TimingResult::Cached,
    });
}

/// A command as the dependency logs show it: `$`, the variables set for it,
/// the program and its arguments.
pub(crate) fn command_line(program: &str, args: &[String], env: &[(String, String)]) -> String {
    let mut words: Vec<String> = vec!["$".to_string()];
    words.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    words.push(program.to_string());
    words.extend(args.iter().cloned());
    words.join(" ")
}

/// The dependency units that some lib, bin or test reaches on this platform,
/// through `deps` of any visibility and through other dependencies. Only these
/// are prepared (spec 10): a dependency that only another platform uses may
/// have no files here at all. A test starts from its own `deps` and, when it
/// is scoped, those of its library.
pub fn reached(c: &Configured) -> BTreeSet<usize> {
    let ordinary = c
        .units
        .iter()
        .enumerate()
        .filter(|(_, u)| {
            matches!(
                u.kind,
                UnitKind::Lib | UnitKind::SharedLib | UnitKind::InterfaceLib | UnitKind::Bin
            )
        })
        .flat_map(|(index, _)| reachable(c, index));
    let tests = c.tests.iter().flat_map(|t| {
        test_roots(c, t)
            .into_iter()
            .flat_map(|root| std::iter::once(root).chain(reachable(c, root)))
    });
    ordinary.chain(tests).collect()
}

/// Prepares every reached dependency that is ready to be prepared, storing the
/// results in `project.prepared` (by unit index) and finding the files of
/// `sources` dependencies. Callers rebuild `project.targets` afterwards.
///
/// Git dependencies come first, in both phases (spec 11 step 7: `graph` and
/// `explain` need their files): each is pinned in `project.lock`, checked out
/// under `build/deps/<name>/source` and then prepared like a `path`
/// dependency. The lockfile is written once every git dependency succeeded.
///
/// A `system` dependency is found by `pkg-config` or CMake in whichever phase
/// comes first (both need its flags) and added to its public settings.
///
/// The local kinds need the same work in both phases and are done after the
/// first call, so the second call only looks. A `cmake` dependency is only
/// marked `not_built` in `Phase::Configure` (its own `include` keys still
/// reach its consumers); `Phase::Build` configures and builds it, and adds
/// the include directories CMake reports unless it declares its own.
/// `Phase::Reuse` does the same from the build directory of an earlier build,
/// without running CMake, and leaves the dependency `not_built` if there is
/// none or its configuration changed.
///
/// What the probes and builds found is kept in the build directory's
/// `deps.db` (see [`cache`]), written as each is found: a result is reused while
/// everything it depends on is as it was, unless `Project::refresh_deps` is
/// set.
///
/// Once `Project::interrupt` is set no step starts, a step that ends is not
/// recorded or reported as failed, and the result is
/// [`ConfigError::Interrupted`].
pub fn prepare_all(
    project: &mut Project,
    phase: Phase,
    exec: &dyn Executor,
    jobs: usize,
) -> Result<(), ConfigError> {
    if project.interrupt.is_set() {
        return Err(ConfigError::Interrupted);
    }
    let result = prepare_reached(project, phase, exec, jobs);
    // Whatever went wrong once Ctrl-C was pressed is its doing.
    if project.interrupt.is_set() {
        return Err(ConfigError::Interrupted);
    }
    result
}

/// What [`prepare_all`] does while it is not interrupted.
fn prepare_reached(
    project: &mut Project,
    phase: Phase,
    exec: &dyn Executor,
    jobs: usize,
) -> Result<(), ConfigError> {
    let reached = reached(&project.configured);
    let pending: Vec<usize> = (0..project.configured.units.len())
        .filter(|unit| reached.contains(unit))
        .filter(|&unit| {
            let u = &project.configured.units[unit];
            let UnitKind::Dep(kind) = u.kind else {
                return false;
            };
            let local = u
                .dep
                .as_ref()
                .is_some_and(|d| matches!(d.source, DepSource::Path(_) | DepSource::Git { .. }));
            let done = match kind {
                DepKind::Sources => !u.sources.is_empty(),
                DepKind::Cmake if phase != Phase::Configure => {
                    project.prepared.get(&unit).is_some_and(|p| !p.not_built)
                }
                _ => project.prepared.contains_key(&unit),
            };
            (local || kind == DepKind::System) && !done
        })
        .collect();

    fetch_git(project, &pending)?;

    // The dependency cache is for the probes and the builds; the compilers'
    // identity is asked once for all of them.
    let uses_cache = pending
        .iter()
        .any(|&unit| match project.configured.units[unit].kind {
            UnitKind::Dep(DepKind::System) => true,
            UnitKind::Dep(DepKind::Cmake) => phase == Phase::Build,
            _ => false,
        });
    let mut cache = if uses_cache {
        DepCache::open(project, compilers_identity(project, exec))
    } else {
        DepCache::unused()
    };
    let result = prepare_pending(project, phase, jobs, &pending, &mut cache);
    cache.save();
    result
}

/// What the compilers are: the identity of the C program and, if it is
/// another one, of the C++ program.
pub(crate) fn compilers_identity(project: &Project, exec: &dyn Executor) -> String {
    let toolchains = &project.toolchains;
    let mut programs = vec![toolchains.c.as_str()];
    if toolchains.cxx != toolchains.c {
        programs.push(&toolchains.cxx);
    }
    let cached = project.probes.through(exec);
    let identity = programs
        .iter()
        .map(|program| compiler_identity(&cached, program, &project.root))
        .collect::<Vec<_>>()
        .join("\n--\n");
    project.probes.save();
    identity
}

/// Prepares the `pending` units in order.
fn prepare_pending(
    project: &mut Project,
    phase: Phase,
    jobs: usize,
    pending: &[usize],
    cache: &mut DepCache,
) -> Result<(), ConfigError> {
    for &unit in pending {
        // `prepare_all` reports it.
        if project.interrupt.is_set() {
            break;
        }
        let kind = project.configured.units[unit].kind;
        if kind == UnitKind::Dep(DepKind::Cmake) {
            let prepared = prepare_cmake(project, phase, unit, jobs, cache)?;
            project.prepared.insert(unit, prepared);
        } else if kind == UnitKind::Dep(DepKind::System) {
            let prepared = prepare_system(project, unit, cache)?;
            project.prepared.insert(unit, prepared);
        } else if let Some(prepared) = prepare_local(&mut project.configured, &project.root, unit)?
        {
            project.prepared.insert(unit, prepared);
        }
        // Now: forge can be stopped, and then killed, during the next step.
        cache.save();
    }
    Ok(())
}

/// A `cmake` dependency: only marked in `Phase::Configure`, built in
/// `Phase::Build`, read from an earlier build in `Phase::Reuse`.
fn prepare_cmake(
    project: &mut Project,
    phase: Phase,
    unit: usize,
    jobs: usize,
    cache: &mut DepCache,
) -> Result<Prepared, ConfigError> {
    let u = &project.configured.units[unit];
    let field = format!("dependency.{}", u.name);
    let name = u.name.clone();
    if u.dep.as_ref().is_none_or(|d| d.expose.is_empty()) {
        return Err(ConfigError::invalid(
            field,
            "kind `cmake` needs `expose.target`",
        ));
    }
    let not_built = Prepared {
        not_built: true,
        ..Prepared::default()
    };
    if phase == Phase::Configure {
        return Ok(not_built);
    }
    let prepared = build_cmake(
        &project.configured,
        &project.root,
        &project.build_dir(),
        unit,
        &project.toolchains,
        (phase == Phase::Build).then_some(jobs),
        &mut project.diagnostics,
        &project.log,
        &project.interrupt,
        cache,
    )
    .map_err(|message| {
        // A failed build is not a result to keep.
        cache.forget_cmake(&name);
        ConfigError::invalid(field, message)
    })?;
    let Some(prepared) = prepared else {
        return Ok(not_built);
    };
    // CMake's own include directories reach the consumers like `include` keys,
    // and the system libraries its targets link like `system` keys.
    let public = &mut project.configured.units[unit].public;
    for dir in &prepared.include {
        if !public.include.contains(dir) {
            public.include.push(dir.clone());
        }
    }
    public.link_flags.append(&prepared.extra.link_flags);
    for lib in &prepared.extra.system {
        if !public.system.contains(lib) {
            public.system.push(lib.clone());
        }
    }
    Ok(prepared)
}

/// Pins and checks out the git dependencies among `units`, then writes
/// `project.lock` if it changed, also when a dependency failed. Entries of
/// dependencies that are no longer in the manifest are dropped; those of
/// dependencies that are merely unused here are kept.
fn fetch_git(project: &mut Project, units: &[usize]) -> Result<(), ConfigError> {
    let git_names: Vec<&str> = project
        .configured
        .units
        .iter()
        .filter(|u| {
            u.dep
                .as_ref()
                .is_some_and(|d| matches!(d.source, DepSource::Git { .. }))
        })
        .map(|u| u.name.as_str())
        .collect();
    let path = project.root.join(LOCK_FILE);
    let mut lock = Lockfile::load(&path)?;
    let before = lock.render();
    lock.entries
        .retain(|name, _| git_names.contains(&name.as_str()));

    // A failing dependency must not lose the pins that were resolved before
    // it: a moving ref would otherwise pin to another commit on the next run.
    let mut failure = None;
    for &unit in units {
        if let Err(e) = fetch_one(project, &mut lock, unit) {
            failure = Some(e);
            break;
        }
    }
    let saved = save_if_changed(&path, &before, &lock);
    match failure {
        Some(e) => Err(e),
        None => saved,
    }
}

/// Pins and checks out one git dependency (other kinds are skipped).
fn fetch_one(project: &mut Project, lock: &mut Lockfile, unit: usize) -> Result<(), ConfigError> {
    let u = &project.configured.units[unit];
    let Some(DepSource::Git { url, rev }) = u.dep.as_ref().map(|d| d.source.clone()) else {
        return Ok(());
    };
    let name = u.name.clone();
    let commit = pin(
        lock,
        &project.root,
        &name,
        &url,
        &rev,
        false,
        &mut project.diagnostics,
        &project.interrupt,
    )?;
    checkout(&project.root, &name, &url, &commit, &project.interrupt)
        .map_err(|message| ConfigError::invalid(format!("dependency.{name}"), message))?;
    Ok(())
}

fn save_if_changed(path: &Path, before: &str, lock: &Lockfile) -> Result<(), ConfigError> {
    if lock.render() == before {
        return Ok(());
    }
    lock.save(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// `forge update [dep]`: resolves `rev` again for every git dependency (or
/// the one named) and writes `project.lock`. Nothing is checked out.
pub fn update(
    root: &Path,
    manifest: &Manifest,
    only: Option<&str>,
    diags: &mut Diagnostics,
) -> Result<(), ConfigError> {
    let git_deps: Vec<(&String, &String, &String)> = manifest
        .dependencies
        .iter()
        .filter_map(|(name, decl)| match &decl.source {
            DepSource::Git { url, rev } => Some((name, url, rev)),
            _ => None,
        })
        .collect();
    if let Some(name) = only
        && !git_deps.iter().any(|(n, _, _)| n.as_str() == name)
    {
        let known: Vec<&str> = git_deps.iter().map(|(n, _, _)| n.as_str()).collect();
        return Err(ConfigError::invalid(
            "update",
            format!(
                "`{name}` is not a git dependency (git dependencies: {})",
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            ),
        ));
    }

    let path = root.join(LOCK_FILE);
    let mut lock = Lockfile::load(&path)?;
    let before = lock.render();
    lock.entries
        .retain(|name, _| git_deps.iter().any(|(n, _, _)| *n == name));
    let interrupt = Interrupt::new(); // `update` keeps the default Ctrl-C
    for (name, url, rev) in &git_deps {
        if only.is_none_or(|o| o == name.as_str()) {
            pin(&mut lock, root, name, url, rev, true, diags, &interrupt)?;
        }
    }
    save_if_changed(&path, &before, &lock)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_log::RunHeader;

    fn step<'a>(kind: TimingKind, name: &'a str, end: StepEnd, output: &'a str) -> Step<'a> {
        Step {
            kind,
            name,
            start_ms: 40,
            duration: Duration::from_millis(2310),
            end,
            output,
        }
    }

    fn started() -> (tempfile::TempDir, RunLog) {
        let tmp = tempfile::tempdir().unwrap();
        let log = RunLog::start(tmp.path(), RunHeader::new("forge build", "debug", "x"));
        (tmp, log)
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn commands_are_shown_with_their_variables() {
        let args = ["--cflags".to_string(), "zlib".to_string()];
        assert_eq!(
            command_line("pkg-config", &args, &[]),
            "$ pkg-config --cflags zlib"
        );
        let env = [("PKG_CONFIG_LIBDIR".to_string(), "/s/lib".to_string())];
        assert_eq!(
            command_line("pkg-config", &[], &env),
            "$ PKG_CONFIG_LIBDIR=/s/lib pkg-config"
        );
    }

    #[test]
    fn a_finished_step_has_a_file_a_line_and_a_row() {
        let (_tmp, log) = started();
        let ok = step(
            TimingKind::Probe,
            "zlib",
            StepEnd::Ok,
            "$ pkg-config zlib\n",
        );
        let path = record_step(&log, &ok).unwrap();
        assert_eq!(path, log.dir().unwrap().join("deps").join("zlib-probe.log"));
        assert_eq!(read(&path), "$ pkg-config zlib\n");

        let build = read(&log.build_log_path().unwrap());
        assert!(
            build.contains("\n== probe zlib (2.31s, ok) -> deps/zlib-probe.log\n"),
            "{build}"
        );
        let rows = read(&log.dir().unwrap().join("timings.tsv"));
        assert!(rows.contains("\n40\t2310\tprobe\tzlib\tok\n"), "{rows}");
        assert_eq!(log.failed_step_log(), None, "a success is not a failure");
    }

    #[test]
    fn a_failed_step_names_its_exit_code_and_becomes_the_note() {
        let (_tmp, log) = started();
        let configure = step(
            TimingKind::CmakeConfigure,
            "glfw",
            StepEnd::Failed(Some(1)),
            "$ cmake -S src\nboom\n",
        );
        let path = record_step(&log, &configure).unwrap();
        let build = read(&log.build_log_path().unwrap());
        assert!(
            build.contains(
                "== cmake configure glfw (2.31s, FAILED (exit 1)) -> deps/glfw-configure.log\n"
            ),
            "{build}"
        );
        let rows = read(&log.dir().unwrap().join("timings.tsv"));
        assert!(rows.contains("\tcmake-configure\tglfw\tfailed\n"), "{rows}");
        assert_eq!(log.failed_step_log(), Some(path));

        // Without an exit code (cmake did not start, or a signal ended it).
        let build_step = step(TimingKind::CmakeBuild, "glfw", StepEnd::Failed(None), "x");
        record_step(&log, &build_step);
        let build = read(&log.build_log_path().unwrap());
        assert!(
            build.contains("== cmake build glfw (2.31s, FAILED) -> deps/glfw-build.log\n"),
            "{build}"
        );
    }

    #[test]
    fn a_step_before_the_run_directory_exists_is_kept_for_it() {
        let tmp = tempfile::tempdir().unwrap();
        let log = RunLog::pending();
        let probe = step(TimingKind::Probe, "zlib", StepEnd::Ok, "found\n");
        assert_eq!(record_step(&log, &probe), None);
        log.attach(tmp.path(), RunHeader::new("forge build", "debug", "x"));

        let dir = log.dir().unwrap();
        assert_eq!(read(&dir.join("deps").join("zlib-probe.log")), "found\n");
        assert!(read(&dir.join("build.log")).contains("== probe zlib (2.31s, ok)"));
        assert!(read(&dir.join("timings.tsv")).contains("\tprobe\tzlib\tok"));
    }

    #[test]
    fn a_disabled_log_records_no_step() {
        let log = RunLog::disabled();
        let probe = step(TimingKind::Probe, "zlib", StepEnd::Failed(None), "x");
        assert_eq!(record_step(&log, &probe), None);
        assert_eq!(log.failed_step_log(), None);
    }
}
