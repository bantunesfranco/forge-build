//! `forge install`, through the real binary and a real compiler: a shared
//! library, a static library and a bin that uses the shared one are installed
//! into a temporary prefix, and the installed program runs from there.
mod common;

use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Output,
};

use common::{Fixture, real_cxx};
use forge_build::{executor::ProcessExecutor, project::BuildTargetKind};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1.2\"\ncxx = \"17\"\n",
    "[lib.engine]\nkind = \"shared\"\nsources = [\"engine/engine.cpp\"]\n",
    "include.public = [\"engine/include\"]\ndefines.public = [\"ENGINE_LEVEL=3\"]\n",
    "[lib.util]\nsources = [\"util/util.cpp\"]\ninclude.public = [\"util/include\"]\n",
    "[bin.app]\nsources = [\"app.cpp\"]\ndeps = [\"engine\"]\n",
    "[test.unit]\nsources = [\"unit.cpp\"]\ndeps = [\"engine\"]\n",
);

const EXPORT_HEADER: &str = concat!(
    "#pragma once\n",
    "#if defined(ENGINE_SHARED) && defined(_WIN32)\n",
    "#  if defined(ENGINE_BUILDING)\n",
    "#    define ENGINE_API __declspec(dllexport)\n",
    "#  else\n",
    "#    define ENGINE_API __declspec(dllimport)\n",
    "#  endif\n",
    "#elif defined(ENGINE_SHARED)\n",
    "#  define ENGINE_API __attribute__((visibility(\"default\")))\n",
    "#else\n",
    "#  define ENGINE_API\n",
    "#endif\n",
    "ENGINE_API int engine_value();\n",
);

fn fixture() -> Option<Fixture> {
    let cxx = real_cxx()?;
    let f = Fixture::with_toolchain(MANIFEST, &cxx, &cxx);
    f.write("engine/include/engine/engine.hpp", EXPORT_HEADER);
    f.write(
        "engine/engine.cpp",
        "#include <engine/engine.hpp>\nint engine_value() { return ENGINE_LEVEL * 14; }\n",
    );
    f.write("engine/include/engine/notes.txt", "not a header");
    f.write("util/include/util.hpp", "int util_value();\n");
    f.write(
        "util/util.cpp",
        "#include <util.hpp>\nint util_value() { return 1; }\n",
    );
    f.write(
        "app.cpp",
        "#include <cstdio>\n#include <engine/engine.hpp>\n\
         int main() { std::printf(\"value=%d\\n\", engine_value()); }\n",
    );
    f.write("unit.cpp", "int main() { return 0; }\n");
    Some(f)
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Where the files of the project go below a prefix, named the way the build
/// names them on this platform.
struct Layout {
    app: PathBuf,
    shared: PathBuf,
    import: Option<PathBuf>,
    archive: PathBuf,
}

fn layout(f: &Fixture) -> Layout {
    let mut inv = f.invocation();
    inv.profile = Some("release".to_string());
    let project = f.load_with(&inv, &ProcessExecutor).unwrap();
    let name = |kind: BuildTargetKind, target: &str| {
        let t = project
            .targets
            .iter()
            .find(|t| t.name == target && t.kind == kind)
            .unwrap();
        (
            project.target_output_path(t),
            project.import_library_path(t),
        )
    };
    let file = |p: &Path| PathBuf::from(p.file_name().unwrap());
    let (app, _) = name(BuildTargetKind::Binary, "app");
    let (shared, import) = name(BuildTargetKind::SharedLibrary, "engine");
    let (archive, _) = name(BuildTargetKind::StaticLibrary, "util");
    let windows = cfg!(windows);
    Layout {
        app: Path::new("bin").join(file(&app)),
        // Windows loads a DLL from next to the program.
        shared: Path::new(if windows { "bin" } else { "lib" }).join(file(&shared)),
        import: import.map(|i| Path::new("lib").join(file(&i))),
        archive: Path::new("lib").join(file(&archive)),
    }
}

fn prefix_in(dir: &Path) -> PathBuf {
    dir.join("prefix")
}

/// A `.pc` value: a Windows prefix has `/` separators, and a space is escaped.
fn pc_prefix(prefix: &Path) -> String {
    let text = prefix.to_string_lossy().replace('\\', "/");
    text.replace(' ', "\\ ")
}

fn run_installed(prefix: &Path, layout: &Layout) -> String {
    let elsewhere = tempfile::tempdir().unwrap();
    let exe = prefix.join(&layout.app);
    let out = std::process::Command::new(&exe)
        .current_dir(elsewhere.path())
        .output()
        .unwrap_or_else(|e| panic!("cannot run {}: {e}", exe.display()));
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{}: {stdout}{stderr}", exe.display());
    stdout
}

#[test]
fn install_copies_the_build_and_the_installed_program_runs() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let layout = layout(&f);
    let temp = tempfile::tempdir().unwrap();
    let prefix = prefix_in(temp.path());
    let out = f.forge(&["install", "--prefix", prefix.to_str().unwrap()]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");

    // the files, below the prefix
    assert!(prefix.join(&layout.app).is_file(), "{stdout}");
    assert!(prefix.join(&layout.shared).is_file());
    assert!(prefix.join(&layout.archive).is_file());
    if let Some(import) = &layout.import {
        assert!(prefix.join(import).is_file());
    }
    assert!(prefix.join("include/engine/engine.hpp").is_file());
    assert!(prefix.join("include/util.hpp").is_file());
    // only headers; the `.txt` beside them stays
    assert!(!prefix.join("include/engine/notes.txt").exists());
    // a test is not installed
    let installed = fs::read_dir(prefix.join("bin")).unwrap().count();
    assert_eq!(installed, if cfg!(windows) { 2 } else { 1 }, "{stdout}");

    // it ran from the prefix, finding the shared library there
    assert_eq!(run_installed(&prefix, &layout), "value=42\n");

    // the `.pc` of the shared library
    let pc = fs::read_to_string(prefix.join("lib/pkgconfig/engine.pc")).unwrap();
    assert!(pc.contains("-DENGINE_SHARED"), "{pc}");
    assert!(pc.contains("-DENGINE_LEVEL=3"), "{pc}");
    assert!(
        pc.contains(&format!("prefix={}\n", pc_prefix(&prefix))),
        "{pc}"
    );
    assert!(prefix.join("lib/pkgconfig/util.pc").is_file());

    // what was said: stdout lists the files, relative to the prefix
    let lines: Vec<&str> = stdout.lines().collect();
    let installing = |rel: &Path| {
        let rel: Vec<_> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        format!("Installing {}", rel.join("/"))
    };
    assert!(
        lines.contains(&installing(&layout.app).as_str()),
        "{stdout}"
    );
    assert!(
        lines.contains(&"Installing include/engine/engine.hpp"),
        "{stdout}"
    );
    assert!(
        lines.contains(&"Installing lib/pkgconfig/engine.pc"),
        "{stdout}"
    );
    assert_eq!(
        lines.last().copied(),
        Some(format!("Installed to {}", prefix.display()).as_str()),
        "{stdout}"
    );
    // the build is release, and its progress is on stderr
    assert!(f.root.join("build/release").is_dir());
    assert!(!f.root.join("build/debug").exists());
    assert!(stderr.contains("Linking"), "{stderr}");
    assert!(!stdout.contains("Linking"), "{stdout}");
}

#[test]
fn install_of_a_selection_installs_that_and_what_it_needs() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let layout = layout(&f);
    let temp = tempfile::tempdir().unwrap();
    let prefix = prefix_in(temp.path());
    let out = f.forge(&["install", "app", "--prefix", prefix.to_str().unwrap()]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    // the bin and the shared library it loads, not the other library
    assert_eq!(run_installed(&prefix, &layout), "value=42\n");
    assert!(prefix.join(&layout.shared).is_file());
    assert!(!prefix.join(&layout.archive).exists());
    assert!(!prefix.join("include/util.hpp").exists());
}

#[test]
fn install_into_a_destdir_still_names_the_prefix() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let layout = layout(&f);
    let temp = tempfile::tempdir().unwrap();
    let prefix = prefix_in(temp.path());
    let destdir = temp.path().join("stage");
    let out = f.forge(&[
        "install",
        "--prefix",
        prefix.to_str().unwrap(),
        "--destdir",
        destdir.to_str().unwrap(),
    ]);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    // below the destdir: the prefix without its root (and drive)
    let mut root = destdir.clone();
    root.extend(prefix.components().filter_map(|c| match c {
        Component::Normal(part) => Some(part.to_owned()),
        _ => None,
    }));
    assert!(root.join(&layout.app).is_file(), "{stdout}");
    assert!(root.join(&layout.shared).is_file());
    assert!(root.join("include/engine/engine.hpp").is_file());
    // nothing at the prefix itself
    assert!(!prefix.exists());
    // the `.pc` names the prefix, not the destdir
    let pc = fs::read_to_string(root.join("lib/pkgconfig/engine.pc")).unwrap();
    assert!(
        pc.contains(&format!("prefix={}\n", pc_prefix(&prefix))),
        "{pc}"
    );
    assert!(
        stdout
            .lines()
            .last()
            .unwrap()
            .ends_with(&format!("(prefix {})", prefix.display())),
        "{stdout}"
    );
}

