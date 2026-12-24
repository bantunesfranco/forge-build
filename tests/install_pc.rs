//! The `pkg-config` files of `forge install` (design, "`pkg-config` files"):
//! the text of one `.pc` per installed library, from a loaded project. Nothing
//! is built or written, so no compiler is needed. Every test pins `--target`,
//! so the output does not depend on the host.
mod common;

use std::path::{Path, PathBuf};

use common::{Fixture, VersionStub};
use forge_build::{
    config::vocab::Os,
    configure::{model::Invocation, system_libs::SystemLib},
    deps::Prepared,
    install::{InstallDirs, InstallError, InstallPlan, plan},
    pkgconfig::{pc_file, pc_files},
    project::Project,
};

const HEAD: &str = "[workspace]\nname = \"voxel\"\nversion = \"0.3.0\"\nc = \"17\"\ncxx = \"17\"\n";

fn fixture(rest: &str) -> Fixture {
    let f = Fixture::new(&format!("{HEAD}{rest}"));
    f.touch("s.cpp");
    f
}

fn invocation(f: &Fixture, target: &str) -> Invocation {
    // `forge install` builds `release` unless told otherwise.
    Invocation {
        profile: Some("release".to_string()),
        target: Some(target.to_string()),
        ..f.invocation()
    }
}

fn load(f: &Fixture, target: &str) -> Project {
    f.load_with(&invocation(f, target), &VersionStub).unwrap()
}

/// Loaded without finding the `system` dependencies: a test says what was found.
fn load_unprepared(f: &Fixture, target: &str) -> Project {
    Project::load_unprepared(&f.manifest(), &invocation(f, target), &VersionStub).unwrap()
}

fn dirs(prefix: &str) -> InstallDirs {
    InstallDirs {
        prefix: PathBuf::from(prefix),
        destdir: None,
    }
}

fn plan_of(project: &Project, selected: &[&str], prefix: &str) -> InstallPlan {
    let selected: Vec<String> = selected.iter().map(|s| s.to_string()).collect();
    plan(project, &selected, &dirs(prefix)).unwrap()
}

/// The `.pc` text of the library `name`, installing every library.
fn pc_in(project: &Project, name: &str) -> String {
    // Windows has no default prefix, and its prefixes look different.
    let prefix = if project.platform.os == Os::Windows {
        "C:\\opt\\t"
    } else {
        "/opt/t"
    };
    let plan = plan_of(project, &[], prefix);
    let lib = plan
        .libraries
        .iter()
        .find(|l| l.name == name)
        .unwrap_or_else(|| panic!("no .pc for {name}"));
    pc_file(project, &plan, lib).unwrap()
}

fn pc(rest: &str, target: &str, name: &str) -> String {
    pc_in(&load(&fixture(rest), target), name)
}

/// The prefix variables of a file under `/opt/t`.
const VARIABLES: &str = "prefix=/opt/t\n\
exec_prefix=${prefix}\n\
libdir=${exec_prefix}/lib\n\
includedir=${prefix}/include\n\
\n";

fn index_of(project: &Project, name: &str) -> usize {
    project
        .configured
        .units
        .iter()
        .position(|u| u.name == name)
        .unwrap_or_else(|| panic!("no unit {name}"))
}

// ------------------------------------------------------------ own libraries

#[test]
fn a_static_library_requires_its_own_libraries_public_and_private() {
    // Written in no particular order: the file is sorted.
    let text = pc(
        r#"
[lib.engine]
sources = ["s.cpp"]
deps.public = ["zed", "core"]
deps = ["util", "base"]
include.public = ["engine/include"]

[lib.core]
sources = ["s.cpp"]
defines.public = ["CORE_FAST"]
[lib.zed]
sources = ["s.cpp"]
[lib.util]
sources = ["s.cpp"]
[lib.base]
sources = ["s.cpp"]
"#,
        "x86_64-linux",
        "engine",
    );
    assert_eq!(
        text,
        format!(
            "{VARIABLES}Name: engine\n\
Description: engine (forge project voxel)\n\
Version: 0.3.0\n\
Requires: core, zed\n\
Requires.private: base, util\n\
Cflags: -I${{includedir}}\n\
Libs: -L${{libdir}} -lengine\n"
        )
    );
}

