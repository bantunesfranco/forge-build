use clap::{
    ArgAction, CommandFactory, Parser, Subcommand,
    error::{ContextKind, ContextValue},
};
use std::{
    env::current_dir,
    error::Error,
    fmt, fs,
    io::{self, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use crate::{
    build::{BuildError, BuildOptions, Stream, build_logged},
    compdb,
    config::{
        self, ConfigError, Diagnostics, Level, find_manifest, flat::Locations, schema::Manifest,
    },
    configure::{
        model::{Invocation, UnitKind},
        options::{cache_path, load_cache, parse_cli_opt, save_cache},
    },
    deps::{self, Phase, prepare_all},
    executor::{Executor, ProcessExecutor, path_arg},
    explain::explain_arg,
    graph::Graph,
    init,
    install::{self, InstallDirs, InstallError, InstallPlan},
    interrupt::{self, Interrupt},
    lang::Lang,
    metadata,
    pkgconfig::pc_files,
    platform::host_os_arch,
    project::{BuildTargetKind, Project},
    run_log::RunLog,
    test_runner::{ReportFormat, RunOptions, Summary, TEST_LOG, run_tests_logged, runs_for},
    test_select::{self, Selected},
};

#[derive(Parser)]
#[command(
    name = "forge",
    version,
    about,
    after_help = "See all commands with `forge --list`."
)]
struct Cli {
    /// A project.toml, or a directory with one (default: the nearest one upwards)
    #[arg(short, long, global = true)]
    manifest: Option<PathBuf>,

    /// Build profile (default: debug)
    #[arg(short, long, global = true)]
    profile: Option<String>,

    /// Set an option declared in the manifest; repeatable. Saved in the build directory's options.toml.
    #[arg(long = "opt", value_name = "NAME=VALUE", global = true, action = ArgAction::Append)]
    opt: Vec<String>,

    /// Build for this platform instead of the host (`<arch>-<os>`, e.g. arm64-macos).
    /// Output goes to build/<arch>-<os>/<profile>.
    // Named apart from the positional `target` of build, graph and explain.
    #[arg(long = "target", value_name = "ARCH-OS", global = true)]
    platform_target: Option<String>,

    /// A toolchain file (`[toolchain]` with c, cxx, ar, pkg_config, sysroot, env)
    #[arg(long, value_name = "FILE", global = true)]
    toolchain: Option<PathBuf>,

    /// List every command, hidden ones too
    #[arg(long)]
    list: bool,

    #[command(subcommand)]
    command: Option<Commands>,

