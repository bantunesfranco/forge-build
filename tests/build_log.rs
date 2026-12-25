//! What the build loop writes to the run log: `build.log` entries, cutoff
//! lines, `timings.tsv` rows. The build runs against a fake toolchain.
mod common;

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use common::{Fixture, VersionStub};
use forge_build::{
    build::{BuildOptions, build, build_logged, command_for},
    executor::{CommandSpec, Executor, Outcome},
    graph::{Graph, TaskKind},
    interrupt::Interrupt,
    run_log::{RunHeader, RunLog},
};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n",
    "[lib.util]\nsources = [\"util.c\"]\n",
    "[bin.app]\nsources = [\"main.c\"]\ndeps = [\"util\"]\n",
);

const UTIL: &str = "int util(void) { return 1; }\n";
const UTIL_COMMENT: &str = "int util(void) { return 1; } // a comment\n";

/// How the fake treats the next compile of a source.
#[derive(Clone)]
enum Compile {
    /// Succeeds, printing this to stdout and this to stderr.
    Ok(&'static str, &'static str),
    Exit(i32, &'static str),
    Killed,
    CannotRun(&'static str),
}

/// Runs no process. A compile writes `object of <source>`; the archiver and
/// the linker write the concatenation of their inputs.
struct Fake {
    compiles: Mutex<Vec<(String, Compile)>>,
}

impl Fake {
    fn new() -> Self {
        Fake {
            compiles: Mutex::new(Vec::new()),
        }
    }

    /// Sets what compiling `source` does from now on.
    fn compile(&self, source: &str, how: Compile) {
        let mut v = self.compiles.lock().unwrap();
        v.retain(|(s, _)| s != source);
        v.push((source.to_string(), how));
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let i = args.iter().position(|a| a == flag).unwrap();
    &args[i + 1]
}

fn done(stdout: &str, stderr: &str) -> io::Result<Outcome> {
    Ok(Outcome {
        signal: None,
        code: Some(0),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    })
}

impl Executor for Fake {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let args = &spec.args;
        if args.iter().any(|a| a == "--version") {
            return done("clang version 17.0.0\n", "");
        }
        let (out, bytes, stdout, stderr) = if args[0] == "crs" {
            let inputs = &args[2..];
            (args[1].clone(), concat(&spec.cwd, inputs), "", "")
        } else if args.iter().any(|a| a == "-c") {
            let source = arg_after(args, "-c");
            let how = {
                let v = self.compiles.lock().unwrap();
                v.iter()
                    .find(|(s, _)| s == source)
                    .map_or(Compile::Ok("", ""), |(_, h)| h.clone())
            };
            let (stdout, stderr) = match how {
                Compile::Ok(o, e) => (o, e),
                Compile::Exit(code, err) => {
                    return Ok(Outcome {
                        signal: None,
                        code: Some(code),
                        stdout: String::new(),
                        stderr: err.to_string(),
                    });
                }
                Compile::Killed => {
                    return Ok(Outcome {
                        signal: None,
                        code: None,
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                Compile::CannotRun(why) => return Err(io::Error::other(why)),
            };
            let out = arg_after(args, "-o");
            fs::write(
                spec.cwd.join(arg_after(args, "-MF")),
                format!("{out}: {source}\n"),
            )
            .unwrap();
            (
                out.to_string(),
                format!("object of {source}").into_bytes(),
                stdout,
                stderr,
            )
        } else {
            let inputs: Vec<String> = args
                .iter()
                .take_while(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            (
                arg_after(args, "-o").to_string(),
                concat(&spec.cwd, &inputs),
                "",
                "",
            )
        };
        fs::write(spec.cwd.join(out), bytes).unwrap();
        done(stdout, stderr)
    }
}

fn concat(cwd: &Path, inputs: &[String]) -> Vec<u8> {
    inputs
        .iter()
        .flat_map(|i| fs::read(cwd.join(i)).unwrap())
        .collect()
}

struct Setup {
    f: Fixture,
    exec: Fake,
    logs: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let f = Fixture::new(MANIFEST);
        f.write("util.c", UTIL);
        f.write("main.c", "int main(void) { return 0; }\n");
        Setup {
            f,
            exec: Fake::new(),
            logs: tempfile::tempdir().unwrap(),
        }
    }

    fn project(&self) -> forge_build::project::Project {
        self.f
            .load_with(&self.f.invocation(), &VersionStub)
            .unwrap()
    }

    /// Builds with a new run log. Returns the result and the run directory.
    fn build(&self) -> (Result<(), forge_build::build::BuildError>, PathBuf) {
        let project = self.project();
        let graph = Graph::from_project(&project).unwrap();
        let log = RunLog::start(
            self.logs.path(),
            RunHeader::new("forge build", "debug", "x86_64-linux"),
        );
        let opts = BuildOptions {
            jobs: 1,
            ..BuildOptions::default()
        };
        let result = build_logged(&project, &graph, &self.exec, opts, &log, &Interrupt::new());
        (result, log.dir().unwrap().to_path_buf())
    }

    /// The project-relative primary output of the one task of `kind`.
    fn output_of(&self, kind: TaskKind) -> PathBuf {
        let project = self.project();
        let graph = Graph::from_project(&project).unwrap();
        graph.tasks.iter().find(|t| t.kind == kind).unwrap().outputs[0].clone()
    }

    /// The `$` line a task's entry must have.
    fn command_of(&self, kind: TaskKind) -> String {
        let project = self.project();
        let graph = Graph::from_project(&project).unwrap();
        let task = graph.tasks.iter().find(|t| t.kind == kind).unwrap();
        command_for(task, &project).display()
    }
}

fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name))
        .unwrap()
        .replace("\r\n", "\n")
}

/// The timing rows, without the header, split into fields.
fn rows(dir: &Path) -> Vec<Vec<String>> {
    read(dir, "timings.tsv")
        .lines()
        .skip(1)
        .map(|l| l.split('\t').map(String::from).collect())
        .collect()
}

/// The entry that starts with `head`, up to the next entry.
fn entry<'a>(text: &'a str, head: &str) -> &'a str {
    let at = text
        .find(head)
        .unwrap_or_else(|| panic!("no {head:?} in {text}"));
    let rest = &text[at..];
    let end = rest[2..].find("\n== ").map_or(rest.len(), |i| i + 3);
    &rest[..end]
}