#[test]
fn what_a_required_library_contributes_comes_through_requires_only() {
    // `core`'s define is not repeated in `engine`'s Cflags, but is in its own.
    let f = fixture(
        r#"
[lib.engine]
sources = ["s.cpp"]
deps.public = ["core"]
[lib.core]
sources = ["s.cpp"]
defines.public = ["CORE_FAST", "CORE_LEVEL=2"]
flags.public = ["-fno-exceptions"]
"#,
    );
    let project = load(&f, "x86_64-linux");
    assert!(!pc_in(&project, "engine").contains("CORE"));
    assert!(
        pc_in(&project, "core")
            .contains("Cflags: -I${includedir} -DCORE_FAST -DCORE_LEVEL=2 -fno-exceptions\n")
    );
}

/// A word of `flags` or `link_flags` may be the value of the one before it, so
/// none of them is left out; a define or a library named twice is written once.
#[test]
fn raw_flags_are_all_written_in_order() {
    let text = pc(
        r#"
[lib.engine]
kind = "shared"
sources = ["s.cpp"]
deps.public = ["vec"]
defines.public = ["SAME"]
flags.public = ["-isystem", "/a", "-isystem", "/b"]
link_flags.public = ["-Xlinker", "-z", "-Xlinker", "now"]
system.public = ["math"]
[lib.vec]
sources = ["s.cpp"]
defines.public = ["SAME"]
flags.public = ["-isystem", "/c"]
"#,
        "x86_64-linux",
        "engine",
    );
    assert!(
        text.contains(
            "Cflags: -I${includedir} -DSAME -DENGINE_SHARED -isystem /a -isystem /b -isystem /c\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("Libs: -L${libdir} -lengine -Xlinker -z -Xlinker now -lm\n"),
        "{text}"
    );
}

#[test]
fn a_list_of_flags_is_written_once_in_a_field() {
    // Both libraries inside the shared one have the feature's flags, and the
    // static one has the same link list in `Libs` and nowhere else.
    let text = pc(
        r#"
[feature.f]
flags.public = ["-include", "f.h"]
link_flags.public = ["-Xlinker", "f"]
[lib.engine]
kind = "shared"
sources = ["s.cpp"]
features = ["f"]
deps.public = ["vec"]
[lib.vec]
sources = ["s.cpp"]
features = ["f"]
"#,
        "x86_64-linux",
        "engine",
    );
    assert!(
        text.contains("Cflags: -I${includedir} -include f.h -DENGINE_SHARED\n")
            || text.contains("Cflags: -I${includedir} -DENGINE_SHARED -include f.h\n"),
        "{text}"
    );
    assert!(
        text.contains("Libs: -L${libdir} -lengine -Xlinker f\n"),
        "{text}"
    );
}

#[test]
fn the_file_is_named_and_filed_by_the_output_name() {
    let f = fixture(
        r#"
[lib.engine]
sources = ["s.cpp"]
output = "engine-core"
deps.public = ["core"]
[lib.core]
sources = ["s.cpp"]
output = "voxel-core"
"#,
    );
    let project = load(&f, "x86_64-linux");
    let text = pc_in(&project, "engine");
    assert!(text.contains("Name: engine-core\n"), "{text}");
    assert!(
        text.contains("Description: engine-core (forge project voxel)\n"),
        "{text}"
    );
    assert!(text.contains("Requires: voxel-core\n"), "{text}");
    assert!(text.contains("Libs: -L${libdir} -lengine-core\n"), "{text}");
    let files = pc_files(&project, &plan_of(&project, &[], "/opt/t")).unwrap();
    let names: Vec<String> = files
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["voxel-core.pc", "engine-core.pc"]);
}