    /// What stops the command; [`run`] gives it the flag that Ctrl-C sets.
    #[arg(skip)]
    interrupt: Interrupt,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum InitLang {
    C,
    Cxx,
}

#[derive(Subcommand)]
enum Commands {
    /// Build the libs and bins, or one target and what it needs
    ///
    /// Without TARGET: every lib and bin. With one: that target and its
    /// dependency closure. Test programs are built only when named
    /// (`forge build <test>`). compile_commands.json is written for editors.
    Build {
        /// Build this target and its dependency closure (default: all targets).
        target: Option<String>,
        /// How many tasks run at once (default: the number of processors)
        #[arg(short, long)]
        jobs: Option<NonZeroUsize>,
        /// Print the command of every task and why it runs
        #[arg(short, long)]
        verbose: bool,
        /// Probe and build the dependencies again, ignoring what the last
        /// build recorded in the build directory's deps.db.
        #[arg(long)]
        refresh_deps: bool,
        /// Stop as on Ctrl-C once stdin is closed.
        #[arg(long, hide = true)]
        interrupt_on_stdin_close: bool,
    },
    /// Build a bin and run it
    ///
    /// The bin and its dependency closure are built as by `forge build <bin>`,
    /// then it is run. Arguments after `--` go to the program.
    Run {
        /// The bin to run (default: the manifest's only bin).
        bin: Option<String>,
        /// How many tasks run at once (default: the number of processors)
        #[arg(short, long)]
        jobs: Option<NonZeroUsize>,
        /// Print the command of every task and why it runs
        #[arg(short, long)]
        verbose: bool,
        /// Probe and build the dependencies again, ignoring what the last
        /// build recorded in the build directory's deps.db.
        #[arg(long)]
        refresh_deps: bool,
        /// Arguments for the program, after `--`.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Build and run the test programs
    ///
    /// WORDs pick them: a test table (`engine/unit`), a label, a library (all
    /// tests scoped under it), a program (`engine/unit/pool`) or a path
    /// (`./tests`, under the manifest directory); none picks every program.
    /// Arguments after `--` go to every program.
    Test {
        /// What to run (default: every test program).
        words: Vec<String>,
        /// Keep only programs with this label; repeatable (any of them).
        #[arg(short, long, value_name = "LABEL", action = ArgAction::Append)]
        label: Vec<String>,
        /// Leave out what this WORD picks; repeatable.
        #[arg(long, value_name = "WORD", action = ArgAction::Append)]
        skip: Vec<String>,
        /// Print the selected programs and exit; builds and runs nothing.
        #[arg(long)]
        list: bool,
        /// How many tasks run at once (default: the number of processors)
        #[arg(short, long)]
        jobs: Option<NonZeroUsize>,
        /// Print the command of every task and why it runs
        #[arg(short, long)]
        verbose: bool,
        /// Probe and build the dependencies again, ignoring what the last
        /// build recorded in the build directory's deps.db.
        #[arg(long)]
        refresh_deps: bool,
        /// Stop as on Ctrl-C once stdin is closed.
        #[arg(long, hide = true)]
        interrupt_on_stdin_close: bool,
        /// How to report the run on stdout; `json` is one event per line, for
        /// editors, and cannot be used with `--list`.
        #[arg(long, value_enum, value_name = "FORMAT", default_value_t)]
        message_format: ReportFormat,
        /// Arguments for every program, after `--`.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Build the libs and bins and copy them to a prefix
    ///
    /// Build the libs and bins (default: every one) in the release profile
    /// (unless `--profile` names another), then copy them, their public headers
    /// and a pkg-config file for each library into the prefix. Nothing is
    /// installed if the build fails.
    Install {
        /// The libs and bins to install (default: all of them).
        #[arg(value_name = "TARGET")]
        targets: Vec<String>,
        /// Where to install, an absolute path (default: /usr/local; required
        /// when installing for Windows).
        #[arg(long, value_name = "DIR")]
        prefix: Option<PathBuf>,
        /// Write the files below this directory instead, as `<DIR>/<prefix>`;
        /// the installed files still name the prefix. For packaging.
        #[arg(long, value_name = "DIR")]
        destdir: Option<PathBuf>,
        /// How many tasks run at once (default: the number of processors)
        #[arg(short, long)]
        jobs: Option<NonZeroUsize>,
        /// Print the command of every task and why it runs
        #[arg(short, long)]
        verbose: bool,
        /// Probe and build the dependencies again, ignoring what the last
        /// build recorded in the build directory's deps.db.
        #[arg(long)]
        refresh_deps: bool,
    },
    /// Create a new project, or a manifest for existing sources
    ///
    /// Create a project in a directory (the current one by default): a
    /// manifest, and for a directory without sources a hello-world program.
    /// Needs no existing project.toml.
    Init {
        /// The project directory; created if missing.
        dir: Option<PathBuf>,
        /// The name of the workspace and its bin (default: the directory's name).
        #[arg(long)]
        name: Option<String>,
        /// The language of the starter program (default: what the sources use, else cxx).
        #[arg(long, value_enum)]
        lang: Option<InitLang>,
    },
    /// Remove the build directory of the profile
    ///
    /// The directory of the selected profile (with `--target`, the one for that
    /// platform) is removed; with `--all`, the whole of build/.
    Clean {
        /// Remove all of build/, not only the directory of the profile
        #[arg(short, long)]
        all: bool,
    },
    /// Show what a build would do and why
    ///
    /// With a lib, bin or dependency name: its merged configuration and where
    /// each value came from. With a path: why that file is rebuilt. With
    /// nothing: one line per task.
    Explain {
        /// A lib, bin, dependency or file (default: every task)
        target: Option<PathBuf>,
    },
    /// Resolve git dependencies again and rewrite project.lock
    Update {
        /// Update only this git dependency (default: all of them).
        dep: Option<String>,
    },
    /// Print the tasks of a build and what each one reads
    ///
    /// Print all tasks, or those of one target and its dependency closure, as
    /// text; with `--dot`, as Graphviz.
    Graph {
        /// Show this target and its dependency closure (default: all targets).
        target: Option<String>,
        /// Print Graphviz instead of text
        #[arg(long)]
        dot: bool,
    },
    /// Write compile_commands.json for editors without building
    ///
    /// Write compile_commands.json for editors without building anything.
    /// `forge build` writes it too.
    Compdb,
    /// Print the project as one line of JSON, for editors
    ///
    /// Fetches and builds nothing.
    #[command(hide = true)]
    Metadata,
}

/// `forge --list`: every command with its short description, as clap has them.
fn command_list() -> String {
    let mut cli = Cli::command();
    // adds `help`
    cli.build();
    let names = cli.get_subcommands().map(|c| c.get_name().len());
    let width = names.max().unwrap_or(0);
    cli.get_subcommands()
        .map(|c| {
            let about = c.get_about().map(ToString::to_string);
            let about = about.unwrap_or_default();
            format!("{:width$}  {about}\n", c.get_name())
        })
        .collect()
}

/// Takes the hidden commands out of clap's "a similar subcommand exists" tip.
fn hide_suggestions(error: &mut clap::Error) {
    let kind = ContextKind::SuggestedSubcommand;
    let Some(ContextValue::Strings(mut names)) = error.remove(kind) else {
        return;
    };
    let cli = Cli::command();
    names.retain(|name| !cli.find_subcommand(name).is_some_and(|c| c.is_hide_set()));
    if !names.is_empty() {
        error.insert(kind, ContextValue::Strings(names));
    } else if let Some(ContextValue::StyledStrs(tips)) = error.get(ContextKind::Suggested)
        && tips.is_empty()
    {
        // clap leaves a blank line for an empty list of other tips
        error.remove(ContextKind::Suggested);
    }
}

/// The lines for the diagnostics after the first `printed` ones, each as
/// `warning: ...` or `info: ...`, with the manifest location where known.
fn diagnostic_lines(
    diagnostics: &Diagnostics,
    locations: &Locations,
    printed: usize,
) -> Vec<String> {
    diagnostics
        .located(locations)
        .into_iter()
        .skip(printed)
        .map(|(level, message)| match level {
            Level::Warning => format!("warning: {message}"),
            Level::Info => format!("info: {message}"),
        })
        .collect()
}

/// Prints what has been said since the first `printed` diagnostics were
/// printed, and returns how many have been printed now. Called again after
/// more work (such as the build-phase dependency preparation) it prints only
/// what is new.
fn print_diagnostics(diagnostics: &Diagnostics, locations: &Locations, printed: usize) -> usize {
    for line in diagnostic_lines(diagnostics, locations, printed) {
        eprintln!("{line}");
    }
    diagnostics.items.len().max(printed)
}

/// Whether a command needs its dependencies fetched and found (spec 11 step
/// 7). `clean` only needs the build layout and `metadata` only what the
/// manifest says, so both work offline and without a system package installed.
fn needs_dependencies(command: Option<&Commands>) -> bool {
    !matches!(command, Some(Commands::Clean { .. } | Commands::Metadata))
}

/// `--refresh-deps`, and where `--verbose` says what the dependency cache did:
/// the stream the command's progress goes to.
fn dependency_flags(command: Option<&Commands>) -> (bool, Option<Stream>) {
    match command {
        Some(Commands::Build {
            verbose,
            refresh_deps,
            ..
        }) => (*refresh_deps, verbose.then_some(Stream::Stdout)),
        Some(
            Commands::Run {
                verbose,
                refresh_deps,
                ..
            }
            | Commands::Test {
                verbose,
                refresh_deps,
                ..
            }
            | Commands::Install {
                verbose,
                refresh_deps,
                ..
            },
        ) => (*refresh_deps, verbose.then_some(Stream::Stderr)),
        _ => (false, None),
    }
}

/// Whether the command stops cleanly on Ctrl-C: the ones that build. The
/// others keep the default, which ends forge.
fn stops_on_interrupt(command: Option<&Commands>) -> bool {
    matches!(
        command,
        Some(
            Commands::Build { .. }
                | Commands::Run { .. }
                | Commands::Test { .. }
                | Commands::Install { .. }
        )
    )
}

/// Whether the command is to stop once its stdin is closed
/// (`--interrupt-on-stdin-close`), for a caller that cannot send it Ctrl-C.
fn watches_stdin(command: Option<&Commands>) -> bool {
    matches!(
        command,
        Some(
            Commands::Build {
                interrupt_on_stdin_close: true,
                ..
            } | Commands::Test {
                interrupt_on_stdin_close: true,
                ..
            }
        )
    )
}

/// Loads the project for this invocation. `--opt` values are written to the
/// option cache once configure accepted them, so later runs reuse them.
fn load_project(
    manifest: &Path,
    args: &Cli,
    exec: &dyn Executor,
    log: Arc<RunLog>,
) -> Result<Project, ConfigError> {
    load_declared_project(manifest, args, exec, log).map(|(_, project)| project)
}

/// [`load_project`], with the manifest that the project was configured from.
fn load_declared_project(
    manifest: &Path,
    args: &Cli,
    exec: &dyn Executor,
    log: Arc<RunLog>,
) -> Result<(Manifest, Project), ConfigError> {
    let prepare = needs_dependencies(args.command.as_ref());
    let options = args
        .opt
        .iter()
        .map(|o| parse_cli_opt(o).map_err(|m| ConfigError::invalid("--opt", m)))
        .collect::<Result<Vec<_>, _>>()?;
    // `install` ships optimized code unless `-p` says otherwise.
    let profile = args.profile.clone().or_else(|| {
        matches!(args.command, Some(Commands::Install { .. })).then(|| "release".to_string())
    });
    let (refresh_deps, verbose) = dependency_flags(args.command.as_ref());
    let inv = Invocation {
        profile,
        options,
        target: args.platform_target.clone(),
        toolchain: args.toolchain.clone(),
        log: Some(log),
        refresh_deps,
        verbose,
        interrupt: args.interrupt.clone(),
    };
    let (declared, project) = Project::load_declared(manifest, &inv, exec, prepare)?;
    if !inv.options.is_empty() {
        let target = project
            .target_override
            .then_some((project.platform.os, project.platform.arch));
        let path = cache_path(&project.root, target);
        let mut cache = load_cache(&path)?;
        cache.extend(inv.options.iter().cloned());
        // An entry for an option the manifest does not declare is dropped.
        cache.retain(|name, _| project.configured.options.contains_key(name));
        save_cache(&path, &cache).map_err(|source| ConfigError::Io { path, source })?;
    }
    Ok((declared, project))
}

/// An error from a command that has a run log, with the path of the log that
/// has the full output: `build.log`, or the log of the dependency step that
/// failed. It shows as the error it holds; [`error_report`] adds the pointer
/// to the log.
#[derive(Debug)]
pub struct LoggedError {
    error: Box<dyn Error>,
    log: PathBuf,
}

impl fmt::Display for LoggedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl Error for LoggedError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.error.source()
    }
}

/// The line that points at a log, the last one `forge` prints.
fn log_note(path: &Path) -> String {
    format!("note: full output in {}", path_arg(path))
}

/// For the error of a command that Ctrl-C stopped, how many tasks had failed
/// before that; `None` for any other error.
fn failed_before_interrupt(error: &(dyn Error + 'static)) -> Option<usize> {
    let error = error
        .downcast_ref::<LoggedError>()
        .map_or(error, |logged| logged.error.as_ref());
    if let Some(&BuildError::Interrupted { failed, .. }) = error.downcast_ref() {
        return Some(failed);
    }
    let stopped = matches!(error.downcast_ref(), Some(ConfigError::Interrupted))
        || matches!(error.downcast_ref(), Some(InstallError::Interrupted { .. }))
        || error.is::<NotRun>();
    stopped.then_some(0)
}

/// Ctrl-C came after `forge run` had built and before it started the program.
#[derive(Debug, thiserror::Error)]
#[error("Run interrupted: the program was not run")]
struct NotRun;

/// The exit code of a command that ended in an error. After an interrupt it is
/// [`Interrupt::exit_code`] (130 for Ctrl-C), whatever else went wrong.
pub fn failure_code(interrupt: &Interrupt) -> u8 {
    if interrupt.is_set() {
        // 128 plus a signal number
        interrupt.exit_code() as u8
    } else {
        1
    }
}

/// The lines `forge` prints to stderr for the error of a command: the error
/// (each mistake of a manifest is one), then, if the command had a run log
/// that is still being written, where to find the full output. A command that
/// Ctrl-C stopped with nothing failed gets one line that says so.
pub fn error_report(error: &(dyn Error + 'static)) -> Vec<String> {
    if failed_before_interrupt(error) == Some(0) {
        return vec![error.to_string()];
    }
    let logged = error.downcast_ref::<LoggedError>();
    let cause = logged.map_or(error, |logged| logged.error.as_ref());
    let mut lines: Vec<String> = match cause.downcast_ref::<ConfigError>() {
        Some(e) => e.each().iter().map(|e| format!("error: {e}")).collect(),
        None => vec![format!("error: {error}")],
    };
    if let Some(logged) = logged {
        lines.push(log_note(&logged.log));
    }
    lines
}

/// The run log of a command that builds, and the end of its `build.log`.
struct CommandLog {
    log: Arc<RunLog>,
    /// Where the command's progress goes; `Logs:` follows it.
    progress: Stream,
    verbose: bool,
}

impl CommandLog {
    /// Attaches the project's log to its build directory, which writes what the
    /// dependency steps recorded while the project was loaded. The command
    /// line, profile and platform are the header of `build.log`.
    fn start(project: &Project, progress: Stream, verbose: bool) -> CommandLog {
        project.attach_log();
        CommandLog {
            log: project.log.clone(),
            progress,
            verbose,
        }
    }

    /// Ends the log of a command whose project could not be loaded.
    fn failed_load(log: Arc<RunLog>, error: Box<dyn Error>) -> Box<dyn Error> {
        let command = CommandLog {
            log,
            progress: Stream::Stderr,
            verbose: false,
        };
        command.finish::<()>(Err(error)).unwrap_err()
    }

    /// Writes the last line of `build.log`, `result` being `ok` or
    /// `FAILED: <why>`.
    fn done(&self, result: &str) {
        let secs = self.log.elapsed_ms() as f64 / 1000.0;
        self.log.entry(&format!("== done ({secs:.2}s, {result})"));
    }

    /// Ends the log with the result of the command. After a success,
    /// `--verbose` says where the logs are; an error carries the path of the
    /// log with the full output out to [`error_report`]: that of the dependency
    /// step that failed, else `build.log`. A command that Ctrl-C stopped with
    /// nothing failed points at no log.
    fn finish<T>(&self, result: Result<T, Box<dyn Error>>) -> Result<T, Box<dyn Error>> {
        match result {
            Ok(value) => {
                self.done("ok");
                if self.verbose
                    && let Some(dir) = self.log.dir()
                {
                    self.progress.line(format_args!("Logs: {}", path_arg(dir)));
                }
                Ok(value)
            }
            Err(error) => {
                match failed_before_interrupt(error.as_ref()) {
                    Some(0) => {
                        self.done("interrupted");
                        return Err(error);
                    }
                    Some(n) => self.done(&format!("interrupted, FAILED: {n} task(s) failed")),
                    None => self.done(&format!("FAILED: {error}")),
                }
                let log = self.log.failed_step_log().or(self.log.build_log_path());
                Err(match log {
                    Some(log) => Box::new(LoggedError { error, log }),
                    None => error,
                })
            }
        }
    }
}

/// Runs the command line of this process and returns the process exit code:
/// 0, except that `forge run` exits with the program's own code. (On Unix it
/// does not return from a `forge run` that starts its program: the process
/// becomes the program.) Failures are errors.
pub fn run() -> Result<i32, Box<dyn Error>> {
    let mut args = Cli::try_parse().unwrap_or_else(|mut error| {
        hide_suggestions(&mut error);
        error.exit()
    });
    // Before any work, so that no Ctrl-C ends forge with tasks unrecorded.
    if stops_on_interrupt(args.command.as_ref())
        && let Err(e) = interrupt::install()
    {
        eprintln!("warning: cannot handle Ctrl-C: {e}");
    }
    args.interrupt = Interrupt::process();
    // Here and not in `run_with`: only this process's stdin is its own to read.
    if watches_stdin(args.command.as_ref()) {
        interrupt::set_on_eof(io::stdin(), args.interrupt.clone());
    }
    run_with(args, &ProcessExecutor)
}

fn run_with(args: Cli, exec: &(dyn Executor + Sync)) -> Result<i32, Box<dyn Error>> {
    run_reporting_to(args, exec, &mut io::stdout())
}

/// [`run_with`], with the report of `forge test`, the JSON of `forge metadata`
/// and the list of `forge --list` going to `report`.
fn run_reporting_to(
    args: Cli,
    exec: &(dyn Executor + Sync),
    report: &mut dyn Write,
) -> Result<i32, Box<dyn Error>> {
    // Before the manifest is looked for: the list needs none.
    if args.list {
        // As for `--help`, a closed pipe is no error.
        let _ = report.write_all(command_list().as_bytes());
        return Ok(0);
    }
    // `init` makes the manifest, so it must not look for one (or find a
    // parent directory's).
    if let Some(Commands::Init { dir, name, lang }) = &args.command {
        init_project(dir.as_deref(), name.as_deref(), *lang)?;
        return Ok(0);
    }
    let manifest: PathBuf = find_manifest(args.manifest.as_deref())?;
    if let Some(Commands::Update { dep }) = &args.command {
        update(&manifest, dep.as_deref())?;
        return Ok(0);
    }
    if let Some(Commands::Metadata) = &args.command {
        return print_metadata(&manifest, &args, exec, report);
    }
    // A command that builds starts its log now, so that the system packages
    // found while loading are in it; the directory comes once the project
    // says where the build directory is (`CommandLog::start`).
    let log = Arc::new(match args.command {
        Some(
            Commands::Build { .. }
            | Commands::Run { .. }
            | Commands::Test { .. }
            | Commands::Install { .. },
        ) => RunLog::pending(),
        _ => RunLog::disabled(),
    });
    let mut project: Project = match load_project(&manifest, &args, exec, log.clone()) {
        Ok(project) => project,
        Err(error) => {
            // Ctrl-C also ends the tools that loading runs: whatever they
            // report then is its doing.
            let error: Box<dyn Error> = if args.interrupt.is_set() {
                Box::new(ConfigError::Interrupted)
            } else {
                Box::new(error)
            };
            // A failure while the dependencies were prepared has attached the
            // log (`Project::load`): end it and name where the full output is.
            return Err(match log.dir() {
                Some(_) => CommandLog::failed_load(log, error),
                None => error,
            });
        }
    };
    let printed = print_diagnostics(&project.diagnostics, &project.locations, 0);

    match args.command {
        Some(Commands::Build {
            target,
            jobs,
            verbose,
            ..
        }) => {
            let opts = BuildOptions {
                jobs: jobs.map_or_else(|| BuildOptions::default().jobs, |j| j.get()),
                verbose,
                ..BuildOptions::default()
            };

            let log = CommandLog::start(&project, opts.progress, verbose);
            let built = build_project(&mut project, target.as_deref(), opts, printed, exec, &log)
                .inspect(|()| println!("Build successful"));
            log.finish(built)?;
        }
        Some(Commands::Run {
            bin,
            jobs,
            verbose,
            args: program_args,
            ..
        }) => {
            let opts = BuildOptions {
                jobs: jobs.map_or_else(|| BuildOptions::default().jobs, |j| j.get()),
                verbose,
                // the program's stdout is the command's stdout
                progress: Stream::Stderr,
            };
            let name = select_bin(&project, bin.as_deref())?.to_string();
            // The log is about the build; the program's output is not in it.
            let log = CommandLog::start(&project, opts.progress, verbose);
            let built = build_project(&mut project, Some(&name), opts, printed, exec, &log);
            return run_built(&project, &name, &program_args, built, &log);
        }
        Some(Commands::Test {
            words,
            label,
            skip,
            list,
            jobs,
            verbose,
            message_format,
            args: program_args,
            ..
        }) => {
            let request = TestRequest {
                words,
                labels: label,
                skip,
                list,
                jobs: jobs.map_or_else(|| BuildOptions::default().jobs, |j| j.get()),
                verbose,
                format: message_format,
                args: program_args,
            };
            return test_project(&mut project, request, printed, exec, report);
        }
        Some(Commands::Install {
            targets,
            prefix,
            destdir,
            jobs,
            verbose,
            ..
        }) => {
            let request = InstallRequest {
                targets,
                prefix,
                destdir,
                jobs: jobs.map_or_else(|| BuildOptions::default().jobs, |j| j.get()),
                verbose,
            };
            install_project(&mut project, request, printed, exec)?;
        }
        Some(Commands::Compdb) => write_compdb(&mut project, exec, printed)?,
        Some(Commands::Graph { target, dot }) => {
            let graph: Graph = match target.as_deref() {
                Some(name) => Graph::with_tests(&project)?.select_target(&project, name)?,
                None => Graph::from_project(&project)?,
            };
            println!("{}", graph.render(dot));
        }
        Some(Commands::Clean { all }) => {
            // `--all` removes every profile and every target.
            let dir: PathBuf = if all {
                project.build_root()
            } else {
                project.build_dir()
            };

            let abs = project.root.join(&dir);

            if abs.exists() {
                println!("Removing {}", dir.display());
                if let Err(e) = fs::remove_dir_all(abs) {
                    return Err(e.into());
                }
            } else {
                println!("Clean! Nothing to remove")
            }
        }
        Some(Commands::Explain { target }) => {
            // A unit name prints its configuration, anything else is a path.
            let cwd: PathBuf = current_dir().unwrap();
            let text = explain_arg(&project, target.as_deref(), &cwd, exec)?;
            println!("{}", text)
        }
        Some(Commands::Update { .. } | Commands::Init { .. } | Commands::Metadata) | None => {}
    }

    Ok(0)
}

/// `forge metadata`: what an editor shows of the project, or why it cannot be
/// loaded, as one line of JSON. The diagnostics are in it and not on stderr.
fn print_metadata(
    manifest: &Path,
    args: &Cli,
    exec: &dyn Executor,
    out: &mut dyn Write,
) -> Result<i32, Box<dyn Error>> {
    let loaded = load_declared_project(manifest, args, exec, Arc::new(RunLog::disabled()));
    let (metadata, code) = match loaded {
        Ok((declared, project)) => (metadata::success(&declared, &project), 0),
        Err(error) => (metadata::failure(manifest, &error), 1),
    };
    writeln!(out, "{}", serde_json::to_string(&metadata)?)?;
    out.flush()?;
    Ok(code)
}

/// `forge init`: writes the project and says what it did and what to do next.
fn init_project(
    dir: Option<&Path>,
    name: Option<&str>,
    lang: Option<InitLang>,
) -> Result<(), Box<dyn std::error::Error>> {
    let shown = dir.unwrap_or(Path::new("."));
    let lang = lang.map(|l| match l {
        InitLang::C => Lang::C,
        InitLang::Cxx => Lang::Cxx,
    });
    let created = init::init(shown, name, lang)?;
    println!("Created project `{}` in {}", created.name, shown.display());
    if let Some(found) = &created.detected {
        println!("Found {} source file(s)", found.files);
        println!("  sources: {}", found.globs.join(", "));
        if !found.include.is_empty() {
            println!("  include: {}", found.include.join(", "));
        }
    }
    for file in &created.files {
        println!("  wrote {file}");
    }
    println!();
    println!("Next steps:");
    if let Some(dir) = dir.filter(|d| *d != Path::new(".")) {
        println!("  cd {}", dir.display());
    }
    println!("  forge build");
    println!("  forge run");
    if created.tests {
        println!("  forge test");
    }
    Ok(())
}

/// What `forge build` and `forge run` share: prepares the dependencies for the
/// build phase, writes the compilation database for the whole project and
/// builds `target` and its dependency closure (everything without a name).
fn build_project(
    project: &mut Project,
    target: Option<&str>,
    opts: BuildOptions,
    printed: usize,
    exec: &(dyn Executor + Sync),
    log: &CommandLog,
) -> Result<(), Box<dyn Error>> {
    let all = prepare_build(project, opts.jobs, printed, exec)?;
    // Tests are only built when named (`forge build <test>`).
    let graph = match target {
        Some(name) => all.select_target(project, name)?,
        None => Graph::from_project(project)?,
    };
    build_logged(project, &graph, exec, opts, &log.log, &project.interrupt)?;
    Ok(())
}

/// What every building command does first: prepares the dependencies for the
/// build phase and writes the compilation database. Returns the graph of
/// everything, tests included.
fn prepare_build(
    project: &mut Project,
    jobs: usize,
    printed: usize,
    exec: &(dyn Executor + Sync),
) -> Result<Graph, Box<dyn Error>> {
    // Whatever needs the network or a build system happens now; the
    // local kinds were prepared when the project was loaded.
    prepare_all(project, Phase::Build, exec, jobs).map_err(|e| project.locations.locate(e))?;
    // The build phase may warn too (CMake, system packages).
    print_diagnostics(&project.diagnostics, &project.locations, printed);
    project.rebuild_targets()?;

    // An editor needs every file, tests included, whichever target is built.
    let all: Graph = Graph::with_tests(project)?;
    if let Err(e) = compdb::write(project, &all) {
        eprintln!("warning: {e}");
    }
    Ok(all)
}

/// What `forge test` was asked for.
struct TestRequest {
    words: Vec<String>,
    labels: Vec<String>,
    skip: Vec<String>,
    list: bool,
    jobs: usize,
    verbose: bool,
    format: ReportFormat,
    args: Vec<String>,
}

/// `forge test`: selects the programs, then (unless only listing) builds
/// exactly those and runs them. Returns 0 if they all passed,
/// [`Interrupt::exit_code`] if an interrupt ended the run, else 1; errors before
/// running (selection, build) are errors like in any command.
fn test_project(
    project: &mut Project,
    request: TestRequest,
    printed: usize,
    exec: &(dyn Executor + Sync),
    report: &mut dyn Write,
) -> Result<i32, Box<dyn Error>> {
    // Said before anything is selected or built.
    if request.list && request.format == ReportFormat::Json {
        return Err("`--message-format json` cannot be used with `--list`; \
             `forge metadata` lists the tests as JSON"
            .into());
    }
    let root = std::path::absolute(&project.root).unwrap_or_else(|_| project.root.clone());
    let names: Vec<String> = {
        let selected = test_select::select(
            &project.configured.tests,
            &root,
            &request.words,
            &request.labels,
            &request.skip,
        )?;
        if request.list {
            print!("{}", test_select::format_list(&selected));
            return Ok(0);
        }
        check_runnable(project, &selected)?;
        selected.iter().map(|s| s.name.to_string()).collect()
    };

    let log = CommandLog::start(project, Stream::Stderr, request.verbose);
    let summary =
        match build_and_run_tests(project, &names, request, printed, exec, &log.log, report) {
            Ok(summary) => summary,
            Err(e) => return log.finish(Err(e)),
        };
    if summary.success() {
        return log.finish(Ok(0));
    }
    let failed = summary.failed.len();
    let why = format!("FAILED: {failed} test program(s) failed");
    let (result, code) = match summary.interrupted {
        None => (why, 1),
        Some(_) if failed == 0 => ("interrupted".to_string(), project.interrupt.exit_code()),
        Some(_) => (format!("interrupted, {why}"), project.interrupt.exit_code()),
    };
    log.done(&result);
    // With nothing failed there is nothing to look up.
    if failed > 0
        && let Some(dir) = log.log.dir()
    {
        eprintln!("{}", log_note(&dir.join(TEST_LOG)));
    }
    Ok(code)
}

/// Builds the programs and runs them, writing the report to `report`.
fn build_and_run_tests(
    project: &mut Project,
    names: &[String],
    request: TestRequest,
    printed: usize,
    exec: &(dyn Executor + Sync),
    log: &RunLog,
    report: &mut dyn Write,
) -> Result<Summary, Box<dyn Error>> {
    // The progress goes to stderr: stdout is the test report.
    let opts = BuildOptions {
        jobs: request.jobs,
        verbose: request.verbose,
        progress: Stream::Stderr,
    };
    prepare_build(project, opts.jobs, printed, exec)?;
    let programs: Vec<&str> = names.iter().map(String::as_str).collect();
    let graph = Graph::for_programs(project, &programs)?;
    build_logged(project, &graph, exec, opts, log, &project.interrupt)?;

    let runs = runs_for(project, names)?;
    let run_opts = RunOptions {
        jobs: request.jobs,
        verbose: request.verbose,
        extra_args: request.args,
        format: request.format,
    };
    let summary = run_tests_logged(runs, &run_opts, report, log, &project.interrupt);
    let _ = report.flush();
    Ok(summary)
}

/// What `forge install` was asked for.
struct InstallRequest {
    targets: Vec<String>,
    prefix: Option<PathBuf>,
    destdir: Option<PathBuf>,
    jobs: usize,
    verbose: bool,
}

/// Where to install and what: errors in the directories or the selection.
fn install_plan(
    project: &Project,
    prefix: Option<&Path>,
    destdir: Option<&Path>,
    targets: &[String],
) -> Result<(InstallDirs, InstallPlan), InstallError> {
    let dirs = InstallDirs::resolve(project.platform.os, prefix, destdir)?;
    let plan = install::plan(project, targets, &dirs)?;
    Ok((dirs, plan))
}

/// `forge install`: checks the prefix and the selection, builds exactly the
/// files to install and, only if that worked, copies them and writes the
/// `.pc` files. The progress goes to stderr, the list of files to stdout.
fn install_project(
    project: &mut Project,
    request: InstallRequest,
    printed: usize,
    exec: &(dyn Executor + Sync),
) -> Result<(), Box<dyn Error>> {
    // Mistakes in the command line cost no build, and no log.
    install_plan(
        project,
        request.prefix.as_deref(),
        request.destdir.as_deref(),
        &request.targets,
    )?;
    let log = CommandLog::start(project, Stream::Stderr, request.verbose);
    let installed = build_and_install(project, &request, printed, exec, &log.log);
    log.finish(installed)
}

/// What `forge install` does once the command line is known to be right.
fn build_and_install(
    project: &mut Project,
    request: &InstallRequest,
    printed: usize,
    exec: &(dyn Executor + Sync),
    log: &RunLog,
) -> Result<(), Box<dyn Error>> {
    let (prefix, destdir) = (request.prefix.as_deref(), request.destdir.as_deref());
    let opts = BuildOptions {
        jobs: request.jobs,
        verbose: request.verbose,
        progress: Stream::Stderr,
    };
    prepare_build(project, opts.jobs, printed, exec)?;
    // The targets can differ now that the dependencies are prepared.
    let (dirs, plan) = install_plan(project, prefix, destdir, &request.targets)?;
    let pcs = pc_files(project, &plan)?;
    let outputs: Vec<PathBuf> = plan
        .files
        .iter()
        .map(|f| f.source.strip_prefix(&project.root).unwrap_or(&f.source))
        .map(Path::to_path_buf)
        .collect();
    let graph = Graph::for_outputs(project, &outputs)?;
    build_logged(project, &graph, exec, opts, log, &project.interrupt)?;

    let mut stdout = std::io::stdout().lock();
    let result = copy_to_prefix(project, &plan, &pcs, &dirs, &mut stdout);
    let _ = stdout.flush();
    Ok(result?)
}

/// The copying of `forge install`: the files of `plan` and the `.pc` files,
/// then where they went.
fn copy_to_prefix(
    project: &Project,
    plan: &InstallPlan,
    pcs: &[(PathBuf, String)],
    dirs: &InstallDirs,
    out: &mut dyn Write,
) -> Result<(), InstallError> {
    install::install_files(plan, pcs, out, &project.interrupt)?;
    let prefix = plan.prefix.display();
    // As for the list of files, a closed pipe is no failure of the install.
    let _ = if dirs.destdir.is_some() {
        let root = dirs.root(project.platform.os);
        writeln!(out, "Installed to {} (prefix {prefix})", root.display())
    } else {
        writeln!(out, "Installed to {prefix}")
    };
    Ok(())
}

/// Programs built for another platform cannot run here (`--list` and
/// `forge build <test> --target ...` still work).
fn check_runnable(project: &Project, selected: &[Selected]) -> Result<(), String> {
    let (os, arch) = host_os_arch().map_err(|e| e.to_string())?;
    if (project.platform.os, project.platform.arch) == (os, arch) {
        return Ok(());
    }
    let target = format!(
        "{}-{}",
        project.platform.arch.as_str(),
        project.platform.os.as_str()
    );
    let table = selected.first().map_or("<test>", |s| s.table.name.as_str());
    Err(format!(
        "forge cannot run programs built for {target} on this machine; \
         `forge build {table} --target {target}` only builds them"
    ))
}

/// The bin `forge run` runs: the one named, or the manifest's only one.
/// Checked before anything is built.
fn select_bin<'a>(project: &'a Project, name: Option<&str>) -> Result<&'a str, String> {
    let units = &project.configured.units;
    let bins: Vec<&str> = units
        .iter()
        .filter(|u| u.kind == UnitKind::Bin)
        .map(|u| u.name.as_str())
        .collect();
    let Some(name) = name else {
        return match bins[..] {
            [only] => Ok(only),
            [] => Err("the manifest has no bin to run".to_string()),
            _ => Err(format!(
                "several bins: {}; name one: forge run <bin>",
                bins.join(", ")
            )),
        };
    };
    if let Some(bin) = bins.iter().find(|&&b| b == name) {
        return Ok(bin);
    }
    let what = match units.iter().find(|u| u.name == name).map(|u| u.kind) {
        Some(UnitKind::Lib | UnitKind::SharedLib | UnitKind::InterfaceLib) => "a lib",
        Some(UnitKind::Dep(_)) => "a dependency",
        _ => return Err(format!("unknown bin `{name}`")),
    };
    Err(format!("`{name}` is {what}, not a bin; it cannot be run"))
}

/// What `forge run` does with the result of its build: ends the build's log
/// and, after a success, runs the program, unless Ctrl-C came first.
fn run_built(
    project: &Project,
    name: &str,
    args: &[String],
    built: Result<(), Box<dyn Error>>,
    log: &CommandLog,
) -> Result<i32, Box<dyn Error>> {
    // Windows: forge stays while the program runs, and Ctrl-C is the
    // program's, which gets it from the console and decides how to end. A
    // press never ends forge from here on; one that comes before the program
    // exists still sets the flag, and it is not started (`run_bin`).
    #[cfg(windows)]
    let _program = project.interrupt.pass_through();
    let built = built.and_then(|()| {
        // Unix: forge is about to become the program. From here on a press
        // ends it by the default action; an earlier one is seen just below.
        #[cfg(unix)]
        interrupt::restore_default()?;
        match project.interrupt.is_set() {
            true => Err(NotRun.into()),
            false => Ok(()),
        }
    });
    log.finish(built)?;
    run_bin(project, name, args)
}

/// Runs the built bin: arguments verbatim, standard streams, environment and
/// working directory inherited. See [`start`] for what comes back.
fn run_bin(
    project: &Project,
    name: &str,
    args: &[String],
) -> Result<i32, Box<dyn std::error::Error>> {
    let (os, arch) = host_os_arch()?;
    if (project.platform.os, project.platform.arch) != (os, arch) {
        return Err(format!(
            "built for {}-{}; cannot run it on this machine",
            project.platform.arch.as_str(),
            project.platform.os.as_str()
        )
        .into());
    }
    let target = project
        .targets
        .iter()
        .find(|t| t.name == name && t.kind == BuildTargetKind::Binary)
        .ok_or_else(|| format!("unknown bin `{name}`"))?;
    let relative = project.target_output_path(target);
    eprintln!("Running {}", relative.display());
    let exe = std::path::absolute(project.root.join(&relative))?;
    let mut program = Command::new(path_arg(&exe));
    program.args(args);
    // The last look before the program exists. Once it does, Ctrl-C is its
    // business and the flag is not looked at again.
    if project.interrupt.is_set() {
        return Err(NotRun.into());
    }
    let code =
        start(&mut program).map_err(|e| format!("cannot run {}: {e}", relative.display()))?;
    Ok(code)
}

/// Replaces forge with `program`, as `cargo run` does: it keeps the process
/// id, so a signal sent to forge reaches it, and whoever started forge sees
/// how it ends, a death by signal included. Returns only if it cannot start.
/// Nothing of forge runs afterwards, so all there is to save must be saved.
#[cfg(unix)]
fn start(program: &mut Command) -> io::Result<i32> {
    use std::os::unix::process::CommandExt;
    // What is still buffered would be lost.
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    Err(program.exec())
}

/// Runs `program`, waits for it and returns its exit code. Windows cannot
/// replace a process.
#[cfg(windows)]
fn start(program: &mut Command) -> io::Result<i32> {
    program.status().map(|status| status.code().unwrap_or(1))
}

/// `forge compdb`: the dependencies are prepared as for `graph`, except that a
/// CMake dependency that an earlier build left behind is read from its build
/// directory. One that has not been built, or whose configuration changed,
/// contributes only its declared `include` keys. Nothing is compiled.
fn write_compdb(
    project: &mut Project,
    exec: &dyn Executor,
    printed: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    prepare_all(project, Phase::Reuse, exec, 1).map_err(|e| project.locations.locate(e))?;
    project.rebuild_targets()?;
    let not_built: Vec<&str> = project
        .prepared
        .iter()
        .filter(|(_, p)| p.not_built)
        .map(|(&unit, _)| project.configured.units[unit].name.as_str())
        .collect();
    if !not_built.is_empty() {
        let message = format!(
            "cmake dependencies not built yet: {}; only their declared include directories are known (run `forge build` once for complete include paths)",
            not_built.join(", ")
        );
        project.diagnostics.info(message);
    }
    print_diagnostics(&project.diagnostics, &project.locations, printed);

    let graph = Graph::with_tests(project)?;
    let written = compdb::write(project, &graph)?;
    if written.is_empty() {
        println!("{} is up to date", compdb::FILE);
    }
    for file in written {
        let shown = file.strip_prefix(&project.root).unwrap_or(&file);
        println!("Wrote {}", shown.display());
    }
    Ok(())
}

/// `forge update`: needs the manifest only, so no compiler has to be found.
fn update(manifest: &Path, dep: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let m = config::load(manifest)?;
    let root = match manifest.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut diagnostics = Diagnostics::default();
    let result = deps::update(root, &m, dep, &mut diagnostics).map_err(|e| m.locations.locate(e));
    print_diagnostics(&diagnostics, &m.locations, 0);
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        configure::options::OptionSource,
        executor::{CommandSpec, Outcome},
    };
    use std::io;