/// `0.12` from `(0.12s, ok)`: two decimals, then `s`.
fn seconds_of(header: &str) -> String {
    let open = header.rfind(" (").unwrap() + 2;
    let end = header[open..].find("s, ").unwrap();
    header[open..open + end].to_string()
}

#[test]
fn a_finished_task_has_an_entry_with_its_command_and_output() {
    let s = Setup::new();
    s.exec.compile(
        "util.c",
        Compile::Ok("note on stdout\n", "warning on stderr\n"),
    );
    let (result, dir) = s.build();
    result.unwrap();
    let text = read(&dir, "build.log");

    // The compile of util.c, not of main.c, is the one that printed.
    let util_compile = text
        .split("\n== ")
        .find(|e| e.contains("warning on stderr"))
        .unwrap();
    let header = util_compile.lines().next().unwrap();
    assert!(header.starts_with("Compiling "), "{header}");
    assert!(header.ends_with(", ok)"), "{header}");
    let secs = seconds_of(header);
    assert_eq!(secs.split('.').nth(1).unwrap().len(), 2, "{header}");
    assert!(secs.parse::<f64>().is_ok(), "{header}");
    let lines: Vec<&str> = util_compile.lines().collect();
    assert!(lines[1].starts_with("$ "), "{util_compile}");
    assert!(lines[1].contains("util.c"), "{util_compile}");
    assert_eq!(lines[2], "note on stdout", "stdout comes first");
    assert_eq!(lines[3], "warning on stderr");

    // The `$` line is the command, as `--verbose` prints it.
    let link = entry(&text, "== Linking ");
    let link_out = s.output_of(TaskKind::Link);
    assert!(
        link.starts_with(&format!("== Linking {} (", link_out.display())),
        "{link}"
    );
    assert!(link.contains(&format!("\n$ {}\n", s.command_of(TaskKind::Link))));
    assert_eq!(
        link.lines().count(),
        2,
        "no output, no output lines: {link}"
    );

    let archive = entry(&text, "== Archiving ");
    assert!(archive.contains(&format!("\n$ {}\n", s.command_of(TaskKind::Archive))));
}

