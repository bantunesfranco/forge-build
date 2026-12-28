//! `forge metadata`: the project as one line of JSON, for editors. It prepares
//! no dependency and builds nothing. The toolchain is `cl` and the platform
//! Windows: forge knows `cl` by name and never runs it, so every host gives the
//! same answer.
mod common;

use std::{path::Path, process::Output};

use common::Fixture;
use forge_build::executor::path_arg;
use serde_json::{Value, json};

/// Lines 1-4 of a manifest.
const HEAD: &str = "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\n";

fn fixture(rest: &str) -> Fixture {
    let f = Fixture::with_toolchain(&format!("{HEAD}{rest}"), "cl", "cl");
    f.touch("a.c");
    f
}

fn forge(f: &Fixture, args: &[&str]) -> Output {
    f.forge(&[&["--target", "x86_64-windows"], args, &["metadata"]].concat())
}

/// The JSON of a run that exits with `code`. It is one line on stdout, and
/// nothing is said on stderr.
fn json_of(out: &Output, code: i32) -> Value {
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(out.status.code(), Some(code), "{stdout}{stderr}");
    assert_eq!(stderr, "");
    assert!(stdout.ends_with('\n'), "{stdout}");
    assert_eq!(stdout.matches('\n').count(), 1, "{stdout}");
    serde_json::from_str(&stdout).expect("JSON")
}

fn ok(f: &Fixture, args: &[&str]) -> Value {
    json_of(&forge(f, args), 0)
}

/// The one diagnostic of a run that could not load the project.
fn failure(f: &Fixture, args: &[&str]) -> Value {
    let v = json_of(&forge(f, args), 1);
    assert_eq!(v["project"], Value::Null);
    let diagnostics = v["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0]["severity"], "error");
    diagnostics[0].clone()
}

/// `path` as the JSON gives it: absolute, `/`-separated, without `\\?\`.
fn shown(path: &Path) -> String {
    path_arg(path).replace('\\', "/")
}

#[test]
fn examples_testing_gives_its_targets_tests_labels_and_lines() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/testing");
    let root = shown(&example.canonicalize().unwrap());
    let f = fixture("[bin.a]\nsources = [\"a.c\"]\n");
    let v = ok(&f, &["-m", example.to_str().unwrap()]);
    let file = |rel: &str| format!("{root}/{rel}");
    assert_eq!(
        v,
        json!({
            "format": 1,
            "forge": env!("CARGO_PKG_VERSION"),
            "manifest": file("project.toml"),
            "root": root,
            "project": {
                "name": "testing",
                "version": "0.1.0",
                "profile": "debug",
                "profiles": ["debug", "release", "relwithdebinfo"],
                "platform": { "os": "windows", "arch": "x86_64", "compiler": "msvc" },
                "options": [],
                "targets": [
                    { "name": "textkit", "kind": "static", "line": 18 },
                    { "name": "testing", "kind": "bin", "line": 24 },
                ],
                "tests": [
                    {
                        "table": "textkit/unit",
                        "lib": "textkit",
                        "labels": ["unit"],
                        "line": 32,
                        "sources": [file("tests/unit/support/check.cpp")],
                        "programs": [
                            { "name": "textkit/unit/blank", "file": file("tests/unit/blank.cpp") },
                            { "name": "textkit/unit/trim", "file": file("tests/unit/trim.cpp") },
                            { "name": "textkit/unit/words", "file": file("tests/unit/words.cpp") },
                        ],
                    },
                    {
                        "table": "api",
                        "lib": null,
                        "labels": ["integration", "slow"],
                        "line": 40,
                        "sources": [file("tests/api/api_test.cpp")],
                        "programs": [
                            { "name": "api", "file": file("tests/api/api_test.cpp") },
                        ],
                    },
                ],
            },
            "diagnostics": [],
        })
    );
}

/// The project is in a subfolder with a space in its name, named with `-m` by a
/// relative path.
#[test]
fn every_kind_of_target_and_a_test_without_programs() {
    let f = fixture("");
    f.write(
        "sub dir/project.toml",
        &format!(
            "{HEAD}[lib.z]\nsources = [\"a.c\"]\nkind = \"shared\"\n\
             [lib.headers]\ninclude.public = [\"include\"]\n\
             [test.two]\nsources = [\"t/b.c\", \"t/a.c\"]\n"
        ),
    );
    for file in ["a.c", "include/h.h", "t/a.c", "t/b.c"] {
        f.touch(&format!("sub dir/{file}"));
    }
    let v = ok(&f, &["-m", "sub dir/project.toml"]);
    let root = shown(&f.root.join("sub dir"));
    assert_eq!(v["root"], root.as_str());
    assert_eq!(v["manifest"], format!("{root}/project.toml"));
    assert_eq!(
        v["project"]["targets"],
        json!([
            { "name": "z", "kind": "shared", "line": 5 },
            { "name": "headers", "kind": "interface", "line": 8 },
        ])
    );
    assert_eq!(
        v["project"]["tests"][0]["programs"],
        json!([{ "name": "two", "file": format!("{root}/t/a.c") }])
    );
}