    #[test]
    fn every_command_and_option_has_a_short_description() {
        let mut cli = Cli::command();
        // adds `help`
        cli.build();
        for command in cli.get_subcommands() {
            let name = command.get_name();
            let about = command.get_about().map(ToString::to_string);
            let about = about.unwrap_or_default();
            assert!(!about.is_empty(), "{name}");
            assert!(about.chars().count() <= 70, "{name}: {about}");
            assert!(
                !about.contains('\n') && !about.ends_with('.'),
                "{name}: {about}"
            );
        }
        for command in cli.get_subcommands() {
            for arg in command.get_arguments().filter(|a| !a.is_hide_set()) {
                assert!(
                    arg.get_help().is_some(),
                    "{} {}",
                    command.get_name(),
                    arg.get_id()
                );
            }
        }
        assert!(cli.get_subcommands().any(clap::Command::is_hide_set));
    }

    #[test]
    fn diagnostics_are_printed_once_each() {
        let locations = Locations::default();
        let mut d = Diagnostics::default();
        d.warn("from load");
        d.info("also from load");
        let lines = diagnostic_lines(&d, &locations, 0);
        assert_eq!(lines, ["warning: from load", "info: also from load"]);
        let printed = d.items.len();

        // Nothing new: nothing printed again.
        assert!(diagnostic_lines(&d, &locations, printed).is_empty());

        // A warning raised by the build phase is printed, and only it.
        d.warn_in("dependency.cmk", None, "from the build phase");
        assert_eq!(
            diagnostic_lines(&d, &locations, printed),
            ["warning: from the build phase"]
        );
        assert_eq!(print_diagnostics(&d, &locations, printed), 3);
    }