#[test]
fn every_kind_has_its_word_and_a_timings_row() {
    let s = Setup::new();
    let (result, dir) = s.build();
    result.unwrap();
    let text = read(&dir, "build.log");
    for word in ["Compiling", "Archiving", "Linking"] {
        assert!(text.contains(&format!("\n== {word} ")), "{word}: {text}");
    }
    let rows = rows(&dir);
    assert_eq!(rows.len(), 4, "{rows:?}");
    let kinds: Vec<&str> = rows.iter().map(|r| r[2].as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "compile").count(), 2);
    assert!(kinds.contains(&"archive") && kinds.contains(&"link"));
    for row in &rows {
        assert_eq!(row.len(), 5);
        assert_eq!(row[4], "ok");
        assert!(row[0].parse::<u64>().is_ok() && row[1].parse::<u64>().is_ok());
    }
    let link_out = s.output_of(TaskKind::Link);
    assert!(
        rows.iter()
            .any(|r| r[2] == "link" && r[3] == link_out.display().to_string())
    );
}

#[test]
fn a_failed_task_has_its_exit_code_and_its_full_output() {
    let s = Setup::new();
    s.exec
        .compile("main.c", Compile::Exit(3, "main.c:1: error: fake\n"));
    let (result, dir) = s.build();
    assert!(result.is_err());
    let text = read(&dir, "build.log");
    let failed = text
        .split("\n== ")
        .find(|e| e.contains("FAILED"))
        .unwrap_or_else(|| panic!("{text}"));
    let lines: Vec<&str> = failed.lines().collect();
    assert!(lines[0].starts_with("Compiling "), "{failed}");
    assert!(lines[0].ends_with(", FAILED (exit 3))"), "{failed}");
    assert!(lines[1].starts_with("$ "), "{failed}");
    assert_eq!(lines[2], "main.c:1: error: fake");

    let rows = rows(&dir);
    let failed_rows: Vec<_> = rows.iter().filter(|r| r[4] == "failed").collect();
    assert_eq!(failed_rows.len(), 1, "{rows:?}");
    assert_eq!(failed_rows[0][2], "compile");
}

#[test]
fn a_killed_program_and_one_that_cannot_run_are_told_apart() {
    let s = Setup::new();
    s.exec.compile("main.c", Compile::Killed);
    let (_, dir) = s.build();
    assert!(
        read(&dir, "build.log").contains(", FAILED (killed by signal))"),
        "{}",
        read(&dir, "build.log")
    );

    let s = Setup::new();
    s.exec.compile("main.c", Compile::CannotRun("boom"));
    let (_, dir) = s.build();
    let text = read(&dir, "build.log");
    assert!(text.contains(", FAILED (could not run: boom))"), "{text}");
    assert_eq!(rows(&dir).iter().filter(|r| r[4] == "failed").count(), 1);
}

