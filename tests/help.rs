//! `forge --help`, `forge --list` and what each command says of itself,
//! through both names of the program. Nothing here needs a manifest.

use std::process::{Command, Output};

const PROGRAMS: [&str; 2] = [
    env!("CARGO_BIN_EXE_forge"),
    env!("CARGO_BIN_EXE_forge-build"),
];

const CLOSING: &str = "See all commands with `forge --list`.";

/// The program, run where no manifest can be found: `.git` ends the search.
fn run(program: &str, args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    Command::new(program)
        .current_dir(dir.path())
        .args(args)
        .output()
        .unwrap()
}

/// What a run that succeeds and says nothing on stderr prints.
fn stdout_of(program: &str, args: &[&str]) -> String {
    let out = run(program, args);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{args:?}: {stderr}");
    assert_eq!(stderr, "", "{args:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// The first word of each line: in a list of commands, their names.
fn names(lines: &str) -> Vec<&str> {
    lines
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect()
}

/// The part of the root help that lists the commands.
fn commands_of(help: &str) -> &str {
    let start = help.split_once("Commands:\n").expect("Commands:").1;
    start.split_once("\n\n").expect("a blank line").0
}

const VISIBLE: [&str; 10] = [
    "build", "run", "test", "install", "init", "clean", "explain", "update", "graph", "compdb",
];

#[test]
fn help_hides_metadata_and_list_shows_it() {
    for program in PROGRAMS {
        for flag in ["--help", "-h"] {
            let help = stdout_of(program, &[flag]);
            let visible = [&VISIBLE[..], &["help"]].concat();
            assert_eq!(names(commands_of(&help)), visible, "{help}");
            assert!(!help.contains("metadata"), "{help}");
            assert!(help.trim_end().ends_with(CLOSING), "{help}");
            assert!(help.contains("A project.toml"), "-m: {help}");
        }

        let list = stdout_of(program, &["--list"]);
        let all = [&VISIBLE[..], &["metadata", "help"]].concat();
        assert_eq!(names(&list), all, "{list}");
        // each line is a name and its description, in one column
        let column = "metadata  ".len();
        for line in list.lines() {
            let (name, about) = line.split_at(column);
            assert!(name.ends_with("  "), "{line:?}");
            assert!(about.starts_with(char::is_uppercase), "{line:?}");
        }
        assert!(
            list.contains("\nmetadata  Print the project as one line of JSON, for editors\n"),
            "{list}"
        );

        // hidden, but it explains itself like any command
        for args in [["metadata", "--help"], ["help", "metadata"]] {
            let help = stdout_of(program, &args);
            assert!(help.contains("one line of JSON"), "{help}");
        }
    }
}

#[test]
fn list_needs_no_manifest() {
    for program in PROGRAMS {
        // there is none to find
        let build = run(program, &["build"]);
        assert_eq!(build.status.code(), Some(1));
        let list = stdout_of(program, &["--list"]);
        assert_eq!(stdout_of(program, &["-m", "nowhere", "--list"]), list);
        // `forge test --list` lists the programs of a project, not commands
        let test = run(program, &["test", "--list"]);
        assert_eq!(test.status.code(), Some(1));
        assert_eq!(String::from_utf8_lossy(&test.stdout), "");
    }
}

#[test]
fn the_long_help_keeps_the_details() {
    let cases: &[(&str, &[&str])] = &[
        (
            "build",
            &[
                "Without TARGET: every lib and bin",
                "that target and its dependency closure",
                "Test programs are built only when named",
                "compile_commands.json",
            ],
        ),
        (
            "run",
            &[
                "dependency closure",
                "`forge build <bin>`",
                "Arguments after `--` go to the program",
            ],
        ),
        (
            "test",
            &[
                "a test table (`engine/unit`)",
                "a label",
                "a library (all tests scoped under it)",
                "a program (`engine/unit/pool`)",
                "a path (`./tests`, under the manifest directory)",
                "none picks every program",
                "Arguments after `--` go to every program",
            ],
        ),
        (
            "install",
            &[
                "(default: every one)",
                "in the release profile",
                "public headers",
                "a pkg-config file for each library",
                "Nothing is installed if the build fails",
            ],
        ),
        (
            "init",
            &[
                "the current one by default",
                "for a directory without sources a hello-world program",
                "Needs no existing project.toml",
            ],
        ),
        (
            "clean",
            &["the selected profile", "`--all`", "the whole of build/"],
        ),
        (
            "explain",
            &[
                "lib, bin or dependency name: its merged configuration",
                "where each value came from",
                "With a path: why that file is rebuilt",
                "With nothing: one line per task",
            ],
        ),
        ("update", &["rewrite project.lock"]),
        ("graph", &["dependency closure", "Graphviz"]),
        (
            "compdb",
            &["without building anything", "`forge build` writes it too"],
        ),
        ("metadata", &["for editors", "Fetches and builds nothing"]),
    ];
    for (command, details) in cases {
        let help = stdout_of(PROGRAMS[0], &[command, "--help"]);
        let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for detail in *details {
            assert!(words.contains(detail), "{command}: {detail:?} in\n{help}");
        }
    }
}

#[test]
fn a_wrong_command_is_not_answered_with_a_hidden_one() {
    for program in PROGRAMS {
        let out = run(program, &["metadat"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("unrecognized subcommand 'metadat'"),
            "{stderr}"
        );
        assert!(!stderr.contains("'metadata'"), "{stderr}");
        // nor is there a gap where the tip would be
        assert!(!stderr.contains("\n\n\n"), "{stderr:?}");

        let out = run(program, &["biuld"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("'build'"), "{stderr}");
    }
}
