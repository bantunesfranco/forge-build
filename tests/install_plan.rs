//! `forge install` planning (design, "Layout" and "Libraries and their
//! dependencies"): what is installed and where, from a loaded project. Nothing
//! is built or copied, so no compiler is needed.
mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, VersionStub};
use forge_build::{
    config::vocab::Os,
    configure::model::Invocation,
    install::{InstallDirs, InstallError, InstallPlan, LibraryKind, plan},
    project::Project,
};

const HEAD: &str = "[workspace]\nname = \"t\"\nversion = \"1\"\nc = \"17\"\ncxx = \"17\"\n";

/// A fixture with the manifest, and an empty file for each name in `files`.
fn fixture(rest: &str, files: &[&str]) -> Fixture {
    let f = Fixture::new(&format!("{HEAD}{rest}"));
    for file in files {
        f.touch(file);
    }
    // The directories the `path` dependencies of the tests name.
    for dep in ["glm", "h", "v", "ext"] {
        f.touch(&format!("vendor/{dep}/.keep"));
    }
    f
}

fn load(f: &Fixture, target: &str) -> Project {
    // `forge install` builds `release` unless told otherwise.
    let inv = Invocation {
        profile: Some("release".to_string()),
        target: Some(target.to_string()),
        ..f.invocation()
    };
    // Nothing is fetched, found (`pkg-config`, CMake) or built: planning does
    // not look at what a dependency found, so no tool of the host matters.
    Project::load_unprepared(&f.manifest(), &inv, &VersionStub).unwrap()
}

fn dirs(prefix: &str) -> InstallDirs {
    InstallDirs {
        prefix: PathBuf::from(prefix),
        destdir: None,
    }
}

fn plan_for(
    f: &Fixture,
    target: &str,
    selected: &[&str],
    prefix: &str,
) -> Result<InstallPlan, InstallError> {
    let selected: Vec<String> = selected.iter().map(|s| s.to_string()).collect();
    plan(&load(f, target), &selected, &dirs(prefix))
}

fn ok(f: &Fixture, target: &str, selected: &[&str]) -> InstallPlan {
    plan_for(f, target, selected, "/opt/t").unwrap()
}

fn err(f: &Fixture, target: &str, selected: &[&str]) -> String {
    plan_for(f, target, selected, "/opt/t")
        .expect_err("expected the plan to be rejected")
        .to_string()
}

/// The files below the prefix, `/`-separated, in plan order.
fn relatives(p: &InstallPlan) -> Vec<String> {
    p.files
        .iter()
        .map(|f| f.relative.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// The names of the libraries that get a `.pc`.
fn pc_names(p: &InstallPlan) -> Vec<&str> {
    p.libraries.iter().map(|l| l.name.as_str()).collect()
}

fn lib<'a>(p: &'a InstallPlan, name: &str) -> &'a forge_build::install::InstallLibrary {
    p.libraries
        .iter()
        .find(|l| l.name == name)
        .unwrap_or_else(|| panic!("{name} has no .pc in {:?}", pc_names(p)))
}

fn unit_name(project: &Project, unit: usize) -> &str {
    &project.configured.units[unit].name
}