#[test]
fn the_built_in_profiles_come_first_and_each_is_listed_once() {
    let f = fixture(concat!(
        "[profile.tiny]\nopt = \"size\"\n",
        "[profile.release]\nlto = false\n",
        "[profile.asan]\nopt = \"none\"\n",
        "[bin.a]\nsources = [\"a.c\"]\n",
    ));
    let v = ok(&f, &["-p", "asan"]);
    assert_eq!(v["project"]["profile"], "asan");
    assert_eq!(
        v["project"]["profiles"],
        json!(["debug", "release", "relwithdebinfo", "asan", "tiny"])
    );
}

#[test]
fn options_of_every_type_with_where_their_value_came_from() {
    let f = fixture(concat!(
        "[option.fast]\ntype = \"bool\"\ndefault = true\n", // 5
        "[option.kind]\ntype = \"enum\"\nvalues = [\"static\", \"shared\"]\n", // 8
        "default = \"static\"\ndoc = \"How to link\"\n",
        "[option.name]\ntype = \"string\"\ndefault = \"x\"\n", // 13
        "[option.depth]\ntype = \"int\"\ndefault = 4\n",       // 16
        "[bin.a]\nsources = [\"a.c\"]\n",
    ));
    let options = |values: [(&str, &str); 4]| {
        let [fast, kind, name, depth] = values;
        json!([
            { "name": "fast", "type": "bool", "values": [], "value": fast.0,
              "default": "true", "source": fast.1, "doc": null, "line": 5 },
            { "name": "kind", "type": "enum", "values": ["static", "shared"], "value": kind.0,
              "default": "static", "source": kind.1, "doc": "How to link", "line": 8 },
            { "name": "name", "type": "string", "values": [], "value": name.0,
              "default": "x", "source": name.1, "doc": null, "line": 13 },
            { "name": "depth", "type": "int", "values": [], "value": depth.0,
              "default": "4", "source": depth.1, "doc": null, "line": 16 },
        ])
    };
    assert_eq!(
        ok(&f, &[])["project"]["options"],
        options([
            ("true", "default"),
            ("static", "default"),
            ("x", "default"),
            ("4", "default"),
        ])
    );
    // `kind` is set to what the manifest gives anyway
    let set = [
        "--opt",
        "fast=false",
        "--opt",
        "kind=static",
        "--opt",
        "depth=-2",
    ];
    assert_eq!(
        ok(&f, &set)["project"]["options"],
        options([
            ("false", "cli"),
            ("static", "cli"),
            ("x", "default"),
            ("-2", "cli"),
        ])
    );
    // `--opt` saved the values
    assert_eq!(
        ok(&f, &[])["project"]["options"],
        options([
            ("false", "cache"),
            ("static", "cache"),
            ("x", "default"),
            ("-2", "cache"),
        ])
    );
}

/// The platform is Windows, whatever the host.
#[test]
fn the_default_of_an_option_is_the_one_for_the_platform_and_null_without_one() {
    let f = fixture(concat!(
        "[option.crt]\ntype = \"string\"\ndefault = \"any\"\ndefault.windows = \"ucrt\"\n",
        "[option.depth]\ntype = \"int\"\ndefault.linux = 8\n",
        "[bin.a]\nsources = [\"a.c\"]\n",
    ));
    let v = ok(&f, &["--opt", "depth=8"]);
    let options = v["project"]["options"].as_array().unwrap();
    let got: Vec<_> = options
        .iter()
        .map(|o| (&o["value"], &o["default"]))
        .collect();
    assert_eq!(
        got,
        [
            (&json!("ucrt"), &json!("ucrt")),
            (&json!("8"), &Value::Null)
        ]
    );
}

