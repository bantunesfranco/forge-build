//! `forge test`, through the real binary with a real compiler: selection,
//! `--list`, building only what is selected, the report and the exit code.
mod common;

use std::process::Output;

use common::{Fixture, real_cxx};
use serde_json::{Value, json};

const MANIFEST: &str = r#"[workspace]
name = "t"
version = "1"
cxx = "17"

[lib.engine]
sources = ["engine/engine.cpp"]

[lib.engine.test.unit]
sources = ["engine/tests/unit.cpp"]
labels = ["unit"]

[lib.engine.test.slow]
sources = ["engine/tests/slow.cpp"]
labels = ["slow"]

[test.smoke]
sources = ["tests/smoke.cpp"]
labels = ["smoke"]
"#;

/// A function that is not declared in any header: only a test scoped under
/// the library gets at it.
const ENGINE: &str = "int engine_value() { return 42; }\n";

const UNIT: &str = concat!(
    "#include <cstdio>\n",
    "int engine_value();\n",
    "int main() {\n",
    "  std::puts(\"unit ran\");\n",
    "  return engine_value() == 42 ? 0 : 1;\n",
    "}\n",
);

const SLOW: &str = "#include <cstdio>\nint main() { std::puts(\"slow ran\"); }\n";

/// Prints its arguments; exits 3 when one of them is `--fail`.
const SMOKE: &str = concat!(
    "#include <cstdio>\n",
    "#include <cstring>\n",
    "int main(int argc, char** argv) {\n",
    "  std::printf(\"smoke args:\");\n",
    "  int code = 0;\n",
    "  for (int i = 1; i < argc; i++) {\n",
    "    std::printf(\" %s\", argv[i]);\n",
    "    if (std::strcmp(argv[i], \"--fail\") == 0) code = 3;\n",
    "  }\n",
    "  std::printf(\"\\n\");\n",
    "  return code;\n",
    "}\n",
);

fn fixture() -> Option<Fixture> {
    let cxx = real_cxx()?;
    let f = Fixture::with_toolchain(MANIFEST, &cxx, &cxx);
    f.write("engine/engine.cpp", ENGINE);
    f.write("engine/tests/unit.cpp", UNIT);
    f.write("engine/tests/slow.cpp", SLOW);
    f.write("tests/smoke.cpp", SMOKE);
    Some(f)
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    )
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

#[test]
fn forge_test_builds_and_runs_every_program() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    for name in ["engine/unit", "engine/slow", "smoke"] {
        assert!(stdout.contains(&format!("PASS {name} (")), "{stdout}");
    }
    assert!(stdout.contains("3 passed, 0 failed"), "{stdout}");
    // the build progress is on stderr, the report alone on stdout
    assert!(stderr.contains("Compiling"), "{stderr}");
    assert!(!stdout.contains("Compiling"), "{stdout}");
    // a passing program's output is hidden
    assert!(!stdout.contains("unit ran"), "{stdout}");
}

#[test]
fn a_failing_program_fails_the_command_and_shows_its_output() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "--", "--fail"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.contains("FAIL smoke (exit 3)"), "{stdout}");
    assert!(stdout.contains("smoke args: --fail"), "{stdout}");
    assert!(stdout.contains("2 passed, 1 failed"), "{stdout}");
}

#[test]
fn arguments_after_two_dashes_reach_the_programs() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "smoke", "-v", "--", "a", "b c"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("smoke args: a b c"), "{stdout}");
}

#[test]
fn a_library_word_and_a_label_select_programs_and_only_those_are_built() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "engine", "-l", "unit", "-v"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("PASS engine/unit ("), "{stdout}");
    assert!(stdout.contains("unit ran"), "{stdout}");
    assert!(stdout.contains("1 passed, 0 failed"), "{stdout}");
    assert!(
        !stdout.contains("engine/slow") && !stdout.contains("smoke"),
        "{stdout}"
    );
    // the others were not built
    let tests = f.root.join("build/debug/test");
    assert!(tests.join(common::exe("engine/unit")).exists());
    assert!(!tests.join(common::exe("engine/slow")).exists());
    assert!(!tests.join(common::exe("smoke")).exists());
}