// ------------------------------------------------------------------ shared

const SHARED: &str = r#"
[lib.engine]
kind = "shared"
sources = ["s.cpp"]
deps.public = ["vec"]
deps = ["hidden"]
defines.public = ["ENGINE_LEVEL=2", "ENGINE_TITLE=hello world"]
defines = ["ENGINE_PRIVATE"]
flags.public = ["-mavx2"]
link_flags.public = ["-Wl,--as-needed"]

[lib.vec]
sources = ["s.cpp"]
defines.public = ["VEC_FAST"]
flags.public = ["-fno-math-errno"]
link_flags.public = ["-Wl,-z,now"]
system.public = ["math"]

[lib.hidden]
sources = ["s.cpp"]
defines.public = ["HIDDEN"]
"#;

#[test]
fn a_shared_library_defines_its_macro_and_carries_its_folded_libraries_settings() {
    let text = pc(SHARED, "x86_64-linux", "engine");
    assert_eq!(
        text,
        format!(
            "{VARIABLES}Name: engine\n\
Description: engine (forge project voxel)\n\
Version: 0.3.0\n\
Cflags: -I${{includedir}} -DENGINE_LEVEL=2 -DENGINE_TITLE=hello\\ world -DENGINE_SHARED -mavx2 -DVEC_FAST -fno-math-errno\n\
Libs: -L${{libdir}} -lengine -Wl,--as-needed\n"
        )
    );
}

#[test]
fn a_static_library_inside_a_shared_one_has_no_pc_of_its_own_unless_installed() {
    let f = fixture(SHARED);
    let project = load(&f, "x86_64-linux");
    let plan = plan_of(&project, &["engine"], "/opt/t");
    let names: Vec<&str> = plan.libraries.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["engine"]);
    // Installing every library gives `vec` its own file, with its own settings.
    let text = pc_in(&project, "vec");
    assert!(
        text.contains("Cflags: -I${includedir} -DVEC_FAST -fno-math-errno\n"),
        "{text}"
    );
    assert!(
        text.contains("Libs: -L${libdir} -lvec -Wl,-z,now -lm\n"),
        "{text}"
    );
}

#[test]
fn a_shared_libraries_private_needs_are_not_listed() {
    let text = pc(
        r#"
[lib.engine]
kind = "shared"
sources = ["s.cpp"]
system = ["threads", "math"]
link_flags = ["-Wl,-Bsymbolic"]
"#,
        "x86_64-linux",
        "engine",
    );
    assert_eq!(
        text,
        format!(
            "{VARIABLES}Name: engine\n\
Description: engine (forge project voxel)\n\
Version: 0.3.0\n\
Cflags: -I${{includedir}} -DENGINE_SHARED\n\
Libs: -L${{libdir}} -lengine\n"
        )
    );
}

#[test]
fn a_shared_library_requires_the_shared_libraries_it_needs() {
    let text = pc(
        r#"
[lib.engine]
kind = "shared"
sources = ["s.cpp"]
deps.public = ["base"]
deps = ["impl"]
[lib.base]
kind = "shared"
sources = ["s.cpp"]
[lib.impl]
kind = "shared"
sources = ["s.cpp"]
"#,
        "x86_64-linux",
        "engine",
    );
    assert!(
        text.contains("Requires: base\nRequires.private: impl\n"),
        "{text}"
    );
}

// -------------------------------------------------------------- header-only

#[test]
fn a_header_only_library_has_cflags_and_no_libs() {
    let text = pc(
        r#"
[lib.hdr]
include.public = ["hdr/include"]
defines.public = ["HDR_ON"]
deps.public = ["core"]
[lib.core]
sources = ["s.cpp"]
"#,
        "x86_64-linux",
        "hdr",
    );
    assert_eq!(
        text,
        format!(
            "{VARIABLES}Name: hdr\n\
Description: hdr (forge project voxel)\n\
Version: 0.3.0\n\
Requires: core\n\
Cflags: -I${{includedir}} -DHDR_ON\n"
        )
    );
}

