//! The run log as the user meets it, through the real binary and a real
//! compiler: where it is, what the last line of an error is, and what
//! `--verbose` adds. (The log's contents are tested without a compiler in
//! `build_log.rs`, `test_runner.rs` and the unit tests of `cli.rs`.)
mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use common::{Fixture, real_cxx};
use forge_build::executor::path_arg;

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\ncxx = \"17\"\n",
    "[lib.util]\nsources = [\"util.cpp\"]\n",
    "[bin.app]\nsources = [\"app.cpp\"]\ndeps = [\"util\"]\n",
    "[test.smoke]\nsources = [\"smoke.cpp\"]\n",
);

const SMOKE: &str = concat!(
    "#include <cstdio>\n#include <cstring>\n",
    "int main(int argc, char** argv) {\n",
    "  std::puts(\"smoke says hello\");\n",
    "  return argc > 1 && std::strcmp(argv[1], \"--fail\") == 0 ? 3 : 0;\n",
    "}\n",
);

fn fixture() -> Option<Fixture> {
    let cxx = real_cxx()?;
    let f = Fixture::with_toolchain(MANIFEST, &cxx, &cxx);
    f.write("util.cpp", "int util() { return 7; }\n");
    f.write(
        "app.cpp",
        "#include <cstdio>\nint util();\nint main() { std::puts(\"app says hello\"); return util() - 7; }\n",
    );
    f.write("smoke.cpp", SMOKE);
    Some(f)
}

macro_rules! fixture_or_skip {
    () => {
        match fixture() {
            Some(f) => f,
            None => {
                eprintln!("skipped: no C++ compiler");
                return;
            }
        }
    };
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    )
}

/// The one run directory of the debug profile.
fn run_dir(f: &Fixture) -> PathBuf {
    let logs = f.root.join("build").join("debug").join("logs");
    let runs: Vec<PathBuf> = fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    runs.into_iter().next().unwrap()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap().replace("\r\n", "\n")
}

#[test]
fn a_failed_build_ends_with_a_note_that_names_its_log() {
    let f = fixture_or_skip!();
    f.write("util.cpp", "int util() { return ; syntax error\n");
    let out = f.forge(&["build"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");

    let log = run_dir(&f).join("build.log");
    let last = stderr.lines().last().unwrap();
    assert_eq!(last, format!("note: full output in {}", path_arg(&log)));
    // The note comes after the error line, which is as it always was.
    assert!(stderr.contains("error: 1 task(s) failed"), "{stderr}");
    // And the file has what the compiler said and how the build ended.
    let text = read(&log);
    assert!(text.contains("util.cpp"), "{text}");
    assert!(text.contains("FAILED (exit "), "{text}");
    assert!(
        text.trim_end()
            .lines()
            .last()
            .unwrap()
            .contains("FAILED: 1 task(s) failed"),
        "{text}"
    );
}

#[test]
fn a_failed_build_without_a_writable_log_has_no_note() {
    let f = fixture_or_skip!();
    f.write("util.cpp", "int util() { return ; syntax error\n");
    // A file where the log directory should be.
    fs::create_dir_all(f.root.join("build").join("debug")).unwrap();
    fs::write(f.root.join("build").join("debug").join("logs"), "x").unwrap();
    let out = f.forge(&["build"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("cannot write build logs"), "{stderr}");
    // The compiler may print notes of its own; forge's pointer is not there.
    assert!(!stderr.contains("note: full output in"), "{stderr}");
    assert_eq!(stderr.lines().last().unwrap(), "error: 1 task(s) failed");
}

#[test]
fn verbose_says_where_the_logs_are_and_a_quiet_build_does_not() {
    let f = fixture_or_skip!();
    let out = f.forge(&["build"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains("Logs:") && !stderr.contains("Logs:"));
    assert!(stderr.is_empty(), "nothing extra on success: {stderr}");

    f.write("util.cpp", "int util() { return 7; } // changed\n");
    let out = f.forge(&["build", "-v"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    let last = stdout.lines().last().unwrap();
    let dir = last.strip_prefix("Logs: ").expect(&stdout);
    assert!(Path::new(dir).join("build.log").is_file(), "{dir}");
    assert!(read(&Path::new(dir).join("build.log")).contains("== Compiling "));
}

#[test]
fn run_logs_the_build_but_not_the_program() {
    let f = fixture_or_skip!();
    let out = f.forge(&["run", "app", "-v"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("app says hello"), "{stdout}");
    assert!(stderr.contains("Logs: "), "{stderr}");

    let build = read(&run_dir(&f).join("build.log"));
    assert!(build.contains("== Linking "), "{build}");
    assert!(!build.contains("app says hello"), "{build}");
}

#[test]
fn test_log_keeps_the_output_of_passing_programs() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(
        !stdout.contains("smoke says hello"),
        "hidden on the terminal"
    );
    // The compiler may print notes of its own; forge's pointer is not there.
    assert!(!stderr.contains("note: full output in"), "{stderr}");

    let dir = run_dir(&f);
    let log = read(&dir.join("test.log"));
    assert!(log.contains("PASS smoke ("), "{log}");
    assert!(log.contains("smoke says hello"), "{log}");
    assert!(log.contains("1 passed, 0 failed"), "{log}");
    assert!(read(&dir.join("timings.tsv")).contains("\ttest\tsmoke\tok"));
    let build = read(&dir.join("build.log"));
    assert!(build.lines().last().unwrap().ends_with("s, ok)"), "{build}");
}

#[test]
fn failing_programs_end_with_a_note_that_names_test_log() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "--", "--fail"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.contains("FAIL smoke (exit 3)"), "{stdout}");

    let dir = run_dir(&f);
    let last = stderr.lines().last().unwrap();
    assert_eq!(
        last,
        format!("note: full output in {}", path_arg(&dir.join("test.log")))
    );
    let build = read(&dir.join("build.log"));
    assert!(
        build
            .lines()
            .last()
            .unwrap()
            .ends_with("FAILED: 1 test program(s) failed)"),
        "{build}"
    );
}

#[test]
fn test_list_makes_no_run_directory() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "--list"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("smoke"), "{stdout}");
    assert!(!f.root.join("build").join("debug").join("logs").exists());
}