fn slashed(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

// ------------------------------------------------------------------ layout

const LAYOUT: &str = r#"
[lib.engine]
kind = "shared"
sources = ["engine.cpp"]
include.public = ["engine/include"]

[lib.util]
sources = ["util.cpp"]
include.public = ["util/include"]

[bin.app]
sources = ["main.cpp"]
deps = ["engine", "util"]
"#;

fn layout() -> Fixture {
    fixture(LAYOUT, &["engine.cpp", "util.cpp", "main.cpp"])
}

#[test]
fn linux_layout() {
    let f = layout();
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(
        relatives(&p),
        ["bin/app", "lib/libengine.so", "lib/libutil.a"]
    );
    let by_rel = |rel: &str| {
        p.files
            .iter()
            .find(|f| slashed(&f.relative) == rel)
            .unwrap()
    };
    assert_eq!(slashed(&by_rel("bin/app").dest), "/opt/t/bin/app");
    assert!(by_rel("bin/app").executable);
    assert!(by_rel("lib/libengine.so").executable);
    assert!(!by_rel("lib/libutil.a").executable);
    // The source is the file the build writes, below the project.
    assert_eq!(
        by_rel("lib/libengine.so").source,
        f.root.join("build/x86_64-linux/release/lib/libengine.so")
    );
    assert_eq!(pc_names(&p), ["engine", "util"]);
    assert_eq!(
        slashed(&lib(&p, "engine").pc_path),
        "/opt/t/lib/pkgconfig/engine.pc"
    );
    assert_eq!(
        slashed(&lib(&p, "util").pc_relative),
        "lib/pkgconfig/util.pc"
    );
    assert_eq!(lib(&p, "engine").kind, LibraryKind::Shared);
    assert_eq!(lib(&p, "util").kind, LibraryKind::Static);
    assert_eq!(slashed(&p.prefix), "/opt/t");
}

#[test]
fn the_output_key_names_the_files_and_the_pc() {
    let f = fixture(
        "[lib.engine]\nkind = \"shared\"\nsources = [\"e.cpp\"]\noutput = \"eng\"\n[bin.app]\nsources = [\"m.cpp\"]\noutput = \"the-app\"\ndeps = [\"engine\"]\n",
        &["e.cpp", "m.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(relatives(&p), ["bin/the-app", "lib/libeng.so"]);
    let l = lib(&p, "engine");
    assert_eq!(slashed(&l.pc_relative), "lib/pkgconfig/eng.pc");
    assert_eq!(l.output, "eng");
}

#[test]
fn macos_layout() {
    let f = layout();
    let p = ok(&f, "arm64-macos", &[]);
    assert_eq!(
        relatives(&p),
        ["bin/app", "lib/libengine.dylib", "lib/libutil.a"]
    );
    assert_eq!(
        slashed(&lib(&p, "engine").pc_relative),
        "lib/pkgconfig/engine.pc"
    );
}

#[test]
fn windows_layout_puts_dlls_in_bin_and_import_libraries_in_lib() {
    let f = layout();
    let p = plan_for(&f, "x86_64-windows", &[], "C:\\Program Files\\T").unwrap();
    // Clang without MSVC mode builds `lib<name>.a`: the name is as built.
    assert_eq!(
        relatives(&p),
        [
            "bin/app.exe",
            "bin/engine.dll",
            "lib/engine.lib",
            "lib/libutil.a"
        ]
    );
    let import = &p.files[2];
    assert_eq!(
        import.source,
        f.root.join("build/x86_64-windows/release/lib/engine.lib")
    );
    assert!(!import.executable);
    assert!(p.files[1].executable);
    assert_eq!(
        slashed(&lib(&p, "engine").pc_relative),
        "lib/pkgconfig/engine.pc"
    );
    assert_eq!(p.prefix, PathBuf::from("C:\\Program Files\\T"));
}

#[test]
fn files_follow_the_profile_of_the_loaded_project() {
    let f = layout();
    // The target is pinned: the host's own platform judges prefixes differently.
    let inv = Invocation {
        profile: Some("debug".to_string()),
        target: Some("x86_64-linux".to_string()),
        ..f.invocation()
    };
    let project = Project::load_unprepared(&f.manifest(), &inv, &VersionStub).unwrap();
    let p = plan(&project, &[], &dirs("/opt/t")).unwrap();
    assert_eq!(
        p.files[0].source,
        f.root.join(project.build_dir()).join("bin/app")
    );
}

#[test]
fn destdir_is_joined_below_the_prefix_in_every_file_path() {
    let f = layout();
    let project = load(&f, "x86_64-linux");
    let d = InstallDirs {
        prefix: PathBuf::from("/usr/local"),
        destdir: Some(PathBuf::from("/stage")),
    };
    let p = plan(&project, &[], &d).unwrap();
    assert_eq!(p.prefix, PathBuf::from("/usr/local"));
    assert_eq!(slashed(&p.files[0].dest), "/stage/usr/local/bin/app");
    assert_eq!(slashed(&p.files[0].relative), "bin/app");
    assert_eq!(
        slashed(&lib(&p, "util").pc_path),
        "/stage/usr/local/lib/pkgconfig/util.pc"
    );
    assert_eq!(p.destdir, Some(PathBuf::from("/stage")));
}

#[test]
fn destdir_drops_the_drive_letter_of_a_windows_prefix() {
    let f = layout();
    let project = load(&f, "x86_64-windows");
    let d = InstallDirs {
        prefix: PathBuf::from("C:\\Program Files\\T"),
        destdir: Some(PathBuf::from("/stage")),
    };
    let p = plan(&project, &[], &d).unwrap();
    assert_eq!(
        slashed(&p.files[0].dest),
        "/stage/Program Files/T/bin/app.exe"
    );
    // What goes into installed files is still the real prefix.
    assert_eq!(p.prefix, PathBuf::from("C:\\Program Files\\T"));
}

// ------------------------------------------------------------------ closure

#[test]
fn a_static_library_brings_the_static_libraries_it_needs() {
    let f = fixture(
        r#"
[lib.top]
sources = ["t.cpp"]
deps.public = ["pub"]
deps = ["priv"]
[lib.pub]
sources = ["a.cpp"]
deps = ["deep"]
[lib.priv]
sources = ["b.cpp"]
[lib.deep]
sources = ["c.cpp"]
[lib.alone]
sources = ["d.cpp"]
"#,
        &["t.cpp", "a.cpp", "b.cpp", "c.cpp", "d.cpp"],
    );
    let project = load(&f, "x86_64-linux");
    let p = plan(&project, &["top".to_string()], &dirs("/opt/t")).unwrap();
    assert_eq!(
        relatives(&p),
        [
            "lib/libdeep.a",
            "lib/libpriv.a",
            "lib/libpub.a",
            "lib/libtop.a"
        ]
    );
    let top = lib(&p, "top");
    let requires: Vec<(&str, bool)> = top
        .requires
        .iter()
        .map(|r| (unit_name(&project, r.unit), r.public))
        .collect();
    assert_eq!(requires, [("priv", false), ("pub", true)]);
    assert!(top.folded.is_empty());
    // Dependents of the dependencies are named in the dependencies' own files.
    assert_eq!(
        lib(&p, "pub")
            .requires
            .iter()
            .map(|r| (unit_name(&project, r.unit), r.public))
            .collect::<Vec<_>>(),
        [("deep", false)]
    );
    assert!(lib(&p, "deep").requires.is_empty());
}

#[test]
fn a_shared_library_brings_shared_libraries_but_keeps_static_ones_inside() {
    let f = fixture(
        r#"
[lib.engine]
kind = "shared"
sources = ["e.cpp"]
include.public = ["engine/include"]
defines.public = ["ENGINE_PUBLIC"]
deps.public = ["math", "base"]
deps = ["inner", "hidden"]
[lib.base]
kind = "shared"
sources = ["b.cpp"]
[lib.math]
sources = ["m.cpp"]
include.public = ["math/include"]
defines.public = ["MATH_PUBLIC"]
[lib.inner]
sources = ["i.cpp"]
include.public = ["inner/include"]
[lib.hidden]
kind = "shared"
sources = ["h.cpp"]
"#,
        &["e.cpp", "b.cpp", "m.cpp", "i.cpp", "h.cpp"],
    );
    let project = load(&f, "x86_64-linux");
    let p = plan(&project, &["engine".to_string()], &dirs("/opt/t")).unwrap();
    // `math` and `inner` are inside `engine`: no archive, no `.pc`.
    assert_eq!(
        relatives(&p),
        ["lib/libbase.so", "lib/libengine.so", "lib/libhidden.so"]
    );
    assert_eq!(pc_names(&p), ["base", "engine", "hidden"]);
    let engine = lib(&p, "engine");
    let folded: Vec<&str> = engine
        .folded
        .iter()
        .map(|&u| unit_name(&project, u))
        .collect();
    // Only the static library used publicly is folded.
    assert_eq!(folded, ["math"]);
    let requires: Vec<(&str, bool)> = engine
        .requires
        .iter()
        .map(|r| (unit_name(&project, r.unit), r.public))
        .collect();
    assert_eq!(requires, [("hidden", false), ("base", true)]);
    // The headers: its own directories, then those of the folded library.
    assert_eq!(
        engine.header_dirs,
        [f.root.join("engine/include"), f.root.join("math/include")]
    );
}

#[test]
fn a_static_library_used_publicly_by_a_folded_one_is_folded_too() {
    let f = fixture(
        r#"
[lib.engine]
kind = "shared"
sources = ["e.cpp"]
deps.public = ["a"]
[lib.a]
sources = ["a.cpp"]
include.public = ["a/include"]
deps.public = ["b"]
deps = ["c"]
[lib.b]
sources = ["b.cpp"]
include.public = ["b/include"]
[lib.c]
sources = ["c.cpp"]
include.public = ["c/include"]
"#,
        &["e.cpp", "a.cpp", "b.cpp", "c.cpp"],
    );
    let project = load(&f, "x86_64-linux");
    let p = plan(&project, &["engine".to_string()], &dirs("/opt/t")).unwrap();
    let engine = lib(&p, "engine");
    let folded: Vec<&str> = engine
        .folded
        .iter()
        .map(|&u| unit_name(&project, u))
        .collect();
    assert_eq!(folded, ["a", "b"]);
    assert_eq!(
        engine.header_dirs,
        [f.root.join("a/include"), f.root.join("b/include")]
    );
    assert_eq!(relatives(&p), ["lib/libengine.so"]);
}

#[test]
fn a_header_only_library_is_headers_and_a_pc_without_a_file() {
    let f = fixture(
        r#"
[lib.hdr]
include.public = ["hdr/include", "extra"]
include = ["hdr/private"]
defines.public = ["HDR"]
[lib.user]
sources = ["u.cpp"]
deps.public = ["hdr"]
"#,
        &["u.cpp"],
    );
    let project = load(&f, "x86_64-linux");
    let p = plan(&project, &["hdr".to_string()], &dirs("/opt/t")).unwrap();
    assert!(p.files.is_empty());
    let hdr = lib(&p, "hdr");
    assert_eq!(hdr.kind, LibraryKind::HeaderOnly);
    // Public directories only, never the private `include`.
    assert_eq!(
        hdr.header_dirs,
        [f.root.join("hdr/include"), f.root.join("extra")]
    );
    // A library that uses it publicly names it in `Requires`.
    let p = plan(&project, &["user".to_string()], &dirs("/opt/t")).unwrap();
    assert_eq!(pc_names(&p), ["hdr", "user"]);
    assert_eq!(relatives(&p), ["lib/libuser.a"]);
    let requires: Vec<(&str, bool)> = lib(&p, "user")
        .requires
        .iter()
        .map(|r| (unit_name(&project, r.unit), r.public))
        .collect();
    assert_eq!(requires, [("hdr", true)]);
}

#[test]
fn header_directories_follow_conditions() {
    let f = fixture(
        r#"
[lib.engine]
sources = ["e.cpp"]
include.public = ["common"]
include.public.windows = ["win"]
include.public.linux = ["lin"]
"#,
        &["e.cpp"],
    );
    let dirs_of = |target: &str| {
        let project = load(&f, target);
        let prefix = if target.ends_with("windows") {
            "C:\\T"
        } else {
            "/opt/t"
        };
        plan(&project, &[], &dirs(prefix)).unwrap().libraries[0]
            .header_dirs
            .clone()
    };
    assert_eq!(
        dirs_of("x86_64-linux"),
        [f.root.join("common"), f.root.join("lin")]
    );
    assert_eq!(
        dirs_of("x86_64-windows"),
        [f.root.join("common"), f.root.join("win")]
    );
}

#[test]
fn a_bin_installs_its_shared_libraries_as_files_only() {
    let f = fixture(
        r#"
[lib.engine]
kind = "shared"
sources = ["e.cpp"]
include.public = ["engine/include"]
deps = ["base", "stat"]
[lib.base]
kind = "shared"
sources = ["b.cpp"]
[lib.stat]
sources = ["s.cpp"]
[lib.unrelated]
kind = "shared"
sources = ["u.cpp"]
[bin.app]
sources = ["m.cpp"]
deps = ["engine"]
"#,
        &["e.cpp", "b.cpp", "s.cpp", "u.cpp", "m.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &["app"]);
    assert_eq!(
        relatives(&p),
        ["bin/app", "lib/libbase.so", "lib/libengine.so"]
    );
    assert!(p.libraries.is_empty(), "{:?}", pc_names(&p));
    // On Windows: the DLLs only, no import library.
    let p = plan_for(&f, "x86_64-windows", &["app"], "C:\\T").unwrap();
    assert_eq!(
        relatives(&p),
        ["bin/app.exe", "bin/base.dll", "bin/engine.dll"]
    );
    assert!(p.libraries.is_empty());
}

#[test]
fn a_bin_reaches_shared_libraries_through_static_ones() {
    let f = fixture(
        r#"
[lib.stat]
sources = ["s.cpp"]
deps = ["dyn"]
[lib.dyn]
kind = "shared"
sources = ["d.cpp"]
[bin.app]
sources = ["m.cpp"]
deps = ["stat"]
"#,
        &["s.cpp", "d.cpp", "m.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &["app"]);
    // The static library is inside the bin; the shared one is loaded.
    assert_eq!(relatives(&p), ["bin/app", "lib/libdyn.so"]);
}

#[test]
fn a_selected_shared_library_is_complete_even_when_a_bin_loads_it() {
    let f = fixture(
        r#"
[lib.engine]
kind = "shared"
sources = ["e.cpp"]
include.public = ["engine/include"]
[bin.app]
sources = ["m.cpp"]
deps = ["engine"]
"#,
        &["e.cpp", "m.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &["app", "engine"]);
    assert_eq!(relatives(&p), ["bin/app", "lib/libengine.so"]);
    assert_eq!(pc_names(&p), ["engine"]);
    // On Windows the import library comes with it.
    let p = plan_for(&f, "x86_64-windows", &["engine", "app"], "C:\\T").unwrap();
    assert_eq!(
        relatives(&p),
        ["bin/app.exe", "bin/engine.dll", "lib/engine.lib"]
    );
}

#[test]
fn a_selected_bin_alone_brings_no_static_library() {
    let f = fixture(
        "[lib.stat]\nsources = [\"s.cpp\"]\ndeps = [\"ext\"]\n[dependency.ext]\npath = \"vendor/ext\"\nkind = \"sources\"\nfiles = [\"*.c\"]\n[bin.app]\nsources = [\"m.cpp\"]\ndeps = [\"stat\"]\n",
        &["s.cpp", "m.cpp", "vendor/ext/e.c"],
    );
    // The static library would be rejected (below) if it were installed.
    let p = ok(&f, "x86_64-linux", &["app"]);
    assert_eq!(relatives(&p), ["bin/app"]);
}

#[test]
fn the_default_selection_is_every_lib_and_bin_but_no_test_or_dependency() {
    let f = fixture(
        r#"
[lib.hdr]
include.public = ["hdr"]
[lib.stat]
sources = ["s.cpp"]
deps = ["vendored"]
[bin.app]
sources = ["m.cpp"]
deps = ["stat"]
[bin.tool]
sources = ["t.cpp"]
[test.unit]
sources = ["u.cpp"]
deps = ["stat"]
[dependency.vendored]
path = "vendor/v"
kind = "header-only"
include.public = ["."]
"#,
        &["s.cpp", "m.cpp", "t.cpp", "u.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(relatives(&p), ["bin/app", "bin/tool", "lib/libstat.a"]);
    assert_eq!(pc_names(&p), ["hdr", "stat"]);
}

#[test]
fn a_name_given_twice_is_installed_once() {
    let f = layout();
    let p = ok(&f, "x86_64-linux", &["app", "app", "util", "util"]);
    assert_eq!(
        relatives(&p),
        ["bin/app", "lib/libengine.so", "lib/libutil.a"]
    );
}

// ------------------------------------------------------------------ errors

#[test]
fn selecting_a_test_a_dependency_or_an_unknown_name_is_an_error() {
    let f = fixture(
        "[lib.stat]\nsources = [\"s.cpp\"]\n[test.unit]\nsources = [\"u.cpp\"]\n[lib.stat.test.inner]\nsources = [\"i.cpp\"]\n[dependency.h]\npath = \"vendor/h\"\nkind = \"header-only\"\ninclude.public = [\".\"]\n",
        &["s.cpp", "u.cpp", "i.cpp"],
    );
    let e = err(&f, "x86_64-linux", &["unit"]);
    assert!(e.contains("`unit`") && e.contains("test"), "{e}");
    let e = err(&f, "x86_64-linux", &["stat/inner"]);
    assert!(e.contains("`stat/inner`") && e.contains("test"), "{e}");
    let e = err(&f, "x86_64-linux", &["h"]);
    assert!(e.contains("`h`") && e.contains("dependency"), "{e}");
    let e = err(&f, "x86_64-linux", &["nope"]);
    assert!(e.contains("`nope`") && e.contains("stat"), "{e}");
    // One bad name among good ones still fails the whole selection.
    let e = err(&f, "x86_64-linux", &["stat", "unit"]);
    assert!(e.contains("`unit`"), "{e}");
}

#[test]
fn a_project_without_a_lib_or_bin_has_nothing_to_install() {
    let f = fixture("[test.unit]\nsources = [\"u.cpp\"]\n", &["u.cpp"]);
    let e = err(&f, "x86_64-linux", &[]);
    assert!(e.contains("nothing to install"), "{e}");
}

#[test]
fn a_public_header_only_dependency_is_an_error() {
    let f = fixture(
        "[lib.engine]\nsources = [\"e.cpp\"]\ndeps.public = [\"glm\"]\n[dependency.glm]\npath = \"vendor/glm\"\nkind = \"header-only\"\ninclude.public = [\".\"]\n",
        &["e.cpp"],
    );
    let e = err(&f, "x86_64-linux", &[]);
    assert!(
        e.contains("`glm`") && e.contains("`engine`") && e.contains("header-only"),
        "{e}"
    );
    // The same for a header-only library of the project and a shared library.
    let f = fixture(
        "[lib.engine]\nkind = \"shared\"\nsources = [\"e.cpp\"]\ndeps.public = [\"glm\"]\n[dependency.glm]\npath = \"vendor/glm\"\nkind = \"header-only\"\ninclude.public = [\".\"]\n",
        &["e.cpp"],
    );
    let e = err(&f, "x86_64-linux", &["engine"]);
    assert!(e.contains("`glm`") && e.contains("`engine`"), "{e}");
}

#[test]
fn a_private_header_only_dependency_is_fine() {
    let f = fixture(
        "[lib.engine]\nsources = [\"e.cpp\"]\ndeps = [\"glm\"]\n[dependency.glm]\npath = \"vendor/glm\"\nkind = \"header-only\"\ninclude.public = [\".\"]\n",
        &["e.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(relatives(&p), ["lib/libengine.a"]);
}

#[test]
fn a_public_header_only_dependency_of_a_folded_library_is_an_error_for_the_shared_one() {
    let f = fixture(
        "[lib.engine]\nkind = \"shared\"\nsources = [\"e.cpp\"]\ndeps.public = [\"inner\"]\n[lib.inner]\nsources = [\"i.cpp\"]\ndeps.public = [\"glm\"]\n[dependency.glm]\npath = \"vendor/glm\"\nkind = \"header-only\"\ninclude.public = [\".\"]\n",
        &["e.cpp", "i.cpp"],
    );
    let e = err(&f, "x86_64-linux", &["engine"]);
    assert!(
        e.contains("`glm`") && e.contains("`engine`") && e.contains("`inner`"),
        "{e}"
    );
    // A private use inside the shared library is fine.
    let f = fixture(
        "[lib.engine]\nkind = \"shared\"\nsources = [\"e.cpp\"]\ndeps = [\"inner\"]\n[lib.inner]\nsources = [\"i.cpp\"]\ndeps.public = [\"glm\"]\n[dependency.glm]\npath = \"vendor/glm\"\nkind = \"header-only\"\ninclude.public = [\".\"]\n",
        &["e.cpp", "i.cpp"],
    );
    ok(&f, "x86_64-linux", &["engine"]);
}

fn external(kind: &str) -> (String, Vec<&'static str>) {
    match kind {
        "sources" => (
            "[dependency.ext]\npath = \"vendor/ext\"\nkind = \"sources\"\nfiles = [\"*.c\"]\n"
                .to_string(),
            vec!["vendor/ext/e.c"],
        ),
        "prebuilt" => (
            "[dependency.ext]\npath = \"vendor/ext\"\nkind = \"prebuilt\"\nlibs = [\"ext\"]\n"
                .to_string(),
            vec![
                "vendor/ext/libext.a",
                "vendor/ext/ext.lib",
                "vendor/ext/libext.so",
                "vendor/ext/libext.dylib",
            ],
        ),
        "cmake" => (
            "[dependency.ext]\npath = \"vendor/ext\"\nkind = \"cmake\"\nexpose = { target = \"ext\" }\n"
                .to_string(),
            vec!["vendor/ext/CMakeLists.txt"],
        ),
        _ => unreachable!(),
    }
}

fn with_external(kind: &str, libs: &str) -> Fixture {
    let (dep, files) = external(kind);
    let f = fixture(&format!("{libs}{dep}"), &["s.cpp"]);
    for file in files {
        f.touch(file);
    }
    f
}

#[test]
fn an_external_dependency_needed_by_a_static_library_is_an_error() {
    for kind in ["sources", "prebuilt", "cmake"] {
        let f = with_external(
            kind,
            "[lib.stat]\nsources = [\"s.cpp\"]\ndeps = [\"ext\"]\n",
        );
        let e = err(&f, "x86_64-linux", &[]);
        assert!(
            e.contains("`ext`")
                && e.contains("`stat`")
                && e.contains(kind)
                && e.contains("not supported yet"),
            "{kind}: {e}"
        );
    }
}

#[test]
fn an_external_dependency_reached_through_a_header_only_one_still_counts() {
    let f = fixture(
        "[lib.stat]\nsources = [\"s.cpp\"]\ndeps = [\"h\"]\n[dependency.h]\npath = \"vendor/h\"\nkind = \"header-only\"\ninclude.public = [\".\"]\ndeps = [\"ext\"]\n[dependency.ext]\npath = \"vendor/ext\"\nkind = \"sources\"\nfiles = [\"*.c\"]\n",
        &["s.cpp", "vendor/ext/e.c"],
    );
    let e = err(&f, "x86_64-linux", &[]);
    assert!(e.contains("`ext`") && e.contains("`stat`"), "{e}");
}

#[test]
fn an_external_dependency_public_in_any_installed_library_is_an_error() {
    for kind in ["sources", "prebuilt", "cmake"] {
        for lib_kind in ["", "kind = \"shared\"\n"] {
            let f = with_external(
                kind,
                &format!("[lib.stat]\n{lib_kind}sources = [\"s.cpp\"]\ndeps.public = [\"ext\"]\n"),
            );
            let e = err(&f, "x86_64-linux", &[]);
            assert!(
                e.contains("`ext`")
                    && e.contains("`stat`")
                    && e.contains(kind)
                    && e.contains("public"),
                "{kind} {lib_kind}: {e}"
            );
        }
    }
}

#[test]
fn an_external_dependency_inside_a_shared_library_is_fine() {
    for kind in ["sources", "prebuilt", "cmake"] {
        let f = with_external(
            kind,
            "[lib.dyn]\nkind = \"shared\"\nsources = [\"s.cpp\"]\ndeps = [\"ext\"]\n[bin.app]\nsources = [\"s.cpp\"]\ndeps = [\"dyn\"]\n",
        );
        let p = ok(&f, "x86_64-linux", &[]);
        assert_eq!(relatives(&p), ["bin/app", "lib/libdyn.so"], "{kind}");
    }
}

#[test]
fn an_external_dependency_inside_a_static_library_of_a_shared_one_is_fine() {
    let f = with_external(
        "sources",
        "[lib.dyn]\nkind = \"shared\"\nsources = [\"s.cpp\"]\ndeps.public = [\"inner\"]\n[lib.inner]\nsources = [\"s.cpp\"]\ndeps = [\"ext\"]\n",
    );
    let p = ok(&f, "x86_64-linux", &["dyn"]);
    assert_eq!(relatives(&p), ["lib/libdyn.so"]);
}

#[test]
fn a_system_dependency_is_fine_everywhere() {
    let f = fixture(
        "[lib.stat]\nsources = [\"s.cpp\"]\ndeps.public = [\"zlib\"]\nsystem = [\"threads\"]\n[dependency.zlib]\nkind = \"system\"\nfind = \"zlib\"\n",
        &["s.cpp"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(relatives(&p), ["lib/libstat.a"]);
}

#[test]
fn a_needed_library_with_an_unsupported_dependency_is_rejected_even_if_not_selected() {
    let f = with_external(
        "sources",
        "[lib.top]\nsources = [\"s.cpp\"]\ndeps = [\"stat\"]\n[lib.stat]\nsources = [\"s.cpp\"]\ndeps = [\"ext\"]\n",
    );
    let e = err(&f, "x86_64-linux", &["top"]);
    assert!(e.contains("`ext`") && e.contains("`stat`"), "{e}");
}

#[test]
fn the_prefix_must_be_absolute_for_the_target_platform() {
    for os in [Os::Linux, Os::Macos, Os::Bsd] {
        for bad in ["usr/local", "./x", "", "C:\\x"] {
            let e = InstallDirs::resolve(os, Some(Path::new(bad)), None).unwrap_err();
            assert!(matches!(e, InstallError::RelativePrefix(_)), "{os:?} {bad}");
            assert!(e.to_string().contains("absolute"), "{e}");
        }
    }
    for bad in ["x\\y", "/usr/local", "\\Users", "C:foo", "C:"] {
        let e = InstallDirs::resolve(Os::Windows, Some(Path::new(bad)), None).unwrap_err();
        assert!(matches!(e, InstallError::RelativePrefix(_)), "{bad}");
    }
    for good in [
        "C:\\Program Files\\X",
        "D:/x",
        "c:\\",
        "\\\\server\\share\\x",
    ] {
        InstallDirs::resolve(Os::Windows, Some(Path::new(good)), None).unwrap();
    }
    InstallDirs::resolve(Os::Linux, Some(Path::new("/opt/x")), None).unwrap();
}

#[test]
fn the_default_prefix_is_usr_local_except_on_windows() {
    for os in [Os::Linux, Os::Macos, Os::Bsd] {
        let d = InstallDirs::resolve(os, None, None).unwrap();
        assert_eq!(d.prefix, PathBuf::from("/usr/local"));
        assert_eq!(d.destdir, None);
    }
    let e = InstallDirs::resolve(Os::Windows, None, None).unwrap_err();
    assert_eq!(e, InstallError::NoPrefix);
    assert!(
        e.to_string().contains("--prefix") && e.to_string().contains("Windows"),
        "{e}"
    );
}

#[test]
fn the_root_of_the_installed_files_is_the_prefix_below_the_destdir() {
    let root = |os, prefix: &str, destdir: Option<&str>| {
        InstallDirs::resolve(os, Some(Path::new(prefix)), destdir.map(Path::new))
            .unwrap()
            .root(os)
    };
    assert_eq!(
        root(Os::Linux, "/usr/local", None),
        PathBuf::from("/usr/local")
    );
    assert_eq!(
        root(Os::Linux, "/usr/local", Some("/stage")),
        Path::new("/stage").join("usr").join("local")
    );
    assert_eq!(
        root(Os::Macos, "/", Some("/stage")),
        PathBuf::from("/stage")
    );
    assert_eq!(
        root(Os::Windows, "C:\\Program Files\\X", Some("/stage")),
        Path::new("/stage").join("Program Files").join("X")
    );
    assert_eq!(
        root(Os::Windows, "d:/x/y/", Some("/stage")),
        Path::new("/stage").join("x").join("y")
    );
    assert_eq!(
        root(Os::Windows, "C:\\", Some("/stage")),
        PathBuf::from("/stage")
    );
    assert_eq!(root(Os::Windows, "C:\\X", None), PathBuf::from("C:\\X"));
    // The destdir is a path of the machine running forge; the prefix is split
    // by the target's rules, whatever that machine is.
    assert_eq!(
        root(Os::Linux, "/usr/local", Some("C:\\stage")),
        Path::new("C:\\stage").join("usr").join("local")
    );
    assert_eq!(
        root(Os::Windows, "D:\\a b\\c", Some("/stage")),
        Path::new("/stage").join("a b").join("c")
    );
}

// ----------------------------------------------------------------- headers

/// The headers to install below the prefix, `/`-separated, in plan order.
fn header_relatives(p: &InstallPlan) -> Vec<String> {
    p.headers.iter().map(|h| slashed(&h.relative)).collect()
}

/// A static library `a` with the public include directories `dirs`, with the
/// manifest's `files` and the header `files` created.
fn with_headers(include: &str, files: &[&str]) -> Fixture {
    fixture(
        &format!("[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = {include}\n"),
        &[&["a.cpp"], files].concat(),
    )
}

#[test]
fn headers_keep_their_structure_below_the_include_directory() {
    let f = with_headers(
        "[\"a/include\"]",
        &[
            "a/include/a/world.hpp",
            "a/include/a/detail/impl.h",
            "a/include/top.h",
        ],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(
        header_relatives(&p),
        [
            "include/a/detail/impl.h",
            "include/a/world.hpp",
            "include/top.h"
        ]
    );
    let world = &p.headers[1];
    assert_eq!(slashed(&world.dest), "/opt/t/include/a/world.hpp");
    assert_eq!(world.source, f.root.join("a/include/a/world.hpp"));
    assert!(!world.executable);
}

#[test]
fn headers_go_below_the_destdir_too() {
    let f = with_headers("[\"inc\"]", &["inc/x.h"]);
    let dirs = InstallDirs {
        prefix: PathBuf::from("/opt/t"),
        destdir: Some(PathBuf::from("/stage")),
    };
    let p = plan(&load(&f, "x86_64-linux"), &[], &dirs).unwrap();
    assert_eq!(
        p.headers[0].dest,
        Path::new("/stage")
            .join("opt")
            .join("t")
            .join("include/x.h")
    );
    assert_eq!(slashed(&p.headers[0].relative), "include/x.h");
}

#[test]
fn only_header_extensions_are_installed_whatever_their_case() {
    let f = with_headers(
        "[\"inc\"]",
        &[
            "inc/a.h",
            "inc/b.hh",
            "inc/c.hpp",
            "inc/d.hxx",
            "inc/e.h++",
            "inc/f.inl",
            "inc/g.ipp",
            "inc/h.tpp",
            "inc/i.tcc",
            "inc/UPPER.H",
            "inc/Mixed.HpP",
            "inc/plus.H++",
            "inc/QString",
            "inc/not.cpp",
            "inc/not.c",
            "inc/notes.txt",
            "inc/h",
            "inc/a.h.bak",
            "inc/a.hpp.in",
        ],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    let mut got = header_relatives(&p);
    got.sort();
    assert_eq!(
        got,
        [
            "include/Mixed.HpP",
            "include/UPPER.H",
            "include/a.h",
            "include/b.hh",
            "include/c.hpp",
            "include/d.hxx",
            "include/e.h++",
            "include/f.inl",
            "include/g.ipp",
            "include/h.tpp",
            "include/i.tcc",
            "include/plus.H++",
        ]
    );
}

#[test]
fn the_project_root_as_an_include_directory_installs_only_headers() {
    let f = with_headers(
        "[\".\"]",
        &[
            "a.h",
            "sub/b.hpp",
            "sub/b.cpp",
            "build/release/gen.h",
            "build/x86_64-linux/release/gen2.h",
            ".git/hooks/x.h",
            ".hidden/y.h",
            "sub/.cache/z.h",
            // Not `toolchain.toml`: the fixture's toolchain file is that.
            "settings.toml",
            "notes.md",
        ],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    // `project.toml`, the sources, the build directory and hidden directories
    // are left out.
    assert_eq!(header_relatives(&p), ["include/a.h", "include/sub/b.hpp"]);
}

#[test]
fn a_file_named_project_toml_is_left_out_but_other_dirs_called_build_are_not_special() {
    let f = with_headers(
        "[\"inc\"]",
        &["inc/project.toml", "inc/build/b.h", "inc/x.h"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    // Only the project's own build directory is skipped.
    assert_eq!(header_relatives(&p), ["include/build/b.h", "include/x.h"]);
}

#[test]
fn a_hidden_include_directory_itself_is_installed() {
    let f = with_headers("[\".inc\"]", &[".inc/x.h", ".inc/.sub/y.h"]);
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(header_relatives(&p), ["include/x.h"]);
}

#[test]
fn a_missing_include_directory_installs_nothing() {
    let f = with_headers("[\"nowhere\"]", &[]);
    let p = ok(&f, "x86_64-linux", &[]);
    assert!(p.headers.is_empty());
}

#[test]
fn private_includes_are_never_installed() {
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude = [\"priv\"]\ninclude.public = [\"pub\"]\n",
        &["a.cpp", "priv/secret.h", "pub/api.h"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(header_relatives(&p), ["include/api.h"]);
}

#[test]
fn a_header_only_library_installs_its_headers() {
    let f = fixture(
        "[lib.h]\ninclude.public = [\"h/include\"]\n",
        &["h/include/h/h.hpp"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(header_relatives(&p), ["include/h/h.hpp"]);
}

#[test]
fn the_headers_of_a_folded_static_library_are_installed_with_the_shared_one() {
    let f = fixture(
        r#"
[lib.engine]
kind = "shared"
sources = ["e.cpp"]
include.public = ["engine/include"]
deps.public = ["math"]
deps = ["inner"]
[lib.math]
sources = ["m.cpp"]
include.public = ["math/include"]
[lib.inner]
sources = ["i.cpp"]
include.public = ["inner/include"]
"#,
        &[
            "e.cpp",
            "m.cpp",
            "i.cpp",
            "engine/include/engine.h",
            "math/include/math/vec.h",
            "inner/include/inner.h",
        ],
    );
    let p = plan_for(&f, "x86_64-linux", &["engine"], "/opt/t").unwrap();
    // `inner` is private: inside the library, nothing of it is installed.
    assert_eq!(
        header_relatives(&p),
        ["include/engine.h", "include/math/vec.h"]
    );
}

#[test]
fn only_the_headers_of_the_selected_libraries_are_installed() {
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = [\"a\"]\n[lib.b]\nsources = [\"b.cpp\"]\ninclude.public = [\"b\"]\n",
        &["a.cpp", "b.cpp", "a/a.h", "b/b.h"],
    );
    let p = plan_for(&f, "x86_64-linux", &["b"], "/opt/t").unwrap();
    assert_eq!(header_relatives(&p), ["include/b.h"]);
}

#[test]
fn the_same_path_from_two_libraries_with_different_contents_is_an_error() {
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = [\"a\"]\n[lib.b]\nsources = [\"b.cpp\"]\ninclude.public = [\"b\"]\n",
        &["a.cpp", "b.cpp"],
    );
    f.write("a/common.h", "// from a\n");
    f.write("b/common.h", "// from b\n");
    let e = plan_for(&f, "x86_64-linux", &[], "/opt/t").unwrap_err();
    assert!(matches!(e, InstallError::HeaderCollision { .. }), "{e:?}");
    let text = e.to_string();
    let a = f.root.join("a").join("common.h");
    let b = f.root.join("b").join("common.h");
    assert!(text.contains(&*a.to_string_lossy()), "{text}");
    assert!(text.contains(&*b.to_string_lossy()), "{text}");
    assert!(text.contains("include/common.h"), "{text}");
}

#[test]
fn two_directories_of_one_library_can_collide_too() {
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = [\"x\", \"y\"]\n",
        &["a.cpp"],
    );
    f.write("x/c.h", "1");
    f.write("y/c.h", "2");
    let text = err(&f, "x86_64-linux", &[]);
    assert!(text.contains("include/c.h"), "{text}");
}

#[test]
fn the_same_path_with_identical_contents_is_installed_once() {
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = [\"a\"]\n[lib.b]\nsources = [\"b.cpp\"]\ninclude.public = [\"b\"]\n",
        &["a.cpp", "b.cpp"],
    );
    f.write("a/common.h", "// same\n");
    f.write("b/common.h", "// same\n");
    f.write("b/only_b.h", "// b\n");
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(
        header_relatives(&p),
        ["include/common.h", "include/only_b.h"]
    );
    // The first library provides it.
    assert_eq!(p.headers[0].source, f.root.join("a").join("common.h"));
}

#[test]
fn a_directory_listed_by_two_libraries_is_installed_once() {
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = [\"shared\"]\n[lib.b]\nsources = [\"b.cpp\"]\ninclude.public = [\"shared\"]\n",
        &["a.cpp", "b.cpp"],
    );
    f.write("shared/s.h", "// not empty\n");
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(header_relatives(&p), ["include/s.h"]);
}

#[test]
fn a_directory_inside_another_include_directory_is_not_a_collision() {
    // `outer/in/x.h` is `include/in/x.h` from `outer` and `include/x.h` from
    // `outer/in`: different destinations.
    let f = fixture(
        "[lib.a]\nsources = [\"a.cpp\"]\ninclude.public = [\"outer\", \"outer/in\"]\n",
        &["a.cpp", "outer/in/x.h"],
    );
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(header_relatives(&p), ["include/in/x.h", "include/x.h"]);
}

#[cfg(unix)]
#[test]
fn symbolic_links_to_files_are_recorded_and_to_directories_are_not_followed() {
    let f = with_headers("[\"inc\"]", &["inc/real.h", "elsewhere/other.h"]);
    std::os::unix::fs::symlink(f.root.join("elsewhere/other.h"), f.root.join("inc/link.h"))
        .unwrap();
    // A cycle, and a directory outside.
    std::os::unix::fs::symlink(f.root.join("inc"), f.root.join("inc/loop")).unwrap();
    std::os::unix::fs::symlink(f.root.join("elsewhere"), f.root.join("inc/out")).unwrap();
    let p = ok(&f, "x86_64-linux", &[]);
    assert_eq!(header_relatives(&p), ["include/link.h", "include/real.h"]);
    assert_eq!(p.headers[0].source, f.root.join("inc/link.h"));
}