#[test]
fn a_header_only_library_that_needs_a_system_library_has_libs() {
    let text = pc(
        r#"
[lib.hdr]
include.public = ["hdr/include"]
system.public = ["threads"]
system = ["math"]
"#,
        "x86_64-linux",
        "hdr",
    );
    assert!(
        text.ends_with("Libs: -lpthread\nLibs.private: -lm\n"),
        "{text}"
    );
}

// ------------------------------------------------------- logical libraries

const THREADS: &str = r#"
[lib.open]
sources = ["s.cpp"]
system.public = ["threads", "opengl"]
link_flags.public = ["-Wl,--as-needed"]

[lib.closed]
sources = ["s.cpp"]
system = ["threads", "opengl"]
link_flags = ["-Wl,-Bsymbolic"]
"#;

#[test]
fn a_public_logical_library_goes_to_libs() {
    let text = pc(THREADS, "x86_64-linux", "open");
    assert_eq!(
        text,
        format!(
            "{VARIABLES}Name: open\n\
Description: open (forge project voxel)\n\
Version: 0.3.0\n\
Cflags: -I${{includedir}}\n\
Libs: -L${{libdir}} -lopen -Wl,--as-needed -lpthread -lGL\n"
        )
    );
}

#[test]
fn a_private_logical_library_of_a_static_library_goes_to_libs_private() {
    let text = pc(THREADS, "x86_64-linux", "closed");
    assert_eq!(
        text,
        format!(
            "{VARIABLES}Name: closed\n\
Description: closed (forge project voxel)\n\
Version: 0.3.0\n\
Cflags: -I${{includedir}}\n\
Libs: -L${{libdir}} -lclosed\n\
Libs.private: -Wl,-Bsymbolic -lpthread -lGL\n"
        )
    );
}

#[test]
fn logical_libraries_are_what_the_target_platform_maps_them_to() {
    let mac = pc(THREADS, "arm64-macos", "open");
    assert!(
        mac.ends_with("Libs: -L${libdir} -lopen -Wl,--as-needed -framework OpenGL\n"),
        "{mac}"
    );
    let win = pc(THREADS, "x86_64-windows", "closed");
    assert!(
        win.ends_with("Libs.private: -Wl,-Bsymbolic -lopengl32\n"),
        "{win}"
    );
}

// ----------------------------------------------------------- system packages

const SYSTEM: &str = r#"
[lib.stat]
sources = ["s.cpp"]
deps.public = ["zlib", "glew"]
deps = ["png", "x11"]

[lib.dyn]
kind = "shared"
sources = ["s.cpp"]
deps.public = ["zlib", "glew"]
deps = ["png", "x11"]

[dependency.zlib]
kind = "system"
find = "zlib"
[dependency.png]
kind = "system"
find = "libpng16"
[dependency.glew]
kind = "system"
find = "glew"
[dependency.x11]
kind = "system"
find = "x11"
"#;

/// zlib and png are found by `pkg-config` (module `zlib` and `libpng16`), glew
/// and x11 by CMake, which reports flags.
fn found(project: &mut Project) {
    let pkg = |module: &str| Prepared {
        pkg_config: Some(module.to_string()),
        ..Prepared::default()
    };
    let zlib = index_of(project, "zlib");
    let png = index_of(project, "png");
    let glew = index_of(project, "glew");
    let x11 = index_of(project, "x11");
    project.prepared.insert(zlib, pkg("zlib"));
    project.prepared.insert(png, pkg("libpng16"));
    project.prepared.insert(glew, Prepared::default());
    project.prepared.insert(x11, Prepared::default());
    let public = &mut project.configured.units[glew].public;
    public
        .include
        .push(forge_build::configure::model::IncludeDir {
            path: PathBuf::from("/opt/glew/include"),
            system: true,
        });
    public.defines.push("GLEW_STATIC".parse().unwrap());
    public
        .flags
        .add("dependency.glew", "found", vec!["-fno-common".to_string()]);
    let lib_dir = vec!["-L/opt/glew/lib".to_string()];
    public.link_flags.add("dependency.glew", "found", lib_dir);
    public.system.push(SystemLib::Lib("GLEW".to_string()));
    let public = &mut project.configured.units[x11].public;
    public
        .include
        .push(forge_build::configure::model::IncludeDir {
            path: PathBuf::from("/opt/x11/include"),
            system: false,
        });
    let lib_dir = vec!["-L/opt/x11/lib".to_string()];
    public.link_flags.add("dependency.x11", "found", lib_dir);
    public.system.push(SystemLib::Lib("X11".to_string()));
}