#[test]
fn warnings_come_with_the_project_and_their_line_where_they_have_one() {
    let f = fixture("remove.defines = [\"NOPE\"]\n[bin.a]\nsources = [\"a.c\"]\n");
    f.write("build/x86_64-windows/options.toml", "gone = \"1\"\n");
    let v = ok(&f, &[]);
    assert_eq!(v["project"]["name"], "t");
    assert_eq!(
        v["diagnostics"],
        json!([
            {
                "severity": "warning",
                "message": "the option cache (options.toml) has an entry for undeclared \
                            option `gone`; ignoring it",
                "file": null,
                "line": null,
            },
            {
                "severity": "warning",
                "message": "workspace: remove.defines value `NOPE` is not present in any target",
                "file": shown(&f.manifest()),
                "line": 5,
            },
        ])
    );
}

#[test]
fn a_broken_manifest_gives_one_error_with_its_file_and_line() {
    // a value is missing
    let f = fixture("[bin.a]\nsources =\n");
    let e = failure(&f, &[]);
    assert_eq!(e["file"], shown(&f.manifest()));
    assert_eq!(e["line"], 6);
    let message = e["message"].as_str().unwrap();
    assert!(!message.contains("project.toml"), "{message}");

    // well-formed, but not a manifest
    let f = fixture("[bin.a]\nsources = [\"a.c\"]\nx = 1\n");
    let v = json_of(&forge(&f, &[]), 1);
    assert_eq!(v["format"], 1);
    assert_eq!(v["manifest"], shown(&f.manifest()));
    assert_eq!(v["root"], shown(&f.root));
    let e = failure(&f, &[]);
    assert_eq!(e["file"], shown(&f.manifest()));
    assert_eq!(e["line"], 7);
    let message = e["message"].as_str().unwrap();
    assert!(message.starts_with("bin.a: unknown key `x`"), "{message}");
}

#[test]
fn an_error_about_no_place_in_the_manifest_has_no_file_and_line() {
    let no_place = |f: &Fixture, args: &[&str], start: &str| {
        let e = failure(f, args);
        assert_eq!(
            (&e["file"], &e["line"]),
            (&Value::Null, &Value::Null),
            "{e}"
        );
        let message = e["message"].as_str().unwrap();
        assert!(message.starts_with(start), "{message}");
    };
    let f = Fixture::with_toolchain(
        &format!("{HEAD}[bin.a]\nsources = [\"a.c\"]\n"),
        "forge-no-such-compiler",
        "forge-no-such-compiler",
    );
    f.touch("a.c");
    no_place(&f, &[], "compiler: cannot run `forge-no-such-compiler`: ");

    let f = fixture("[bin.a]\nsources = [\"a.c\"]\n");
    no_place(&f, &["--opt", "nope=1"], "--opt: unknown option `nope`");
    assert!(!f.root.join("build").exists(), "nothing was saved");

    f.write("build/x86_64-windows/options.toml", "x =\n");
    no_place(&f, &[], "invalid ");
}

#[test]
fn no_dependency_is_prepared_or_listed() {
    let f = fixture(concat!(
        "[dependency.remote]\ngit = \"https://forge.invalid/nope.git\"\nrev = \"v1\"\n",
        "kind = \"sources\"\nfiles = [\"*.c\"]\n",
        "[dependency.host]\nkind = \"system\"\nfind = \"forge-no-such-package\"\n",
        "[dependency.vendored]\npath = \"vendor\"\nkind = \"sources\"\nfiles = [\"*.c\"]\n",
        "[bin.a]\nsources = [\"a.c\"]\ndeps = [\"remote\", \"host\", \"vendored\"]\n",
    ));
    f.touch("vendor/v.c");
    let v = ok(&f, &[]);
    assert_eq!(v["diagnostics"], json!([]));
    assert_eq!(
        v["project"]["targets"],
        json!([{ "name": "a", "kind": "bin", "line": 17 }])
    );
    assert!(!f.root.join("build").exists(), "nothing fetched or built");
    assert!(!f.root.join("project.lock").exists());
}

#[test]
fn without_a_manifest_it_is_an_ordinary_error() {
    let f = fixture("");
    let out = forge(&f, &["-m", "nowhere"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(out.stdout, b"");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("error: cannot read nowhere"), "{stderr}");
}

#[test]
fn every_mistake_of_a_manifest_is_a_diagnostic() {
    let f = fixture("[bin.a]\nsources = [\"a.c\"]\nx = 1\ndeps = [\"zz\"]\n");
    let v = json_of(&forge(&f, &[]), 1);
    assert_eq!(v["project"], Value::Null);
    let file = shown(&f.manifest());
    let error = |line, message: &str| json!({ "severity": "error", "message": message, "file": file, "line": line });
    assert_eq!(
        v["diagnostics"],
        json!([
            error(7, "bin.a: unknown key `x`"),
            error(
                8,
                "bin.a: unknown dependency `zz` (not a lib or dependency in this manifest)"
            ),
        ])
    );
}