#[test]
fn skip_leaves_programs_out() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "--skip", "slow", "--skip", "./tests"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("PASS engine/unit ("), "{stdout}");
    assert!(
        !stdout.contains("engine/slow") && !stdout.contains("smoke"),
        "{stdout}"
    );
    assert!(stdout.contains("1 passed, 0 failed"), "{stdout}");
}

#[test]
fn list_prints_the_selection_and_builds_nothing() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "--list"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(0), "{stdout}{stderr}");
    // tables in the order the manifest's table keys sort
    assert_eq!(
        stdout,
        concat!(
            "engine/slow  table=engine/slow  lib=engine  labels=slow  files=engine/tests/slow.cpp\n",
            "engine/unit  table=engine/unit  lib=engine  labels=unit  files=engine/tests/unit.cpp\n",
            "smoke  table=smoke  labels=smoke  files=tests/smoke.cpp\n",
        )
    );
    assert!(!f.root.join("build").exists(), "--list must not build");

    // the selection applies, and so do its errors
    let out = f.forge(&["test", "--list", "smoke"]);
    let (stdout, _) = text(&out);
    assert_eq!(
        stdout,
        "smoke  table=smoke  labels=smoke  files=tests/smoke.cpp\n"
    );
    let out = f.forge(&["test", "--list", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!f.root.join("build").exists());
}

#[test]
fn a_selection_error_exits_1_before_building() {
    let f = fixture_or_skip!();
    for args in [
        &["test", "nope"][..],
        &["test", "engine:unit"],
        &["test", "-l", "nope"],
        &["test", "--skip", "nope"],
        &["test", "smoke", "-l", "unit"],
    ] {
        let out = f.forge(args);
        let (stdout, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {stdout}{stderr}");
        assert!(stderr.contains("error: "), "{args:?}: {stderr}");
        assert!(stdout.is_empty(), "{args:?}: {stdout}");
        assert!(!f.root.join("build/debug/test").exists(), "{args:?}");
    }
    let (_, stderr) = text(&f.forge(&["test", "nope"]));
    assert!(stderr.contains("no test matches `nope`"), "{stderr}");
    assert!(
        stderr.contains("tables: engine/slow, engine/unit, smoke"),
        "{stderr}"
    );
    assert!(stderr.contains("libraries with tests: engine"), "{stderr}");
}

#[test]
fn a_failed_build_exits_1_and_runs_nothing() {
    let f = fixture_or_skip!();
    f.write("engine/tests/unit.cpp", "this is not C++\n");
    let out = f.forge(&["test"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        !stdout.contains("PASS") && !stdout.contains("passed"),
        "{stdout}"
    );
    assert!(stderr.contains("error"), "{stderr}");
}

/// The stdout of `--message-format json`, which must hold nothing but events.
fn events(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

#[test]
fn json_puts_only_events_on_stdout() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "smoke", "--message-format", "json", "--", "--fail"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    let all = events(&stdout);
    assert_eq!(all.len(), 3, "{stdout}");
    assert_eq!(all[0], json!({"event": "started", "name": "smoke"}));
    assert_eq!(all[1]["reason"], "exit 3", "{stdout}");
    let output = all[1]["output"].as_str().unwrap();
    assert!(output.starts_with("smoke args: --fail"), "{output}");
    assert_eq!(
        all[2],
        json!({"event": "summary", "passed": 0, "failed": 1, "not_run": 0})
    );
    assert!(stderr.contains("Compiling"), "{stderr}");
}

#[test]
fn json_has_no_events_when_nothing_gets_to_run() {
    let f = fixture_or_skip!();
    let json = ["--message-format", "json"];
    let out = f.forge(&[&["test", "nope"][..], &json].concat());
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("no test matches `nope`"), "{stderr}");

    f.write("engine/tests/unit.cpp", "this is not C++\n");
    let out = f.forge(&[&["test"][..], &json].concat());
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("error"), "{stderr}");
}

#[test]
fn list_cannot_be_json() {
    let f = fixture_or_skip!();
    let out = f.forge(&["test", "--list", "--message-format", "json"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("`--message-format json` cannot be used with `--list`"),
        "{stderr}"
    );
    assert!(!f.root.join("build").exists(), "it must not build");

    // the default format may be named
    let out = f.forge(&["test", "--list", "smoke", "--message-format", "text"]);
    let (stdout, _) = text(&out);
    assert_eq!(
        stdout,
        "smoke  table=smoke  labels=smoke  files=tests/smoke.cpp\n"
    );
}