#[test]
fn system_packages_found_by_pkg_config_are_modules() {
    let f = fixture(SYSTEM);
    let mut project = load_unprepared(&f, "x86_64-linux");
    found(&mut project);
    // Public ones in `Requires`, private ones of a static library in
    // `Requires.private`; glew and x11 were not found by `pkg-config`.
    assert_eq!(
        pc_in(&project, "stat"),
        format!(
            "{VARIABLES}Name: stat\n\
Description: stat (forge project voxel)\n\
Version: 0.3.0\n\
Requires: zlib\n\
Requires.private: libpng16\n\
Cflags: -I${{includedir}} -I/opt/glew/include -DGLEW_STATIC -fno-common\n\
Libs: -L${{libdir}} -lstat -L/opt/glew/lib -lGLEW\n\
Libs.private: -L/opt/x11/lib -lX11\n"
        )
    );
}

#[test]
fn a_shared_library_names_its_public_system_packages_only() {
    let f = fixture(SYSTEM);
    let mut project = load_unprepared(&f, "x86_64-linux");
    found(&mut project);
    assert_eq!(
        pc_in(&project, "dyn"),
        format!(
            "{VARIABLES}Name: dyn\n\
Description: dyn (forge project voxel)\n\
Version: 0.3.0\n\
Requires: zlib\n\
Cflags: -I${{includedir}} -DDYN_SHARED -I/opt/glew/include -DGLEW_STATIC -fno-common\n\
Libs: -L${{libdir}} -ldyn -L/opt/glew/lib -lGLEW\n"
        )
    );
}

#[test]
fn a_package_needed_both_ways_is_public() {
    let f = fixture(
        r#"
[lib.stat]
sources = ["s.cpp"]
deps.public = ["zlib", "mid"]
[lib.mid]
sources = ["s.cpp"]
deps = ["zlib"]
[dependency.zlib]
kind = "system"
find = "zlib"
"#,
    );
    let mut project = load_unprepared(&f, "x86_64-linux");
    let zlib = index_of(&project, "zlib");
    project.prepared.insert(
        zlib,
        Prepared {
            pkg_config: Some("zlib".to_string()),
            ..Prepared::default()
        },
    );
    let text = pc_in(&project, "mid");
    assert!(text.contains("Requires.private: zlib\n"), "{text}");
    let text = pc_in(&project, "stat");
    assert!(text.contains("Requires: mid, zlib\n"), "{text}");
    assert!(!text.contains("Requires.private"), "{text}");
}

#[test]
fn a_header_only_external_dependency_passes_its_system_package_on() {
    let f = fixture(
        r#"
[lib.stat]
sources = ["s.cpp"]
deps = ["hdr"]
[dependency.hdr]
path = "vendor/h"
kind = "header-only"
deps = ["zlib"]
[dependency.zlib]
kind = "system"
find = "zlib"
"#,
    );
    f.touch("vendor/h/.keep");
    let mut project = load_unprepared(&f, "x86_64-linux");
    let zlib = index_of(&project, "zlib");
    project.prepared.insert(
        zlib,
        Prepared {
            pkg_config: Some("zlib".to_string()),
            ..Prepared::default()
        },
    );
    let text = pc_in(&project, "stat");
    assert!(text.contains("Requires.private: zlib\n"), "{text}");
}