#[test]
fn a_failed_build_installs_nothing() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    f.write("app.cpp", "int main() { this is not c++ }\n");
    let temp = tempfile::tempdir().unwrap();
    let prefix = prefix_in(temp.path());
    let out = f.forge(&["install", "--prefix", prefix.to_str().unwrap()]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("error:"), "{stderr}");
    assert!(!prefix.exists(), "{stdout}");
    assert!(!stdout.contains("Installing"), "{stdout}");
}

#[test]
fn naming_a_test_is_an_error_before_anything_is_built() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let prefix = prefix_in(temp.path());
    let out = f.forge(&["install", "unit", "--prefix", prefix.to_str().unwrap()]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(
        stderr.contains("`unit` is a test") && stderr.contains("not installed"),
        "{stderr}"
    );
    assert!(!f.root.join("build").exists(), "{stderr}");
    assert!(!prefix.exists());
}

#[test]
fn a_relative_prefix_is_an_error_before_anything_is_built() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let out = f.forge(&["install", "--prefix", "somewhere/else"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("not an absolute path"), "{stderr}");
    assert!(!f.root.join("build").exists());
}

#[test]
fn installing_again_overwrites() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let layout = layout(&f);
    let temp = tempfile::tempdir().unwrap();
    let prefix = prefix_in(temp.path());
    let args = ["install", "--prefix", prefix.to_str().unwrap()];
    assert!(f.forge(&args).status.success());
    f.write(
        "engine/engine.cpp",
        "#include <engine/engine.hpp>\nint engine_value() { return 7; }\n",
    );
    let out = f.forge(&args);
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert_eq!(run_installed(&prefix, &layout), "value=7\n");
}