    /// Answers every command with a clang `--version`.
    struct Clang;
    impl Executor for Clang {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            Ok(Outcome {
                signal: None,
                code: Some(0),
                stdout: "clang version 17.0.0\n".into(),
                stderr: String::new(),
            })
        }
    }

    const MANIFEST: &str = concat!(
        "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
        "[option.level]\ntype = \"enum\"\nvalues = [\"low\", \"high\"]\ndefault = \"low\"\n",
        "[bin.app]\nsources = [\"a.c\"]\n",
    );

    fn no_log() -> Arc<RunLog> {
        Arc::new(RunLog::disabled())
    }

    fn cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("forge").chain(args.iter().copied())).unwrap()
    }

    fn project_dir() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        fs::write(root.join("a.c"), "").unwrap();
        fs::write(root.join("project.toml"), MANIFEST).unwrap();
        (t, root)
    }

    #[test]
    fn metadata_describes_the_manifest_that_was_configured() {
        /// A clang, after whose first answer the manifest declares another option.
        struct Edits(PathBuf);
        impl Executor for Edits {
            fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
                let changed = MANIFEST
                    .replace("[\"low\", \"high\"]", "[\"on\", \"off\"]")
                    .replace("default = \"low\"", "default = \"on\"");
                fs::write(&self.0, changed)?;
                Clang.run(spec)
            }
        }
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        let edits = Edits(manifest.clone());
        // Named so that the compiler is asked, on Windows too.
        let toolchain = root.join("t.toml");
        fs::write(&toolchain, "[toolchain]\nc = \"my-cc\"\ncxx = \"my-c++\"\n").unwrap();
        let args = cli(&["--toolchain", toolchain.to_str().unwrap(), "metadata"]);
        let mut out = Vec::new();
        let code = print_metadata(&manifest, &args, &edits, &mut out).unwrap();
        assert_eq!(code, 0);
        let said: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let level = &said["project"]["options"][0];
        assert_eq!(level["value"], "low");
        assert_eq!(level["values"], serde_json::json!(["low", "high"]));
    }

    #[test]
    fn refresh_deps_and_verbose_reach_the_project_on_the_commands_progress_stream() {
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        let load = |args: &[&str]| load_project(&manifest, &cli(args), &Clang, no_log()).unwrap();

        for command in ["build", "run", "test", "install"] {
            let p = load(&[command]);
            assert!(!p.refresh_deps && p.verbose.is_none(), "{command}");
            let p = load(&[command, "--refresh-deps"]);
            assert!(p.refresh_deps && p.verbose.is_none(), "{command}");
        }
        // Where `--verbose` goes is where the command's progress goes.
        assert_eq!(load(&["build", "-v"]).verbose, Some(Stream::Stdout));
        for command in ["run", "test", "install"] {
            let p = load(&[command, "-v", "--refresh-deps"]);
            assert!(p.refresh_deps, "{command}");
            assert_eq!(p.verbose, Some(Stream::Stderr), "{command}");
        }
        // Commands that do not build have neither.
        let p = load(&["graph"]);
        assert!(!p.refresh_deps && p.verbose.is_none());
        assert!(Cli::try_parse_from(["forge", "graph", "--refresh-deps"]).is_err());
        assert!(Cli::try_parse_from(["forge", "clean", "--refresh-deps"]).is_err());
    }

    #[test]
    fn opt_flag_is_saved_to_cache_and_reused() {
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        let level = |p: &Project| p.configured.options["level"].clone();

        let p = load_project(&manifest, &cli(&["--opt", "level=high"]), &Clang, no_log()).unwrap();
        assert_eq!(level(&p).value.to_string(), "high");
        assert_eq!(level(&p).source, OptionSource::Cli);
        let cache = fs::read_to_string(cache_path(&root, None)).unwrap();
        assert!(cache.contains("level = \"high\""), "{cache}");

        // no `--opt` this time: the cached value is used
        let p = load_project(&manifest, &cli(&[]), &Clang, no_log()).unwrap();
        assert_eq!(level(&p).value.to_string(), "high");
        assert_eq!(level(&p).source, OptionSource::Cache);

        // a new value replaces the cached one
        let p = load_project(&manifest, &cli(&["--opt", "level=low"]), &Clang, no_log()).unwrap();
        assert_eq!(level(&p).value.to_string(), "low");
        let cache = fs::read_to_string(cache_path(&root, None)).unwrap();
        assert!(
            cache.contains("level = \"low\"") && !cache.contains("high"),
            "{cache}"
        );
    }

    #[test]
    fn a_rejected_opt_is_not_saved() {
        let (_t, root) = project_dir();
        let e = load_project(
            &root.join("project.toml"),
            &cli(&["--opt", "level=medium"]),
            &Clang,
            no_log(),
        )
        .err()
        .expect("medium is not a value")
        .to_string();
        assert!(e.contains("level"), "{e}");
        assert!(!cache_path(&root, None).exists());
    }

    #[test]
    fn update_needs_no_compiler_and_rejects_unknown_names() {
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        // No git dependency: nothing to do, nothing written.
        update(&manifest, None).unwrap();
        assert!(!root.join("project.lock").exists());
        let e = update(&manifest, Some("glm")).unwrap_err().to_string();
        assert!(
            e.contains("glm") && e.contains("not a git dependency"),
            "{e}"
        );
    }

    /// Records every command it is asked to run.
    struct Recording(std::sync::Mutex<Vec<String>>);
    impl Executor for Recording {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", spec.program, spec.args.join(" ")));
            Clang.run(spec)
        }
    }

    #[test]
    fn compdb_writes_the_database_and_compiles_nothing() {
        let (_t, root) = project_dir();
        let exec = Recording(Default::default());
        let args = cli(&["compdb"]);
        assert!(matches!(args.command, Some(Commands::Compdb)));
        let mut p = load_project(&root.join("project.toml"), &args, &exec, no_log()).unwrap();
        write_compdb(&mut p, &Clang, 0).unwrap();

        for file in [
            "build/debug/compile_commands.json",
            "build/compile_commands.json",
        ] {
            let text = fs::read_to_string(root.join(file)).unwrap();
            assert!(text.contains("a.c"), "{text}");
        }
        // at most a `--version` probe ran; no compile command did
        let commands = exec.0.lock().unwrap();
        assert!(
            commands.iter().all(|c| c.contains("--version")),
            "{commands:?}"
        );
    }

    #[test]
    fn compdb_names_the_cmake_dependencies_that_are_not_built() {
        let (_t, root) = project_dir();
        let manifest = concat!(
            "[workspace]
name = \"t\"
version = \"1\"
c = \"17\"
",
            "[dependency.m]
path = \"vendor/m\"
kind = \"cmake\"
expose = { target = \"m\" }
",
            "[bin.app]
sources = [\"a.c\"]
deps = [\"m\"]
",
        );
        fs::write(root.join("project.toml"), manifest).unwrap();
        fs::create_dir_all(root.join("vendor/m")).unwrap();
        let mut p = load_project(
            &root.join("project.toml"),
            &cli(&["compdb"]),
            &Clang,
            no_log(),
        )
        .unwrap();
        write_compdb(&mut p, &Clang, 0).unwrap();
        let infos: Vec<String> = diagnostic_lines(&p.diagnostics, &p.locations, 0)
            .into_iter()
            .filter(|l| l.starts_with("info:") && l.contains("forge build"))
            .collect();
        assert_eq!(infos.len(), 1, "{infos:?}");
        assert!(infos[0].contains(": m;"), "{infos:?}");
    }

    const RUN_HEAD: &str = "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n";

    fn select(manifest: &str, name: Option<&str>) -> Result<String, String> {
        let (_t, root) = project_dir();
        fs::write(root.join("project.toml"), manifest).unwrap();
        fs::create_dir_all(root.join("vendor/m")).unwrap();
        let p = load_project(&root.join("project.toml"), &cli(&["run"]), &Clang, no_log()).unwrap();
        select_bin(&p, name).map(str::to_string)
    }

    #[test]
    fn run_picks_the_only_bin_or_the_named_one() {
        let one = format!("{RUN_HEAD}[bin.app]\nsources = [\"a.c\"]\n");
        assert_eq!(select(&one, None).unwrap(), "app");
        assert_eq!(select(&one, Some("app")).unwrap(), "app");

        let two = format!("{one}[bin.tool]\nsources = [\"a.c\"]\n");
        assert_eq!(select(&two, Some("tool")).unwrap(), "tool");
        assert_eq!(
            select(&two, None).unwrap_err(),
            "several bins: app, tool; name one: forge run <bin>"
        );
    }

    #[test]
    fn run_rejects_what_is_not_a_bin() {
        let manifest = format!(
            concat!(
                "{}[lib.util]\nsources = [\"a.c\"]\n",
                "[dependency.m]\npath = \"vendor/m\"\nkind = \"cmake\"\nexpose = {{ target = \"m\" }}\n",
                "[bin.app]\nsources = [\"a.c\"]\n",
            ),
            RUN_HEAD
        );
        assert_eq!(
            select(&manifest, Some("util")).unwrap_err(),
            "`util` is a lib, not a bin; it cannot be run"
        );
        assert_eq!(
            select(&manifest, Some("m")).unwrap_err(),
            "`m` is a dependency, not a bin; it cannot be run"
        );
        assert_eq!(
            select(&manifest, Some("nope")).unwrap_err(),
            "unknown bin `nope`"
        );
        // a lib is not picked when no name is given either
        let no_bins = format!("{RUN_HEAD}[lib.util]\nsources = [\"a.c\"]\n");
        assert_eq!(
            select(&no_bins, None).unwrap_err(),
            "the manifest has no bin to run"
        );
    }

    #[test]
    fn run_takes_the_programs_arguments_after_two_dashes() {
        let a = cli(&["run", "app", "-j", "2", "--", "a", "b c", "--flag", "-v"]);
        let Some(Commands::Run {
            bin,
            jobs,
            verbose,
            args,
            ..
        }) = a.command
        else {
            panic!("expected run");
        };
        assert_eq!(bin.as_deref(), Some("app"));
        assert_eq!(jobs.map(|j| j.get()), Some(2));
        assert!(!verbose);
        assert_eq!(args, ["a", "b c", "--flag", "-v"]);

        let Some(Commands::Run { bin, args, .. }) = cli(&["run", "--", "x"]).command else {
            panic!("expected run");
        };
        assert_eq!(bin, None);
        assert_eq!(args, ["x"]);
    }

    #[test]
    fn run_refuses_a_bin_built_for_another_platform() {
        let (_t, root) = project_dir();
        let (os, arch) = host_os_arch().unwrap();
        let other = if (os.as_str(), arch.as_str()) == ("linux", "x86_64") {
            "arm64-linux"
        } else {
            "x86_64-linux"
        };
        // named apart from the host's own compiler, so the target is accepted
        fs::write(
            root.join("tc.toml"),
            "[toolchain]
c = \"my-cc\"
cxx = \"my-c++\"
",
        )
        .unwrap();
        let tc = root.join("tc.toml");
        let a = cli(&[
            "--target",
            other,
            "--toolchain",
            tc.to_str().unwrap(),
            "run",
        ]);
        let p = load_project(&root.join("project.toml"), &a, &Clang, no_log()).unwrap();
        let e = run_bin(&p, "app", &[]).unwrap_err().to_string();
        assert_eq!(
            e,
            format!("built for {other}; cannot run it on this machine")
        );
    }

    #[test]
    fn test_takes_words_filters_and_the_programs_arguments() {
        let a = cli(&[
            "test",
            "engine",
            "./tests",
            "-l",
            "unit",
            "--label",
            "fast",
            "--skip",
            "slow",
            "--skip",
            "x",
            "--list",
            "-j",
            "3",
            "-v",
            "--message-format",
            "json",
            "--",
            "a",
            "--flag",
            "-l",
        ]);
        let Some(Commands::Test {
            words,
            label,
            skip,
            list,
            jobs,
            verbose,
            message_format,
            args,
            ..
        }) = a.command
        else {
            panic!("expected test");
        };
        assert_eq!(message_format, ReportFormat::Json);
        assert_eq!(words, ["engine", "./tests"]);
        assert_eq!(label, ["unit", "fast"]);
        assert_eq!(skip, ["slow", "x"]);
        assert!(list && verbose);
        assert_eq!(jobs.map(|j| j.get()), Some(3));
        assert_eq!(args, ["a", "--flag", "-l"]);

        let Some(Commands::Test {
            words,
            label,
            skip,
            list,
            message_format,
            args,
            ..
        }) = cli(&["test"]).command
        else {
            panic!("expected test");
        };
        assert_eq!(message_format, ReportFormat::Text);
        assert!(words.is_empty() && label.is_empty() && skip.is_empty() && args.is_empty());
        assert!(!list);

        // the global flags are accepted, before or after the subcommand
        let a = cli(&[
            "-p",
            "release",
            "test",
            "--target",
            "arm64-macos",
            "--opt",
            "a=b",
        ]);
        assert_eq!(a.profile.as_deref(), Some("release"));
        assert_eq!(a.platform_target.as_deref(), Some("arm64-macos"));
        assert_eq!(a.opt, ["a=b"]);
        let a = cli(&["test", "--toolchain", "t.toml", "-p", "release"]);
        assert_eq!(a.toolchain, Some(PathBuf::from("t.toml")));
    }

    #[test]
    fn test_loads_its_dependencies_like_build() {
        assert!(needs_dependencies(cli(&["test"]).command.as_ref()));
    }

    #[test]
    fn test_refuses_programs_built_for_another_platform() {
        let (_t, root) = project_dir();
        let (os, arch) = host_os_arch().unwrap();
        let other = if (os.as_str(), arch.as_str()) == ("linux", "x86_64") {
            "arm64-linux"
        } else {
            "x86_64-linux"
        };
        fs::write(
            root.join("tc.toml"),
            "[toolchain]\nc = \"my-cc\"\ncxx = \"my-c++\"\n",
        )
        .unwrap();
        let tc = root.join("tc.toml");
        let a = cli(&[
            "--target",
            other,
            "--toolchain",
            tc.to_str().unwrap(),
            "test",
        ]);
        let p = load_project(&root.join("project.toml"), &a, &Clang, no_log()).unwrap();
        let e = check_runnable(&p, &[]).unwrap_err();
        assert_eq!(
            e,
            format!(
                "forge cannot run programs built for {other} on this machine; \
                 `forge build <test> --target {other}` only builds them"
            )
        );
        // the host's own platform is fine, spelled out or not
        let host = format!("{}-{}", arch.as_str(), os.as_str());
        let a = cli(&["--target", &host, "test"]);
        let p = load_project(&root.join("project.toml"), &a, &Clang, no_log()).unwrap();
        check_runnable(&p, &[]).unwrap();
        let p = load_project(
            &root.join("project.toml"),
            &cli(&["test"]),
            &Clang,
            no_log(),
        )
        .unwrap();
        check_runnable(&p, &[]).unwrap();
    }

    #[test]
    fn install_takes_targets_directories_and_the_shared_flags() {
        let a = cli(&[
            "install",
            "engine",
            "app",
            "--prefix",
            "/opt/x",
            "--destdir",
            "stage",
            "-j",
            "2",
            "-v",
            "--target",
            "arm64-macos",
            "--opt",
            "a=b",
        ]);
        assert_eq!(a.platform_target.as_deref(), Some("arm64-macos"));
        assert_eq!(a.opt, ["a=b"]);
        let Some(Commands::Install {
            targets,
            prefix,
            destdir,
            jobs,
            verbose,
            ..
        }) = a.command
        else {
            panic!("expected install");
        };
        assert_eq!(targets, ["engine", "app"]);
        assert_eq!(prefix, Some(PathBuf::from("/opt/x")));
        assert_eq!(destdir, Some(PathBuf::from("stage")));
        assert_eq!(jobs.map(|j| j.get()), Some(2));
        assert!(verbose);

        let Some(Commands::Install {
            targets,
            prefix,
            destdir,
            jobs,
            verbose,
            ..
        }) = cli(&["install"]).command
        else {
            panic!("expected install");
        };
        assert!(targets.is_empty() && prefix.is_none() && destdir.is_none());
        assert!(jobs.is_none() && !verbose);
    }

    #[test]
    fn install_builds_release_unless_a_profile_is_given() {
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        let load = |args: &[&str]| load_project(&manifest, &cli(args), &Clang, no_log()).unwrap();
        assert_eq!(load(&["install"]).profile, "release");
        assert_eq!(load(&["install", "-p", "debug"]).profile, "debug");
        assert_eq!(load(&["-p", "debug", "install"]).profile, "debug");
        // the other commands keep their default
        assert_eq!(load(&["build"]).profile, "debug");
        assert_eq!(load(&["test"]).profile, "debug");
    }

    #[test]
    fn install_loads_its_dependencies_like_build() {
        assert!(needs_dependencies(cli(&["install"]).command.as_ref()));
    }

    #[test]
    fn install_checks_the_prefix_and_the_targets_before_building() {
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        let load = |args: &[&str]| load_project(&manifest, &cli(args), &Clang, no_log()).unwrap();
        let err = |args: &[&str], prefix: Option<&str>, targets: &[&str]| {
            let p = load(args);
            let targets: Vec<String> = targets.iter().map(|t| t.to_string()).collect();
            install_plan(&p, prefix.map(Path::new), None, &targets)
                .expect_err("rejected")
                .to_string()
        };
        // pinned: the platform decides what an absolute prefix is. The
        // toolchain is clang, which targets both: the host's default compiler
        // (MSVC on Windows) cannot target Linux.
        let toolchain = root.join("toolchain.toml");
        fs::write(
            &toolchain,
            "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\n",
        )
        .unwrap();
        let toolchain = toolchain.to_str().unwrap();
        let linux = [
            "install",
            "--toolchain",
            toolchain,
            "--target",
            "x86_64-linux",
        ];
        assert!(err(&linux, Some("opt/x"), &[]).contains("not an absolute path"));
        assert!(err(&linux, Some("/opt/x"), &["nope"]).contains("`nope`"));
        let win = [
            "install",
            "--toolchain",
            toolchain,
            "--target",
            "x86_64-windows",
        ];
        assert!(err(&win, None, &[]).contains("--prefix is required"));
    }

    #[test]
    fn only_clean_and_metadata_skip_the_dependencies() {
        for (args, want) in [
            (&["clean"][..], false),
            (&["clean", "--all"], false),
            (&["metadata"], false),
            (&["run"], true),
            (&["build"], true),
            (&["graph"], true),
            (&["compdb"], true),
            (&["test"], true),
            (&["explain"], true),
            (&[], true),
        ] {
            assert_eq!(
                needs_dependencies(cli(args).command.as_ref()),
                want,
                "{args:?}"
            );
        }
    }

    #[test]
    fn clean_loads_a_project_whose_dependency_is_missing() {
        let (_t, root) = project_dir();
        let manifest = concat!(
            "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
            "[dependency.p]\npath = \"vendor/p\"\nkind = \"prebuilt\"\nlibs = [\"p\"]\n",
            "[bin.app]\nsources = [\"a.c\"]\ndeps = [\"p\"]\n",
        );
        fs::write(root.join("project.toml"), manifest).unwrap();
        fs::create_dir_all(root.join("vendor/p")).unwrap();
        let path = root.join("project.toml");
        let e = load_project(&path, &cli(&["build"]), &Clang, no_log())
            .err()
            .expect("the library file is missing")
            .to_string();
        assert!(e.contains("dependency.p"), "{e}");
        load_project(&path, &cli(&["clean"]), &Clang, no_log()).unwrap();
    }

    #[test]
    fn only_clean_all_removes_the_tool_cache() {
        let (_t, root) = project_dir();
        let manifest = root.join("project.toml");
        let clean = |args: &[&str]| {
            let manifest = ["--manifest", manifest.to_str().unwrap(), "clean"];
            run_with(cli(&[&manifest[..], args].concat()), &Clang).unwrap();
        };
        clean(&[]);
        assert!(
            !root.join("build").exists(),
            "nothing to clean, nothing made"
        );

        fs::create_dir_all(root.join("build/debug")).unwrap();
        fs::write(root.join("build/tools.db"), "").unwrap();
        clean(&[]);
        assert!(!root.join("build/debug").exists());
        assert!(root.join("build/tools.db").is_file());
        clean(&["--all"]);
        assert!(!root.join("build").exists());
    }

    #[test]
    fn a_malformed_opt_is_an_error() {
        let (_t, root) = project_dir();
        let e = load_project(
            &root.join("project.toml"),
            &cli(&["--opt", "level"]),
            &Clang,
            no_log(),
        )
        .err()
        .expect("no value")
        .to_string();
        assert!(e.contains("--opt"), "{e}");
    }

    #[test]
    fn target_and_toolchain_are_global_flags() {
        // `--target` coexists with the positional target of `build`, before
        // or after the subcommand.
        let a = cli(&["--target", "arm64-macos", "build", "app"]);
        assert_eq!(a.platform_target.as_deref(), Some("arm64-macos"));
        let Some(Commands::Build { target, .. }) = a.command else {
            panic!("expected build");
        };
        assert_eq!(target.as_deref(), Some("app"));

        let a = cli(&[
            "build",
            "app",
            "--target",
            "x86_64-linux",
            "--toolchain",
            "t.toml",
        ]);
        assert_eq!(a.platform_target.as_deref(), Some("x86_64-linux"));
        assert_eq!(a.toolchain, Some(PathBuf::from("t.toml")));
        assert!(cli(&["graph"]).platform_target.is_none());
    }

    #[test]
    fn only_one_axis_is_rejected() {
        let (_t, root) = project_dir();
        let e = load_project(
            &root.join("project.toml"),
            &cli(&["--target", "arm64"]),
            &Clang,
            no_log(),
        )
        .err()
        .expect("one axis is not a target")
        .to_string();
        assert!(e.contains("<arch>-<os>"), "{e}");
    }

    #[test]
    fn target_and_toolchain_reach_the_project() {
        let (_t, root) = project_dir();
        fs::write(
            root.join("tc.toml"),
            "[toolchain]\nc = \"my-cc\"\ncxx = \"my-c++\"\n",
        )
        .unwrap();
        let a = cli(&[
            "--target",
            "arm64-macos",
            "--toolchain",
            root.join("tc.toml").to_str().unwrap(),
        ]);
        let p = load_project(&root.join("project.toml"), &a, &Clang, no_log()).unwrap();
        assert_eq!(p.toolchains.c, "my-cc");
        assert_eq!(p.build_dir(), PathBuf::from("build/arm64-macos/debug"));
        assert_eq!(p.build_root(), PathBuf::from("build"));
    }

    /// Pretends to be clang and the archiver: every output is written, and
    /// compiling `fail` fails.
    struct Tools {
        fail: Option<&'static str>,
    }

    impl Executor for Tools {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            let args = &spec.args;
            let after = |flag: &str| {
                let i = args.iter().position(|a| a == flag)?;
                Some(args[i + 1].clone())
            };
            let ok = |stdout: &str| {
                Ok(Outcome {
                    signal: None,
                    code: Some(0),
                    stdout: stdout.to_string(),
                    stderr: String::new(),
                })
            };
            if args.iter().any(|a| a == "--version") {
                return ok("clang version 17.0.0\n");
            }
            if let Some(source) = after("-c") {
                if self.fail == Some(source.as_str()) {
                    return Ok(Outcome {
                        signal: None,
                        code: Some(1),
                        stdout: String::new(),
                        stderr: format!("{source}: error: boom\n"),
                    });
                }
                let (out, depfile) = (after("-o").unwrap(), after("-MF").unwrap());
                fs::write(spec.cwd.join(depfile), format!("{out}: {source}\n")).unwrap();
                fs::write(spec.cwd.join(out), "object").unwrap();
            } else {
                let out = after("-o").unwrap_or_else(|| args[1].clone());
                fs::write(spec.cwd.join(out), "binary").unwrap();
            }
            ok("")
        }
    }

    /// The command line of a project in `root` that builds for Linux with
    /// clang, wherever the tests run.
    fn pinned(root: &Path, args: &[&str]) -> Cli {
        fs::write(
            root.join("tc.toml"),
            "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\n",
        )
        .unwrap();
        // forge does not trust a file written in the clock tick of a compile's
        // launch, as the test's files could be.
        crate::tool_cache::settle();
        let (manifest, tc) = (root.join("project.toml"), root.join("tc.toml"));
        let mut all = vec![
            "--manifest",
            manifest.to_str().unwrap(),
            "--toolchain",
            tc.to_str().unwrap(),
            "--target",
            "x86_64-linux",
        ];
        all.extend_from_slice(args);
        cli(&all)
    }

    fn logs_dir(root: &Path, profile: &str) -> PathBuf {
        root.join("build")
            .join("x86_64-linux")
            .join(profile)
            .join("logs")
    }

    /// The one run directory of the profile.
    fn only_run(root: &Path, profile: &str) -> PathBuf {
        let runs: Vec<PathBuf> = fs::read_dir(logs_dir(root, profile))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(runs.len(), 1, "{runs:?}");
        runs.into_iter().next().unwrap()
    }

    fn lines_of(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(String::from)
            .collect()
    }

    #[test]
    fn a_build_logs_its_header_its_tasks_and_its_end() {
        let (_t, root) = project_dir();
        let code = run_with(pinned(&root, &["build"]), &Tools { fail: None }).unwrap();
        assert_eq!(code, 0);

        let lines = lines_of(&only_run(&root, "debug").join("build.log"));
        assert!(lines[0].starts_with("forge "), "{lines:?}");
        assert!(lines.contains(&"profile: debug".to_string()), "{lines:?}");
        assert!(
            lines.contains(&"target: x86_64-linux".to_string()),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.starts_with("== Compiling ")));
        assert!(lines.iter().any(|l| l.starts_with("== Linking ")));
        let last = lines.last().unwrap();
        assert!(
            last.starts_with("== done (") && last.ends_with("s, ok)"),
            "{last}"
        );
        assert!(only_run(&root, "debug").join("timings.tsv").is_file());
    }

    #[test]
    fn a_failed_build_points_at_its_log_in_the_last_line() {
        let (_t, root) = project_dir();
        let tools = Tools { fail: Some("a.c") };
        let e = run_with(pinned(&root, &["build"]), &tools).unwrap_err();

        let log = only_run(&root, "debug").join("build.log");
        let lines = lines_of(&log);
        assert_eq!(
            lines.last().unwrap().split(", ").nth(1).unwrap(),
            "FAILED: 1 task(s) failed)"
        );
        assert!(lines.iter().any(|l| l.contains("a.c: error: boom")));

        // `cli_main` prints these, in this order, and nothing after them.
        assert_eq!(
            error_report(e.as_ref()),
            [
                "error: 1 task(s) failed".to_string(),
                format!("note: full output in {}", path_arg(&log))
            ]
        );
    }

    #[test]
    fn an_error_without_a_log_has_no_note() {
        let plain: Box<dyn Error> = "no such thing".into();
        assert_eq!(error_report(plain.as_ref()), ["error: no such thing"]);

        // The log cannot be made: a file is where `logs` should be.
        let (_t, root) = project_dir();
        fs::create_dir_all(logs_dir(&root, "debug").parent().unwrap()).unwrap();
        fs::write(logs_dir(&root, "debug"), "in the way").unwrap();
        let tools = Tools { fail: Some("a.c") };
        let e = run_with(pinned(&root, &["build"]), &tools).unwrap_err();
        assert_eq!(error_report(e.as_ref()), ["error: 1 task(s) failed"]);
    }

    #[test]
    fn a_failure_before_the_build_is_in_the_log_too() {
        let (_t, root) = project_dir();
        let e = run_with(pinned(&root, &["build", "nope"]), &Tools { fail: None }).unwrap_err();
        let log = only_run(&root, "debug").join("build.log");
        assert!(lines_of(&log).last().unwrap().contains(", FAILED: "));
        let report = error_report(e.as_ref());
        assert_eq!(report.len(), 2, "{report:?}");
        assert!(report[1].starts_with("note: full output in "));
    }

    #[test]
    fn run_logs_its_build_and_not_the_program() {
        let (_t, root) = project_dir();
        // The program cannot run here: it is a text file, or for another
        // platform. Either way the build has been logged and finished.
        let e = run_with(pinned(&root, &["run"]), &Tools { fail: None }).unwrap_err();
        let lines = lines_of(&only_run(&root, "debug").join("build.log"));
        assert!(lines.iter().any(|l| l.starts_with("== Linking ")));
        assert!(lines.last().unwrap().ends_with("s, ok)"), "{lines:?}");
        // The error is the program's, so there is no log to point at.
        assert_eq!(error_report(e.as_ref()).len(), 1);
    }

    #[test]
    fn commands_that_build_nothing_make_no_run_directory() {
        let (_t, root) = project_dir();
        fs::write(root.join("t.c"), "").unwrap();
        fs::write(
            root.join("project.toml"),
            format!("{MANIFEST}[test.unit]\nsources = [\"t.c\"]\n"),
        )
        .unwrap();
        let tools = Tools { fail: None };
        for args in [
            &["test", "--list"][..],
            &["test", "nope"],
            &["graph"],
            &["compdb"],
            &["explain"],
        ] {
            let _ = run_with(pinned(&root, args), &tools);
            assert!(
                !logs_dir(&root, "debug").exists(),
                "{args:?} made a run directory"
            );
        }
        // A build does.
        run_with(pinned(&root, &["build"]), &tools).unwrap();
        assert!(logs_dir(&root, "debug").is_dir());
        // And clean takes it away with everything else.
        run_with(pinned(&root, &["clean"]), &tools).unwrap();
        assert!(!logs_dir(&root, "debug").exists());
    }

    #[test]
    fn install_logs_after_its_command_line_is_checked() {
        let (_t, root) = project_dir();
        let tools = Tools { fail: None };
        let stage = root.join("stage");
        let stage = stage.to_str().unwrap();

        let bad = pinned(
            &root,
            &["install", "--prefix", "not/absolute", "--destdir", stage],
        );
        assert!(run_with(bad, &tools).is_err());
        assert!(
            !logs_dir(&root, "release").exists(),
            "a mistake in the command line"
        );

        let good = pinned(
            &root,
            &["install", "--prefix", "/opt/x", "--destdir", stage],
        );
        assert_eq!(run_with(good, &tools).unwrap(), 0);
        let lines = lines_of(&only_run(&root, "release").join("build.log"));
        assert!(lines.iter().any(|l| l.starts_with("== Linking ")));
        assert!(lines.last().unwrap().ends_with("s, ok)"), "{lines:?}");
        // The install builds release unless told otherwise.
        assert!(lines.contains(&"profile: release".to_string()), "{lines:?}");
    }

    /// A project that needs a system package no host has.
    fn project_needing_a_missing_package(root: &Path) {
        fs::write(
            root.join("project.toml"),
            format!(
                "{MANIFEST}[dependency.nope]\nkind = \"system\"\nfind = \"forge-no-such-package\"\n"
            )
            .replace(
                "sources = [\"a.c\"]\n",
                "sources = [\"a.c\"]\ndeps = [\"nope\"]\n",
            ),
        )
        .unwrap();
    }

    #[test]
    fn a_dependency_that_fails_while_loading_keeps_its_log_and_names_it() {
        let (_t, root) = project_dir();
        project_needing_a_missing_package(&root);
        let e = run_with(pinned(&root, &["build"]), &Tools { fail: None }).unwrap_err();

        let run = only_run(&root, "debug");
        let dep_log = run.join("deps").join("nope-probe.log");
        assert!(dep_log.is_file(), "the probe's output is kept");
        let lines = lines_of(&run.join("build.log"));
        assert!(
            lines.iter().any(|l| l.starts_with("== probe nope (")),
            "{lines:?}"
        );
        // The error may be several lines long (what CMake printed).
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("== done (") && l.contains("s, FAILED: ")),
            "{lines:?}"
        );
        assert!(lines.contains(&"profile: debug".to_string()), "{lines:?}");

        let report = error_report(e.as_ref());
        assert_eq!(report.len(), 2, "{report:?}");
        assert_eq!(
            report[1],
            format!("note: full output in {}", path_arg(&dep_log))
        );
    }

    #[test]
    fn a_dependency_failure_in_a_command_that_does_not_log_leaves_no_log() {
        let (_t, root) = project_dir();
        project_needing_a_missing_package(&root);
        let e = run_with(pinned(&root, &["compdb"]), &Tools { fail: None }).unwrap_err();
        assert_eq!(error_report(e.as_ref()).len(), 1);
        assert!(!logs_dir(&root, "debug").exists());
    }

    /// A project loaded with a pending log, the way `run_with` does it.
    fn loaded_with(root: &Path, log: &Arc<RunLog>) -> Project {
        let args = pinned(root, &["build"]);
        load_project(&root.join("project.toml"), &args, &Clang, log.clone()).unwrap()
    }

    fn probe(name: &str, end: crate::deps::StepEnd) -> crate::deps::Step<'_> {
        crate::deps::Step {
            kind: crate::run_log::TimingKind::Probe,
            name,
            start_ms: 0,
            duration: std::time::Duration::from_millis(5),
            end,
            output: "$ pkg-config --exists zlib\n",
        }
    }

    #[test]
    fn what_loading_recorded_comes_after_the_header_when_the_log_starts() {
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let project = loaded_with(&root, &log);
        crate::deps::record_step(&log, &probe("zlib", crate::deps::StepEnd::Ok));
        assert!(log.dir().is_none(), "no run directory while loading");
        assert!(!logs_dir(&root, "debug").exists());

        let command = CommandLog::start(&project, Stream::Stderr, false);
        command.done("ok");
        let run = only_run(&root, "debug");
        let lines = lines_of(&run.join("build.log"));
        let target = lines
            .iter()
            .position(|l| l.starts_with("target: "))
            .unwrap();
        let step = lines
            .iter()
            .position(|l| l.starts_with("== probe zlib ("))
            .unwrap();
        let done = lines
            .iter()
            .position(|l| l.starts_with("== done ("))
            .unwrap();
        assert!(target < step && step < done, "{lines:?}");
        assert!(run.join("deps").join("zlib-probe.log").is_file());
    }

    #[test]
    fn a_log_that_is_never_started_writes_nothing() {
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let _project = loaded_with(&root, &log);
        crate::deps::record_step(&log, &probe("zlib", crate::deps::StepEnd::Ok));
        drop(log);
        assert!(!root.join("build").join("x86_64-linux").exists());
    }

    #[test]
    fn a_failed_dependency_step_replaces_build_log_in_the_note() {
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let project = loaded_with(&root, &log);
        let command = CommandLog::start(&project, Stream::Stderr, false);

        let step = crate::deps::Step {
            kind: crate::run_log::TimingKind::CmakeBuild,
            end: crate::deps::StepEnd::Failed(Some(2)),
            ..probe("glfw", crate::deps::StepEnd::Ok)
        };
        let dep_log = crate::deps::record_step(&log, &step).unwrap();
        let e = command
            .finish::<()>(Err("dependency.glfw: `cmake --build ...` failed".into()))
            .unwrap_err();
        assert_eq!(
            error_report(e.as_ref()),
            [
                "error: dependency.glfw: `cmake --build ...` failed".to_string(),
                format!("note: full output in {}", path_arg(&dep_log))
            ]
        );
        assert_eq!(dep_log.file_name().unwrap(), "glfw-build.log");
        // `build.log` still tells the whole story.
        let lines = lines_of(&only_run(&root, "debug").join("build.log"));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("FAILED (exit 2)) -> deps/glfw-build.log")),
            "{lines:?}"
        );
        assert!(lines.last().unwrap().contains("FAILED: dependency.glfw"));
    }

    /// [`Tools`], pressing Ctrl-C at the command that runs `at` or has it among
    /// its arguments, which then succeeds.
    struct Interrupting {
        at: &'static str,
        interrupt: Interrupt,
    }

    impl Executor for Interrupting {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            if spec.program == self.at || spec.args.iter().any(|a| a == self.at) {
                self.interrupt.set();
            }
            Tools { fail: None }.run(spec)
        }
    }

    /// The error of the command `args`, interrupted at `at`.
    fn interrupted_at(root: &Path, args: &[&str], at: &'static str) -> (Box<dyn Error>, Interrupt) {
        let interrupt = Interrupt::new();
        let mut command = pinned(root, args);
        command.interrupt = interrupt.clone();
        let tools = Interrupting {
            at,
            interrupt: interrupt.clone(),
        };
        (run_with(command, &tools).unwrap_err(), interrupt)
    }

    #[test]
    fn an_interrupted_command_prints_one_line_and_exits_130() {
        let stage = tempfile::tempdir().unwrap();
        let stage = stage.path().to_str().unwrap();
        let cases: [(&[&str], &str); 4] = [
            (&["build"], "debug"),
            // the program is not run: that would be another error
            (&["run"], "debug"),
            (&["test"], "debug"),
            (
                &["install", "--prefix", "/opt/x", "--destdir", stage],
                "release",
            ),
        ];
        for (args, profile) in cases {
            // `forge test` refuses up front to run what this host cannot
            if args[0] == "test" && !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                continue;
            }
            let (_t, root) = project_dir();
            fs::write(root.join("t.c"), "").unwrap();
            fs::write(
                root.join("project.toml"),
                format!("{MANIFEST}[test.unit]\nsources = [\"t.c\"]\n"),
            )
            .unwrap();
            let source = if args[0] == "test" { "t.c" } else { "a.c" };
            let (e, interrupt) = interrupted_at(&root, args, source);
            assert_eq!(
                error_report(e.as_ref()),
                ["Build interrupted: kept 1 finished task(s)"],
                "{args:?}"
            );
            assert_eq!(failure_code(&interrupt), 130, "{args:?}");
            let lines = lines_of(&only_run(&root, profile).join("build.log"));
            let last = lines.last().unwrap();
            assert!(
                last.starts_with("== done (") && last.ends_with("s, interrupted)"),
                "{args:?}: {last}"
            );
        }
        assert_eq!(fs::read_dir(stage).unwrap().count(), 0, "nothing installed");
    }

    #[test]
    fn a_command_interrupted_while_loading_says_the_same() {
        let (_t, root) = project_dir();
        // the C compiler is the last thing loading asks: the C++ one comes first
        let (e, interrupt) = interrupted_at(&root, &["build"], "clang");
        assert_eq!(
            error_report(e.as_ref()),
            ["Build interrupted: kept 0 finished task(s)"]
        );
        assert_eq!(failure_code(&interrupt), 130);
        let lines = lines_of(&only_run(&root, "debug").join("build.log"));
        assert!(
            lines.last().unwrap().ends_with("s, interrupted)"),
            "{lines:?}"
        );
    }

    /// Every probe fails with the Ctrl-C that it presses.
    struct Killed(Interrupt);

    impl Executor for Killed {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            self.0.set();
            Err(io::Error::other("interrupted"))
        }
    }

    #[test]
    fn a_compiler_probe_ended_by_ctrl_c_is_not_an_error() {
        let (_t, root) = project_dir();
        let interrupt = Interrupt::new();
        let mut command = pinned(&root, &["build"]);
        command.interrupt = interrupt.clone();
        let e = run_with(command, &Killed(interrupt.clone())).unwrap_err();
        assert_eq!(
            error_report(e.as_ref()),
            ["Build interrupted: kept 0 finished task(s)"]
        );
        assert_eq!(failure_code(&interrupt), 130);
    }

    /// [`Tools`], but what it links is the shell, so that the programs of
    /// `forge test` run, as `sh` with the table's `args`.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    struct ShellPrograms;

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    impl Executor for ShellPrograms {
        fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
            let outcome = Tools { fail: None }.run(spec)?;
            let compiles = spec.args.iter().any(|a| a == "-c");
            if let Some(i) = spec.args.iter().position(|a| a == "-o")
                && !compiles
            {
                let program = spec.cwd.join(&spec.args[i + 1]);
                fs::remove_file(&program)?;
                std::os::unix::fs::symlink("/bin/sh", program)?;
            }
            Ok(outcome)
        }
    }

    // `forge test` runs what it built, so only where `pinned` is the host.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn an_interrupted_test_run_exits_128_plus_the_signal_and_its_log_says_so() {
        use std::time::{Duration, Instant};
        let table = |name: &str, script: &str| {
            format!("[test.{name}]\nsources = [\"t.c\"]\nargs = [\"-c\", \"{script}\"]\n")
        };
        // Ctrl-C and `SIGTERM`
        for (first, signal, exit_code, result) in [
            ("exit 0", 2, 130, "s, interrupted)"),
            (
                "exit 3",
                15,
                143,
                "s, interrupted, FAILED: 1 test program(s) failed)",
            ),
        ] {
            let (_t, root) = project_dir();
            fs::write(root.join("t.c"), "").unwrap();
            // in this order, one at a time
            let tables = table("a", first) + &table("b", ": > started; exec sleep 30.713");
            fs::write(root.join("project.toml"), format!("{MANIFEST}{tables}")).unwrap();
            let interrupt = Interrupt::new();
            let mut command = pinned(&root, &["test", "-j", "1"]);
            command.interrupt = interrupt.clone();
            let presser = {
                let (interrupt, started) = (interrupt.clone(), root.join("started"));
                std::thread::spawn(move || {
                    let give_up = Instant::now() + Duration::from_secs(20);
                    while !started.exists() && Instant::now() < give_up {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    interrupt.receive(signal);
                    Instant::now()
                })
            };

            // not the real stdout, which the test harness does not capture
            let code = run_reporting_to(command, &ShellPrograms, &mut Vec::new()).unwrap();
            let pressed = presser.join().unwrap();
            assert!(pressed.elapsed() < Duration::from_secs(10), "{first}");
            assert_eq!(code, exit_code, "{first}");
            let run = only_run(&root, "debug");
            let lines = lines_of(&run.join("build.log"));
            assert!(lines.last().unwrap().ends_with(result), "{lines:?}");
            let report = lines_of(&run.join("test.log"));
            assert!(
                report
                    .iter()
                    .any(|l| l.starts_with("Test run interrupted: ")),
                "{report:?}"
            );
        }
    }

    /// Collects what is printed, and sets the flag once `after` lines are out.
    struct PressingOutput {
        printed: Vec<u8>,
        after: usize,
        interrupt: Interrupt,
    }

    impl PressingOutput {
        fn new(after: usize, interrupt: &Interrupt) -> PressingOutput {
            let interrupt = interrupt.clone();
            if after == 0 {
                interrupt.set();
            }
            PressingOutput {
                printed: Vec::new(),
                after,
                interrupt,
            }
        }
    }

    impl io::Write for PressingOutput {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.printed.extend_from_slice(buf);
            if self.printed.iter().filter(|&&b| b == b'\n').count() >= self.after {
                self.interrupt.set();
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A plan to copy two headers below `root`/prefix.
    fn two_headers(root: &Path) -> (InstallDirs, InstallPlan) {
        let prefix = root.join("prefix");
        let headers = ["a.h", "b.h"]
            .map(|name| {
                fs::write(root.join(name), name).unwrap();
                let relative = Path::new("include").join(name);
                install::InstallFile {
                    source: root.join(name),
                    dest: prefix.join(&relative),
                    relative,
                    executable: false,
                }
            })
            .to_vec();
        let dirs = InstallDirs {
            prefix: prefix.clone(),
            destdir: None,
        };
        let plan = InstallPlan {
            prefix,
            destdir: None,
            files: Vec::new(),
            headers,
            libraries: Vec::new(),
        };
        (dirs, plan)
    }

    #[test]
    fn an_install_interrupted_while_copying_says_how_far_it_got() {
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let mut project = loaded_with(&root, &log);
        project.interrupt = Interrupt::new();
        let command = CommandLog::start(&project, Stream::Stderr, false);
        let (dirs, plan) = two_headers(&root);
        let mut out = PressingOutput::new(1, &project.interrupt);

        let result = copy_to_prefix(&project, &plan, &[], &dirs, &mut out);
        let e = command
            .finish(result.map_err(Box::<dyn Error>::from))
            .unwrap_err();

        assert_eq!(
            String::from_utf8(out.printed).unwrap(),
            "Installing include/a.h\n"
        );
        assert_eq!(
            error_report(e.as_ref()),
            ["Install interrupted: installed 1 of 2 file(s)"]
        );
        assert_eq!(failure_code(&project.interrupt), 130);
        let lines = lines_of(&only_run(&root, "debug").join("build.log"));
        assert!(
            lines.last().unwrap().ends_with("s, interrupted)"),
            "{lines:?}"
        );
    }

    /// A press that comes with the last file has nothing left to stop.
    #[test]
    fn an_install_that_copied_everything_says_where_to() {
        let (_t, root) = project_dir();
        let mut project = loaded_with(&root, &no_log());
        project.interrupt = Interrupt::new();
        let (dirs, plan) = two_headers(&root);
        let mut out = PressingOutput::new(2, &project.interrupt);

        copy_to_prefix(&project, &plan, &[], &dirs, &mut out).unwrap();

        assert_eq!(
            String::from_utf8(out.printed).unwrap(),
            format!(
                "Installing include/a.h\nInstalling include/b.h\nInstalled to {}\n",
                plan.prefix.display()
            )
        );
    }

    /// The project of `root`, loaded for this machine.
    fn host_project(root: &Path, log: &Arc<RunLog>) -> Project {
        fs::write(
            root.join("tc.toml"),
            "[toolchain]\nc = \"clang\"\ncxx = \"clang++\"\n",
        )
        .unwrap();
        let tc = root.join("tc.toml");
        let args = cli(&["--toolchain", tc.to_str().unwrap(), "run"]);
        load_project(&root.join("project.toml"), &args, &Clang, log.clone()).unwrap()
    }

    /// A press between the build's last look at the flag and the program's
    /// start: the program is not run.
    #[test]
    fn a_run_interrupted_before_its_program_starts_does_not_run_it() {
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let mut project = host_project(&root, &log);
        project.interrupt = Interrupt::new();
        project.interrupt.set();
        let command = CommandLog::start(&project, Stream::Stderr, false);

        // there is no program, so trying to start it would be another error
        let e = run_built(&project, "app", &[], Ok(()), &command).unwrap_err();

        assert_eq!(
            error_report(e.as_ref()),
            ["Run interrupted: the program was not run"]
        );
        assert_eq!(failure_code(&project.interrupt), 130);
        let lines = lines_of(&log.build_log_path().unwrap());
        assert!(
            lines.last().unwrap().ends_with("s, interrupted)"),
            "{lines:?}"
        );
    }

    #[test]
    fn a_program_that_cannot_be_started_is_an_error() {
        let (_t, root) = project_dir();
        // nothing was built
        let project = host_project(&root, &no_log());
        let e = run_bin(&project, "app", &[]).unwrap_err().to_string();
        assert!(e.starts_with("cannot run "), "{e}");
    }

    /// Set for the child of the test below only.
    #[cfg(unix)]
    const HANDLING: &str = "FORGE_TEST_RUN_HANDLING_CTRL_C";

    /// `exec` resets a handled signal by itself, so only the disposition
    /// before it shows that `forge run` gives up the handler ahead of its last
    /// look at the flag. Read in a child, as the handler is process-wide.
    #[cfg(unix)]
    #[test]
    fn forge_run_gives_up_the_handler_before_it_looks_at_the_flag() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cli::tests::helper_that_runs_with_the_handler"])
            .env(HANDLING, "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(stdout.contains("1 passed"), "{stdout}");
    }

    /// Does nothing unless run by the test above. The flag is set, so the run
    /// stops after the look at it and no program is started.
    #[cfg(unix)]
    #[test]
    fn helper_that_runs_with_the_handler() {
        if std::env::var_os(HANDLING).is_none() {
            return;
        }
        // SAFETY: `signal` takes plain integers; no handler of ours is lost.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
        }
        interrupt::install().unwrap();
        // each is handled, but for the one that was ignored
        assert!(![libc::SIG_DFL, libc::SIG_IGN].contains(&disposition(libc::SIGINT)));
        assert!(![libc::SIG_DFL, libc::SIG_IGN].contains(&disposition(libc::SIGTERM)));
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let mut project = host_project(&root, &log);
        project.interrupt = Interrupt::new();
        project.interrupt.set();
        let command = CommandLog::start(&project, Stream::Stderr, false);
        run_built(&project, "app", &[], Ok(()), &command).unwrap_err();

        assert_eq!(disposition(libc::SIGINT), libc::SIG_DFL);
        assert_eq!(disposition(libc::SIGTERM), libc::SIG_DFL);
        assert_eq!(disposition(libc::SIGHUP), libc::SIG_IGN);
    }

    /// What `signal` does to this process.
    #[cfg(unix)]
    fn disposition(signal: libc::c_int) -> libc::sighandler_t {
        // SAFETY: zero is valid for the struct; no new action is passed.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `current` is ours to write.
        let rc = unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) };
        assert_eq!(rc, 0);
        current.sa_sigaction
    }

    /// The program of the test below: this test binary, copied to where the
    /// bin is built. Does nothing unless run from there.
    #[cfg(windows)]
    #[test]
    fn helper_program_of_forge_run() {
        use std::time::{Duration, Instant};
        let exe = std::env::current_exe().unwrap();
        if exe.file_stem().is_none_or(|name| name != "app") {
            return;
        }
        let dir = exe.parent().unwrap();
        fs::write(dir.join("started"), "").unwrap();
        let give_up = Instant::now() + Duration::from_secs(20);
        while !dir.join("go").exists() && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::process::exit(7);
    }

    /// Windows only: on Unix `forge run` becomes the program, which would end
    /// this test process (`tests/run.rs` has the Unix tests).
    #[cfg(windows)]
    #[test]
    fn forge_run_leaves_ctrl_c_to_the_program_and_keeps_its_exit_code() {
        use std::time::{Duration, Instant};
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let mut project = host_project(&root, &log);
        let interrupt = Interrupt::new();
        project.interrupt = interrupt.clone();
        let target = project.targets.iter().find(|t| t.name == "app").unwrap();
        let program = project.root.join(project.target_output_path(target));
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let dir = program.parent().unwrap().to_path_buf();
        let args = ["--exact", "cli::tests::helper_program_of_forge_run"].map(String::from);
        let command = CommandLog::start(&project, Stream::Stderr, false);
        let presser = {
            let interrupt = interrupt.clone();
            std::thread::spawn(move || {
                let give_up = Instant::now() + Duration::from_secs(20);
                while !dir.join("started").exists() && Instant::now() < give_up {
                    std::thread::sleep(Duration::from_millis(5));
                }
                // what the handler does for a Ctrl-C
                let press = interrupt.press();
                fs::write(dir.join("go"), "").unwrap();
                press
            })
        };

        let code = run_built(&project, "app", &args, Ok(()), &command).unwrap();

        assert_eq!(presser.join().unwrap(), interrupt::Press::PassedThrough);
        // the flag set while the program ran stops nothing
        assert!(interrupt.is_set());
        assert_eq!(code, 7);
        // the guard went with the program
        assert_ne!(interrupt.press(), interrupt::Press::PassedThrough);
    }

    #[test]
    fn forge_run_creates_no_program_after_a_ctrl_c_it_passed_through() {
        let (_t, root) = project_dir();
        let mut project = host_project(&root, &no_log());
        project.interrupt = Interrupt::new();
        // as on Windows, where the guard is taken before the program exists
        let _passing = project.interrupt.pass_through();
        project.interrupt.press();
        // nothing is built, so a try to start it would be another error
        let e = run_bin(&project, "app", &[]).unwrap_err();
        assert!(e.is::<NotRun>(), "{e}");
    }

    #[test]
    fn an_interrupt_wins_the_exit_code() {
        let interrupt = Interrupt::new();
        assert_eq!(failure_code(&interrupt), 1);
        interrupt.set();
        assert_eq!(failure_code(&interrupt), 130);
        for (signal, code) in [(15, 143), (1, 129)] {
            let interrupt = Interrupt::new();
            interrupt.receive(signal);
            assert_eq!(failure_code(&interrupt), code);
        }
    }

    #[test]
    fn a_failure_before_the_interrupt_is_reported_as_one() {
        let (_t, root) = project_dir();
        let log = Arc::new(RunLog::pending());
        let project = loaded_with(&root, &log);
        let command = CommandLog::start(&project, Stream::Stderr, false);
        let error = BuildError::Interrupted {
            kept: 2,
            not_run: 1,
            failed: 1,
        };
        let e = command.finish::<()>(Err(Box::new(error))).unwrap_err();

        let log = only_run(&root, "debug").join("build.log");
        assert_eq!(
            error_report(e.as_ref()),
            [
                "error: 1 task(s) failed; build interrupted: kept 2 finished task(s)".to_string(),
                format!("note: full output in {}", path_arg(&log))
            ]
        );
        let lines = lines_of(&log);
        assert!(
            lines
                .last()
                .unwrap()
                .ends_with("s, interrupted, FAILED: 1 task(s) failed)"),
            "{lines:?}"
        );
    }

    #[test]
    fn only_build_and_test_take_the_hidden_flag_that_watches_stdin() {
        for (command, takes) in [
            ("build", true),
            ("test", true),
            ("run", false),
            ("install", false),
        ] {
            let flagged = Cli::try_parse_from(["forge", command, "--interrupt-on-stdin-close"]);
            let watched = flagged.is_ok_and(|a| watches_stdin(a.command.as_ref()));
            assert_eq!(watched, takes, "{command}");
            assert!(!watches_stdin(cli(&[command]).command.as_ref()));
            let help = Cli::try_parse_from(["forge", command, "--help"]).err();
            let help = help.expect("help").to_string();
            assert!(!help.contains("stdin"), "{help}");
        }
    }

    #[test]
    fn only_the_commands_that_build_handle_ctrl_c() {
        for (args, want) in [
            (&["build"][..], true),
            (&["run"], true),
            (&["test"], true),
            (&["install"], true),
            (&["graph"], false),
            (&["explain"], false),
            (&["compdb"], false),
            (&["clean"], false),
            (&["init"], false),
            (&["update"], false),
            (&[], false),
        ] {
            assert_eq!(
                stops_on_interrupt(cli(args).command.as_ref()),
                want,
                "{args:?}"
            );
        }
    }
}