#[test]
fn a_task_that_cannot_start_has_a_failed_entry_with_the_error() {
    let s = Setup::new();
    // A file where the object directory should be.
    let object = s.output_of(TaskKind::Compile);
    let blocked = s.f.root.join(object.parent().unwrap());
    fs::create_dir_all(blocked.parent().unwrap()).unwrap();
    fs::write(&blocked, "in the way").unwrap();

    let (result, dir) = s.build();
    assert!(result.is_err());
    let text = read(&dir, "build.log");
    let failed = text
        .split("\n== ")
        .find(|e| e.contains("FAILED"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(failed.starts_with("Compiling "), "{failed}");
    assert!(failed.contains("FAILED (cannot create "), "{failed}");
    assert_eq!(rows(&dir).iter().filter(|r| r[4] == "failed").count(), 1);
}

#[test]
fn a_skip_by_early_cutoff_is_one_line_and_a_row() {
    let s = Setup::new();
    s.build().0.unwrap();

    // Same object bytes, so the archive and the link are skipped. The fake
    // is given no say: the object is `object of util.c` either way.
    s.f.write("util.c", UTIL_COMMENT);
    let (result, dir) = s.build();
    result.unwrap();
    let text = read(&dir, "build.log");

    let archive = s.output_of(TaskKind::Archive);
    let link = s.output_of(TaskKind::Link);
    for out in [&archive, &link] {
        let line = format!(
            "== Skipped {} (rebuilt inputs are unchanged)\n",
            out.display()
        );
        assert!(text.contains(&line), "{line}in {text}");
    }
    assert!(!text.contains("== Archiving"), "{text}");
    assert!(!text.contains("== Linking"), "{text}");

    let rows = rows(&dir);
    let cutoff: Vec<_> = rows.iter().filter(|r| r[4] == "cutoff").collect();
    assert_eq!(cutoff.len(), 2, "{rows:?}");
    for row in &cutoff {
        assert_eq!(row[1], "0", "a skip takes no time: {row:?}");
    }
    assert!(
        cutoff
            .iter()
            .any(|r| r[2] == "archive" && r[3] == archive.display().to_string())
    );
    assert!(
        cutoff
            .iter()
            .any(|r| r[2] == "link" && r[3] == link.display().to_string())
    );
}

#[test]
fn a_cutoff_line_is_written_without_verbose() {
    let s = Setup::new();
    s.build().0.unwrap();
    s.f.write("util.c", UTIL_COMMENT);
    let project = s.project();
    let graph = Graph::from_project(&project).unwrap();
    let log = RunLog::start(
        s.logs.path(),
        RunHeader::new("forge build", "debug", "x86_64-linux"),
    );
    let opts = BuildOptions {
        jobs: 1,
        verbose: false,
        ..BuildOptions::default()
    };
    build_logged(&project, &graph, &s.exec, opts, &log, &Interrupt::new()).unwrap();
    assert!(read(log.dir().unwrap(), "build.log").contains("== Skipped "));
}

#[test]
fn tasks_that_are_up_to_date_have_no_entry_and_no_row() {
    let s = Setup::new();
    s.build().0.unwrap();
    s.f.write("util.c", UTIL_COMMENT);
    let (result, dir) = s.build();
    result.unwrap();
    let text = read(&dir, "build.log");

    // Only util.c was compiled; main.c's object was up to date.
    let main_object = {
        let project = s.project();
        let graph = Graph::from_project(&project).unwrap();
        graph
            .tasks
            .iter()
            .find(|t| t.kind == TaskKind::Compile && t.inputs[0] == Path::new("main.c"))
            .unwrap()
            .outputs[0]
            .clone()
    };
    let main_object = main_object.display().to_string();
    assert!(!text.contains(&main_object), "{text}");
    assert_eq!(text.matches("== Compiling ").count(), 1, "{text}");
    assert!(
        rows(&dir).iter().all(|r| r[3] != main_object),
        "{:?}",
        rows(&dir)
    );
}

#[test]
fn a_build_with_nothing_to_do_says_so_and_has_no_rows() {
    let s = Setup::new();
    s.build().0.unwrap();
    let (result, dir) = s.build();
    result.unwrap();
    let text = read(&dir, "build.log");
    assert!(text.ends_with("Build is up to date\n"), "{text}");
    assert!(!text.contains("== "), "{text}");
    assert!(rows(&dir).is_empty());
    // The header line is still there.
    assert_eq!(read(&dir, "timings.tsv").lines().count(), 1);
}

#[test]
fn entries_come_in_completion_order_with_several_jobs() {
    let s = Setup::new();
    let project = s.project();
    let graph = Graph::from_project(&project).unwrap();
    let log = RunLog::start(
        s.logs.path(),
        RunHeader::new("forge build", "debug", "x86_64-linux"),
    );
    let opts = BuildOptions {
        jobs: 4,
        ..BuildOptions::default()
    };
    build_logged(&project, &graph, &s.exec, opts, &log, &Interrupt::new()).unwrap();
    let text = read(log.dir().unwrap(), "build.log");
    // Only what the graph orders: the archive needs util.c's object, and the
    // link needs everything. The other compile may finish before or after
    // the archive.
    let archive = text.find("== Archiving").unwrap();
    let link = text.find("== Linking").unwrap();
    let util_object = graph
        .tasks
        .iter()
        .find(|t| t.kind == TaskKind::Compile && t.inputs[0] == Path::new("util.c"))
        .unwrap()
        .outputs[0]
        .display()
        .to_string();
    let util_compile = text.find(&format!("== Compiling {util_object} (")).unwrap();
    assert!(util_compile < archive);
    assert!(text.rfind("== Compiling").unwrap() < link);
    assert!(archive < link);
    assert_eq!(rows(log.dir().unwrap()).len(), 4);
}

#[test]
fn build_without_a_log_writes_no_files_and_still_builds() {
    let s = Setup::new();
    let project = s.project();
    let graph = Graph::from_project(&project).unwrap();
    let opts = BuildOptions {
        jobs: 1,
        ..BuildOptions::default()
    };
    build(&project, &graph, &s.exec, opts).unwrap();
    assert!(!s.f.root.join(project.build_dir()).join("logs").exists());
    // The disabled log is the same thing, spelled out.
    s.f.write("util.c", UTIL_COMMENT);
    build_logged(
        &project,
        &graph,
        &s.exec,
        opts,
        &RunLog::disabled(),
        &Interrupt::new(),
    )
    .unwrap();
}