#[test]
fn a_system_package_that_was_not_found_is_an_error() {
    let f = fixture(SYSTEM);
    let project = load_unprepared(&f, "x86_64-linux");
    let plan = plan_of(&project, &["stat"], "/opt/t");
    let e = pc_file(&project, &plan, &plan.libraries[0]).unwrap_err();
    assert!(matches!(e, InstallError::NotPrepared { .. }), "{e:?}");
    let e = e.to_string();
    assert!(e.contains("`glew`") && e.contains("`stat`"), "{e}");
}

// --------------------------------------------------------------- the prefix

#[test]
fn the_files_use_the_prefix_and_never_the_destdir() {
    let f = fixture("[lib.engine]\nsources = [\"s.cpp\"]\n");
    let project = load(&f, "x86_64-linux");
    let plan = plan(
        &project,
        &[],
        &InstallDirs {
            prefix: PathBuf::from("/usr"),
            destdir: Some(Path::new("/stage/pkg").to_path_buf()),
        },
    )
    .unwrap();
    let files = pc_files(&project, &plan).unwrap();
    assert_eq!(files.len(), 1);
    let (path, text) = &files[0];
    // Written below the destdir...
    assert!(path.starts_with("/stage/pkg"), "{}", path.display());
    // ...but saying where it will be.
    assert!(
        text.starts_with("prefix=/usr\nexec_prefix=${prefix}\n"),
        "{text}"
    );
    assert!(!text.contains("stage"), "{text}");
}

#[test]
fn a_prefix_with_a_space_or_a_backslash_is_written_so_pkg_config_reads_it_back() {
    let f = fixture("[lib.engine]\nsources = [\"s.cpp\"]\n");
    let project = load(&f, "x86_64-windows");
    let plan = plan_of(&project, &[], "C:\\Program Files\\T");
    let text = pc_file(&project, &plan, &plan.libraries[0]).unwrap();
    assert!(
        text.starts_with("prefix=C:/Program\\ Files/T\nexec_prefix=${prefix}\n"),
        "{text}"
    );
    let project = load(&f, "x86_64-linux");
    let plan = plan_of(&project, &[], "/opt/my dir");
    let text = pc_file(&project, &plan, &plan.libraries[0]).unwrap();
    assert!(text.starts_with("prefix=/opt/my\\ dir\n"), "{text}");
}

#[test]
fn the_text_is_the_same_every_time_whatever_the_manifest_order() {
    let forward = r#"
[lib.a]
sources = ["s.cpp"]
deps.public = ["c", "b"]
[lib.b]
sources = ["s.cpp"]
[lib.c]
sources = ["s.cpp"]
"#;
    let backward = r#"
[lib.c]
sources = ["s.cpp"]
[lib.b]
sources = ["s.cpp"]
[lib.a]
sources = ["s.cpp"]
deps.public = ["b", "c"]
"#;
    let one = pc(forward, "x86_64-linux", "a");
    assert_eq!(one, pc(backward, "x86_64-linux", "a"));
    assert_eq!(one, pc(forward, "x86_64-linux", "a"));
    assert!(one.contains("Requires: b, c\n"), "{one}");
}

#[test]
fn msvc_flags_are_written_as_they_are_but_defines_and_includes_stay_gnu_style() {
    // The build spells defines `/D` for MSVC; the file is read by `pkg-config`.
    let f = fixture(
        r#"
[lib.engine]
sources = ["s.cpp"]
defines.public = ["A=1"]
flags.public = ["/utf-8"]
"#,
    );
    let project = load(&f, "x86_64-windows");
    let plan = plan_of(&project, &[], "C:\\T");
    let text = pc_file(&project, &plan, &plan.libraries[0]).unwrap();
    assert!(
        text.contains("Cflags: -I${includedir} -DA=1 /utf-8\n"),
        "{text}"
    );
}
