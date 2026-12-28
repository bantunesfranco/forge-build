//! Maps the abstract per-unit settings (spec 6.4, 8, 8.1, 10.4) to concrete
//! compiler, linker and archiver arguments.
//!
//! The argument order is fixed in one place so command hashes stay stable.

use std::path::PathBuf;

use crate::config::{
    ConfigError,
    types::{Define, DepKind, Opt, Subsystem, Warnings},
    vocab::{Compiler, Os},
};
use crate::configure::{
    model::{
        Configured, ProfileScalars, RawArgs, Settings, TestEffective, TestUnit, Unit, UnitKind,
        effective, link_lang, linked_into_shared,
    },
    system_libs::SystemLib,
};
use crate::executor::path_arg;
use crate::lang::Lang;

fn msvc_like(compiler: Compiler) -> bool {
    matches!(compiler, Compiler::Msvc | Compiler::ClangCl)
}

/// The language standard as a compiler flag. Never a GNU-extension dialect.
pub fn std_flag(compiler: Compiler, lang: Lang, std: &str) -> Result<String, String> {
    let known: &[&str] = match lang {
        Lang::C => &["89", "99", "11", "17", "23"],
        Lang::Cxx => &["11", "14", "17", "20", "23"],
    };
    if !known.contains(&std) {
        return Err(format!(
            "unsupported {} standard `{std}`; expected one of: {}",
            lang.name(),
            known.join(", ")
        ));
    }
    if !msvc_like(compiler) {
        return Ok(match lang {
            Lang::C => format!("-std=c{std}"),
            Lang::Cxx => format!("-std=c++{std}"),
        });
    }
    match (lang, std) {
        (Lang::C, "11" | "17") => Ok(format!("/std:c{std}")),
        (Lang::C, "23") => Ok("/std:clatest".to_string()),
        (Lang::C, _) => Err(format!(
            "msvc's minimum is c11, so C standard `{std}` is not available"
        )),
        (Lang::Cxx, "23") => Ok("/std:c++latest".to_string()),
        (Lang::Cxx, "14" | "17" | "20") => Ok(format!("/std:c++{std}")),
        (Lang::Cxx, _) => Err(format!(
            "msvc's minimum is c++14, so C++ standard `{std}` is not available"
        )),
    }
}

/// Spec 6.4 table. `None` (unset) emits nothing.
fn warning_args(msvc: bool, warnings: Option<Warnings>) -> &'static [&'static str] {
    match (warnings, msvc) {
        (None, _) => &[],
        (Some(Warnings::Off), true) => &["/W0"],
        (Some(Warnings::Off), false) => &["-w"],
        (Some(Warnings::Default), true) => &["/W3"],
        (Some(Warnings::Default), false) => &[],
        (Some(Warnings::High), true) => &["/W4"],
        (Some(Warnings::High), false) => &["-Wall", "-Wextra"],
        (Some(Warnings::All), true) => &["/Wall"],
        (Some(Warnings::All), false) => &["-Wall", "-Wextra", "-Wpedantic"],
    }
}

/// Spec 8 `opt` table.
fn opt_args(msvc: bool, opt: Opt) -> &'static [&'static str] {
    match (opt, msvc) {
        (Opt::None, true) => &["/Od"],
        (Opt::None, false) => &["-O0"],
        (Opt::Size, true) => &["/O1"],
        (Opt::Size, false) => &["-Os"],
        (Opt::Speed, true) => &["/O2"],
        (Opt::Speed, false) => &["-O2"],
        (Opt::Max, true) => &["/O2", "/Ob3"],
        (Opt::Max, false) => &["-O3"],
    }
}

fn debug_arg(msvc: bool) -> &'static str {
    if msvc { "/Zi" } else { "-g" }
}

fn lto_args(compiler: Compiler) -> &'static [&'static str] {
    match compiler {
        Compiler::Gcc => &["-flto", "-ffat-lto-objects"],
        Compiler::Clang | Compiler::AppleClang | Compiler::ClangCl => &["-flto=thin"],
        Compiler::Msvc => &["/GL"],
    }
}

/// The CMake build type that matches a profile (also selects the MSVC runtime).
pub fn cmake_build_type(profile: &str, s: &ProfileScalars) -> &'static str {
    match profile {
        "debug" => "Debug",
        "release" => "Release",
        "relwithdebinfo" => "RelWithDebInfo",
        _ if s.opt == Opt::None => "Debug",
        _ if s.debug_info => "RelWithDebInfo",
        _ => "Release",
    }
}

fn runtime_arg(c: &Configured) -> &'static str {
    if cmake_build_type(&c.profile, &c.profile_scalars) == "Debug" {
        "/MDd"
    } else {
        "/MD"
    }
}

fn define_arg(msvc: bool, d: &Define) -> String {
    let prefix = if msvc { "/D" } else { "-D" };
    match &d.value {
        None => format!("{prefix}{}", d.name),
        Some(v) => format!("{prefix}{}={v}", d.name),
    }
}

fn owned(args: &[&str]) -> impl Iterator<Item = String> {
    args.iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .into_iter()
}

fn push_unique<T: PartialEq>(into: &mut Vec<T>, items: impl IntoIterator<Item = T>) {
    for item in items {
        if !into.contains(&item) {
            into.push(item);
        }
    }
}

/// The profile's defines for a dependency build; `asserts = false` always
/// means exactly one `NDEBUG`.
fn profile_defines(c: &Configured) -> Vec<Define> {
    let mut defines = c.profile_settings.defines.clone();
    if !c.profile_scalars.asserts && !defines.iter().any(|d| d.name == "NDEBUG") {
        defines.push(Define {
            name: "NDEBUG".to_string(),
            value: None,
        });
    }
    defines
}

/// `--target=<triple>` for the compilers that choose their target by flag
/// (clang, Apple clang, clang-cl), when the build is for a platform other than
/// the host's. gcc and MSVC get their cross compilers from the toolchain file.
pub fn target_arg(c: &Configured) -> Option<String> {
    match c.platform.compiler {
        Compiler::Clang | Compiler::AppleClang | Compiler::ClangCl => {
            c.cross_triple.as_ref().map(|t| format!("--target={t}"))
        }
        _ => None,
    }
}

/// `--sysroot=<dir>` for gcc, clang and Apple clang when the toolchain file
/// names a `sysroot`, cross build or not. MSVC-like compilers have no such
/// flag.
pub fn sysroot_arg(c: &Configured) -> Option<String> {
    if msvc_like(c.platform.compiler) {
        return None;
    }
    c.sysroot
        .as_ref()
        .map(|dir| format!("--sysroot={}", path_arg(dir)))
}

/// Compile arguments for a lib, a bin, or a `sources` dependency, in the one
/// fixed order that keeps command hashes stable.
pub fn compile_args(c: &Configured, unit: usize, lang: Lang) -> Result<Vec<String>, ConfigError> {
    let u = &c.units[unit];
    let own = match u.kind {
        UnitKind::Lib | UnitKind::SharedLib | UnitKind::Bin => true,
        UnitKind::Dep(DepKind::Sources) => false,
        UnitKind::InterfaceLib | UnitKind::Dep(_) => {
            return Err(ConfigError::invalid(
                &u.name,
                "internal error: this unit has no compile command (only libs, bins and `sources` dependencies are compiled)",
            ));
        }
    };
    let eff = effective(c, unit);
    compile_args_for(c, u, &eff.compile, own, position_independent(c, unit), lang)
}

/// [`compile_args`] for a test table: every file of it compiles with these
/// arguments. A test is a bin that is not in `units`, with what a scoped test
/// gets from its library already merged into `eff.compile`; nothing of a test
/// goes into a shared library.
pub fn test_compile_args(
    c: &Configured,
    test: &TestUnit,
    eff: &TestEffective,
    lang: Lang,
) -> Result<Vec<String>, ConfigError> {
    compile_args_for(c, &test.unit, &eff.compile, true, false, lang)
}

fn compile_args_for(
    c: &Configured,
    u: &Unit,
    compile: &Settings,
    own: bool,
    pic: bool,
    lang: Lang,
) -> Result<Vec<String>, ConfigError> {
    let compiler = c.platform.compiler;
    let msvc = msvc_like(compiler);
    let scalars = &c.profile_scalars;
    let mut args: Vec<String> = Vec::new();
    args.extend(target_arg(c));
    args.extend(sysroot_arg(c));

    let (key, std) = match lang {
        Lang::C => ("c", c.c_std.as_deref()),
        Lang::Cxx => ("cxx", c.cxx_std.as_deref()),
    };
    let std = std.ok_or_else(|| {
        ConfigError::at(
            key,
            "workspace",
            Some(key),
            format!(
                "no {} standard is set; add `{key} = \"<standard>\"` to [workspace]",
                lang.name()
            ),
        )
    })?;
    args.push(
        std_flag(compiler, lang, std)
            .map_err(|e| ConfigError::at(key, "workspace", Some(key), e))?,
    );
    if msvc && lang == Lang::Cxx {
        args.push("/permissive-".to_string());
        args.push("/EHsc".to_string());
    }
    if msvc {
        args.push(runtime_arg(c).to_string());
    }
    if own {
        args.extend(owned(warning_args(msvc, u.warnings)));
        if u.warnings_as_errors {
            args.push(if msvc { "/WX" } else { "-Werror" }.to_string());
        }
    }
    let opt = if own {
        u.opt.unwrap_or(scalars.opt)
    } else {
        scalars.opt
    };
    args.extend(owned(opt_args(msvc, opt)));
    if scalars.debug_info {
        args.push(debug_arg(msvc).to_string());
    }
    if scalars.lto {
        args.extend(owned(lto_args(compiler)));
    }
    // Code that goes into a shared library is position-independent (spec 6.5).
    if pic {
        args.push("-fPIC".to_string());
    }

    let mut defines: Vec<Define> = if own { Vec::new() } else { profile_defines(c) };
    push_unique(&mut defines, compile.defines.iter().cloned());
    args.extend(defines.iter().map(|d| define_arg(msvc, d)));

    let (system, plain): (Vec<_>, Vec<_>) = compile.include.iter().partition(|i| i.system);
    for inc in plain {
        let dir = path_arg(&inc.path);
        args.push(if msvc {
            format!("/I{dir}")
        } else {
            format!("-I{dir}")
        });
    }
    for (n, inc) in system.into_iter().enumerate() {
        let dir = path_arg(&inc.path);
        if msvc {
            if n == 0 {
                args.push("/external:W0".to_string());
            }
            args.push(format!("/external:I{dir}"));
        } else {
            args.push("-isystem".to_string());
            args.push(dir);
        }
    }

    args.extend(raw_flags(c, compile, own));
    Ok(args)
}

/// The manifest's `flags` as a compile gets them. A dependency (`own` is false)
/// does not have the profile's among its settings, so they are added here.
pub fn raw_flags(c: &Configured, compile: &Settings, own: bool) -> Vec<String> {
    let mut flags = if own {
        RawArgs::default()
    } else {
        c.profile_settings.flags.clone()
    };
    flags.append(&compile.flags);
    flags.to_vec()
}

/// Whether the unit's objects are compiled `-fPIC`: everything linked into a
/// shared library, on the targets that need the flag (not Windows, and only
/// for the compilers that spell it so).
pub fn position_independent(c: &Configured, unit: usize) -> bool {
    c.platform.os != Os::Windows && !msvc_like(c.platform.compiler) && linked_into_shared(c, unit)
}

/// What follows the object files on the link line. For MSVC every argument is
/// a linker option (the caller puts `/link` in front of them).
pub fn link_args(
    c: &Configured,
    unit: usize,
    artifact: &dyn Fn(usize) -> PathBuf,
    external_libs: &[PathBuf],
) -> Vec<String> {
    let eff = effective(c, unit);
    let u = &c.units[unit];
    let inputs = LinkInputs {
        units: &eff.link_units,
        system: &eff.link_system,
        flags: &eff.link_flags,
        external: external_libs,
        // `lib/` is one level up from `bin/`.
        run_depth: 1,
        lang: link_lang(c, &u.sources, &eff.link_units),
    };
    let mut args = link_args_for(c, Some(unit), &inputs, artifact);
    if c.platform.os == Os::Windows
        && u.kind == UnitKind::Bin
        && u.subsystem == Some(Subsystem::Windows)
    {
        args.extend(subsystem_args(c, &inputs));
    }
    args
}

/// [`link_args`] for one program of a test table: what follows its object
/// files. `depth` is the number of components of the program's name, which is
/// how many directories its file is below `build/<profile>/` (`scenes` is in
/// `test/`, `engine/unit/pool` in `test/engine/unit/`), so the run paths find
/// `lib/` from there. `lang` is the language whose program
/// links it.
pub fn test_link_args(
    c: &Configured,
    eff: &TestEffective,
    subsystem: Option<Subsystem>,
    artifact: &dyn Fn(usize) -> PathBuf,
    external_libs: &[PathBuf],
    depth: usize,
    lang: Lang,
) -> Vec<String> {
    let inputs = LinkInputs {
        units: &eff.link_units,
        system: &eff.link_system,
        flags: &eff.link_flags,
        external: external_libs,
        run_depth: depth,
        lang,
    };
    let mut args = link_args_for(c, None, &inputs, artifact);
    // A test is configured like a bin, so its `subsystem` applies like a bin's.
    if c.platform.os == Os::Windows && subsystem == Some(Subsystem::Windows) {
        args.extend(subsystem_args(c, &inputs));
    }
    args
}

/// What a link takes in, besides the object files.
struct LinkInputs<'a> {
    units: &'a [usize],
    system: &'a [SystemLib],
    flags: &'a [String],
    external: &'a [PathBuf],
    /// How many directories the program's directory is below the one that
    /// holds `lib/`.
    run_depth: usize,
    /// The language whose program links.
    lang: Lang,
}

/// `shared` is the unit whose link makes a shared library, if it is one.
fn link_args_for(
    c: &Configured,
    shared: Option<usize>,
    inputs: &LinkInputs,
    artifact: &dyn Fn(usize) -> PathBuf,
) -> Vec<String> {
    let compiler = c.platform.compiler;
    let msvc = msvc_like(compiler);
    let mut args: Vec<String> = Vec::new();
    // clang-cl's link line is all linker options (after `/link`), where the
    // triple does not belong: `build::command_for` puts it before `/link`.
    if !msvc {
        args.extend(target_arg(c));
        args.extend(sysroot_arg(c));
    }

    if let Some(unit) = shared {
        args.extend(shared_link_args(c, unit, inputs, artifact));
    }

    for lib in inputs.units {
        args.push(path_arg(&artifact(*lib)));
    }
    for lib in inputs.external {
        args.push(path_arg(lib));
    }
    for lib in inputs.system {
        match lib {
            SystemLib::Lib(n) if msvc => {
                if n.to_ascii_lowercase().ends_with(".lib") {
                    args.push(n.clone());
                } else {
                    args.push(format!("{n}.lib"));
                }
            }
            SystemLib::Lib(n) => args.push(format!("-l{n}")),
            // Frameworks exist only on macOS, which is never msvc-like.
            SystemLib::Framework(_) if msvc => {}
            SystemLib::Framework(f) => {
                args.push("-framework".to_string());
                args.push(f.clone());
            }
        }
    }
    args.extend(inputs.flags.iter().cloned());
    if c.profile_scalars.lto {
        if msvc {
            // clang-cl links bitcode with lld, which needs no flag.
            if compiler == Compiler::Msvc {
                args.push("/LTCG".to_string());
            }
        } else {
            args.extend(owned(lto_args(compiler)));
            // clang's LTO on Windows cannot use the MSVC linker.
            if compiler == Compiler::Clang && c.platform.os == Os::Windows {
                args.push("-fuse-ld=lld".to_string());
            }
        }
    }
    if msvc && c.profile_scalars.debug_info {
        args.push("/DEBUG".to_string());
    }
    // A program that reaches a shared library finds it from the build
    // directory (spec 6.5).
    if reaches_shared(c, inputs.units) {
        args.extend(run_path_args(c.platform.os, inputs.run_depth));
    }
    args
}

/// The Windows GUI subsystem of a `bin` with `subsystem = "windows"`.
fn subsystem_args(c: &Configured, inputs: &LinkInputs) -> Vec<String> {
    let args: &[&str] = if msvc_like(c.platform.compiler) {
        &["/SUBSYSTEM:WINDOWS", "/ENTRY:mainCRTStartup"]
    } else if c.clang_msvc(inputs.lang, inputs.flags) {
        // clang targeting windows-msvc ignores `-mwindows`.
        &["-Wl,/SUBSYSTEM:WINDOWS", "-Wl,/ENTRY:mainCRTStartup"]
    } else {
        &["-mwindows"]
    };
    owned(args).collect()
}

/// What makes the link produce a shared library: the library switch, its
/// identity inside the file, and on Windows the import library.
fn shared_link_args(
    c: &Configured,
    unit: usize,
    inputs: &LinkInputs,
    artifact: &dyn Fn(usize) -> PathBuf,
) -> Vec<String> {
    let u = &c.units[unit];
    if u.kind != UnitKind::SharedLib {
        return Vec::new();
    }
    let compiler = c.platform.compiler;
    let output = &u.output;
    match c.platform.os {
        Os::Windows => {
            let implib = path_arg(&artifact(unit));
            if msvc_like(compiler) {
                vec!["/DLL".to_string(), format!("/IMPLIB:{implib}")]
            } else if c.clang_msvc(inputs.lang, inputs.flags) {
                // The linker is link.exe or lld-link.
                vec!["-shared".to_string(), format!("-Wl,/IMPLIB:{implib}")]
            } else {
                vec!["-shared".to_string(), format!("-Wl,--out-implib,{implib}")]
            }
        }
        Os::Macos => vec![
            "-dynamiclib".to_string(),
            "-install_name".to_string(),
            format!("@rpath/lib{output}.dylib"),
        ],
        Os::Linux | Os::Bsd => vec!["-shared".to_string(), format!("-Wl,-soname,lib{output}.so")],
    }
}

fn reaches_shared(c: &Configured, link_units: &[usize]) -> bool {
    link_units
        .iter()
        .any(|&u| c.units[u].kind == UnitKind::SharedLib)
}

/// The run paths of spec 6.5, which are given literally (no shell is involved).
/// Windows finds a DLL next to the executable and needs none.
///
/// `depth` is how many directories up `lib/` is: 1 for a bin in `bin/`, more
/// for a test program in `test/<directories>/`.
fn run_path_args(os: Os, depth: usize) -> Vec<String> {
    let here = match os {
        Os::Windows => return Vec::new(),
        Os::Macos => "@loader_path",
        Os::Linux | Os::Bsd => "$ORIGIN",
    };
    let up = format!("{here}/{}lib", "../".repeat(depth));
    vec![format!("-Wl,-rpath,{up}"), format!("-Wl,-rpath,{here}")]
}

/// The static-library archiver. An explicit override always wins.
pub fn archiver(
    compiler: Compiler,
    os: Os,
    lto: bool,
    ar_override: Option<&str>,
) -> Result<String, String> {
    if let Some(ar) = ar_override {
        return Ok(ar.to_string());
    }
    Ok(if compiler == Compiler::ClangCl && lto {
        // lib.exe cannot read the bitcode objects of thin LTO.
        "llvm-lib"
    } else if msvc_like(compiler) {
        "lib.exe"
    } else if compiler == Compiler::Clang && os == Os::Windows {
        // Windows has no `ar`.
        "llvm-ar"
    } else if compiler == Compiler::Clang && os != Os::Macos && lto {
        // Thin-LTO bitcode objects need an archiver that understands them.
        "llvm-ar"
    } else {
        "ar"
    }
    .to_string())
}

/// Profile-derived arguments for a dependency that is built by its own build
/// system (`cmake`): opt, debug info, lto, runtime, profile defines and flags.
/// No standard and no warnings (spec 8.1, 10.4).
pub fn profile_args(c: &Configured, _lang: Lang) -> Vec<String> {
    let compiler = c.platform.compiler;
    let msvc = msvc_like(compiler);
    let scalars = &c.profile_scalars;
    let mut args: Vec<String> = Vec::new();
    args.extend(target_arg(c));
    args.extend(sysroot_arg(c));
    args.extend(owned(opt_args(msvc, scalars.opt)));
    if scalars.debug_info {
        args.push(debug_arg(msvc).to_string());
    }
    if scalars.lto {
        args.extend(owned(lto_args(compiler)));
    }
    if msvc {
        args.push(runtime_arg(c).to_string());
    }
    let mut defines = Vec::new();
    push_unique(&mut defines, profile_defines(c));
    args.extend(defines.iter().map(|d| define_arg(msvc, d)));
    args.extend(c.profile_settings.flags.to_vec());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        flat::parse_flat,
        schema::parse_manifest,
        vocab::{Arch, Platform},
    };
    use crate::configure::{configure, model::Invocation};
    use std::collections::BTreeMap;

    fn plat(os: Os, compiler: Compiler) -> Platform {
        Platform {
            os,
            arch: Arch::X86_64,
            compiler,
        }
    }

    fn linux(compiler: Compiler) -> Platform {
        plat(Os::Linux, compiler)
    }

    fn windows(compiler: Compiler) -> Platform {
        plat(Os::Windows, compiler)
    }

    /// Writes `files` (empty; a trailing `/` makes a directory) into a tempdir,
    /// parses `src`, and configures.
    fn build(src: &str, files: &[&str], platform: Platform, profile: Option<&str>) -> Configured {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        for f in files {
            let p = root.join(f);
            if f.ends_with('/') {
                std::fs::create_dir_all(&p).unwrap();
            } else {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, "").unwrap();
            }
        }
        let inv = Invocation {
            profile: profile.map(str::to_string),
            ..Invocation::default()
        };
        let m = parse_manifest(parse_flat(src).unwrap()).unwrap();
        configure(&m, &root, &inv, platform, &BTreeMap::new()).unwrap()
    }

    fn idx(c: &Configured, name: &str) -> usize {
        c.units.iter().position(|u| u.name == name).unwrap()
    }

    fn compile(c: &Configured, name: &str, lang: Lang) -> Vec<String> {
        compile_args(c, idx(c, name), lang).unwrap()
    }

    fn pos(args: &[String], what: &str) -> usize {
        args.iter()
            .position(|a| a == what)
            .unwrap_or_else(|| panic!("`{what}` not in {args:?}"))
    }

    fn count(args: &[String], what: &str) -> usize {
        args.iter().filter(|a| *a == what).count()
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// One lib with the given extra keys, and a `c` standard of 11, `cxx` of 20.
    fn warn_src(extra: &str) -> String {
        format!("[workspace]\nc = \"11\"\ncxx = \"20\"\n[lib.a]\nsources = [\"a.c\"]\n{extra}")
    }

    fn warn_args(compiler: Compiler, os: Os, extra: &str) -> Vec<String> {
        let c = build(&warn_src(extra), &["a.c"], plat(os, compiler), None);
        compile(&c, "a", Lang::Cxx)
    }

    #[test]
    fn warnings_table() {
        let w = |compiler, os, level: &str| {
            let a = warn_args(compiler, os, &format!("warnings = \"{level}\"\n"));
            a.into_iter()
                .filter(|x| x.starts_with("/W") || x.starts_with("-W") || x == "-w")
                .collect::<Vec<_>>()
        };
        let m = |l: &str| w(Compiler::Msvc, Os::Windows, l);
        let g = |l: &str| w(Compiler::Gcc, Os::Linux, l);
        assert_eq!(m("high"), ["/W4"]);
        assert_eq!(g("high"), ["-Wall", "-Wextra"]);
        assert_eq!(m("all"), ["/Wall"]);
        assert_eq!(
            w(Compiler::Clang, Os::Linux, "all"),
            ["-Wall", "-Wextra", "-Wpedantic"]
        );
        assert_eq!(m("default"), ["/W3"]);
        assert!(g("default").is_empty());
        assert_eq!(m("off"), ["/W0"]);
        assert_eq!(g("off"), ["-w"]);
        // Unset warnings emit nothing at all.
        let a = warn_args(Compiler::Msvc, Os::Windows, "");
        assert!(
            !a.iter().any(|x| x.starts_with("/W") && x != "/WX"),
            "{a:?}"
        );
        // warnings_as_errors
        let a = warn_args(Compiler::Msvc, Os::Windows, "warnings_as_errors = true\n");
        assert!(a.contains(&"/WX".to_string()));
        let a = warn_args(Compiler::Gcc, Os::Linux, "warnings_as_errors = true\n");
        assert!(a.contains(&"-Werror".to_string()));
    }

    #[test]
    fn opt_table() {
        let opt = |compiler, os, v: &str| {
            let a = warn_args(compiler, os, &format!("opt = \"{v}\"\n"));
            a.into_iter()
                .filter(|x| x.starts_with("-O") || x.starts_with("/O"))
                .collect::<Vec<_>>()
        };
        for (v, msvc, gnu) in [
            ("none", vec!["/Od"], "-O0"),
            ("size", vec!["/O1"], "-Os"),
            ("speed", vec!["/O2"], "-O2"),
            ("max", vec!["/O2", "/Ob3"], "-O3"),
        ] {
            assert_eq!(opt(Compiler::Msvc, Os::Windows, v), msvc, "{v}");
            assert_eq!(opt(Compiler::Gcc, Os::Linux, v), [gnu], "{v}");
            assert_eq!(opt(Compiler::Clang, Os::Linux, v), [gnu], "{v}");
        }
    }

    #[test]
    fn conformance_no_gnu_extensions() {
        assert_eq!(
            std_flag(Compiler::Gcc, Lang::Cxx, "20").unwrap(),
            "-std=c++20"
        );
        assert_eq!(
            std_flag(Compiler::Clang, Lang::C, "89").unwrap(),
            "-std=c89"
        );
        assert_eq!(std_flag(Compiler::Gcc, Lang::C, "23").unwrap(), "-std=c23");
        assert_eq!(
            std_flag(Compiler::Msvc, Lang::Cxx, "17").unwrap(),
            "/std:c++17"
        );
        assert_eq!(
            std_flag(Compiler::ClangCl, Lang::Cxx, "23").unwrap(),
            "/std:c++latest"
        );
        assert_eq!(std_flag(Compiler::Msvc, Lang::C, "11").unwrap(), "/std:c11");
        assert_eq!(std_flag(Compiler::Msvc, Lang::C, "17").unwrap(), "/std:c17");
        assert_eq!(
            std_flag(Compiler::Msvc, Lang::C, "23").unwrap(),
            "/std:clatest"
        );
        let e = std_flag(Compiler::Msvc, Lang::Cxx, "11").unwrap_err();
        assert!(e.contains("minimum is c++14"), "{e}");
        assert!(std_flag(Compiler::Msvc, Lang::C, "89").is_err());
        assert!(std_flag(Compiler::Msvc, Lang::C, "99").is_err());
        assert!(std_flag(Compiler::Gcc, Lang::C, "20").is_err());

        // MSVC C++ also gets /permissive- and /EHsc; the std flag comes first.
        let a = warn_args(Compiler::Msvc, Os::Windows, "");
        assert_eq!(&a[..3], ["/std:c++20", "/permissive-", "/EHsc"]);
        let c = build(&warn_src(""), &["a.c"], windows(Compiler::Msvc), None);
        let a = compile(&c, "a", Lang::C);
        assert_eq!(a[0], "/std:c11");
        assert!(!a.contains(&"/permissive-".to_string()) && !a.contains(&"/EHsc".to_string()));
    }

    #[test]
    fn missing_standard_names_the_workspace_key() {
        let src = "[lib.a]\nsources = [\"a.c\"]\n";
        let c = build(src, &["a.c"], linux(Compiler::Gcc), None);
        let e = compile_args(&c, idx(&c, "a"), Lang::Cxx)
            .unwrap_err()
            .to_string();
        assert!(e.contains("cxx"), "{e}");
        let e = compile_args(&c, idx(&c, "a"), Lang::C)
            .unwrap_err()
            .to_string();
        assert!(e.contains('c') && e.contains("workspace"), "{e}");
    }

    const DEP_SRC: &str = "
[workspace]
c = \"11\"
cxx = \"20\"
warnings = \"high\"
warnings_as_errors = true
[lib.a]
sources = [\"a.c\"]
deps = [\"d\"]
[dependency.d]
path = \"d\"
kind = \"sources\"
files = [\"x.c\"]
include.public = [\"inc\"]
defines = [\"DEP_PRIVATE\"]
";

    #[test]
    fn dependency_gets_no_warning_flags_even_with_werror_target() {
        for (platform, bad) in [
            (linux(Compiler::Gcc), ["-Wall", "-Wextra", "-Werror", "-w"]),
            (windows(Compiler::Msvc), ["/W4", "/WX", "/W0", "/W3"]),
        ] {
            let c = build(DEP_SRC, &["a.c", "d/x.c", "d/inc/"], platform, None);
            let d = compile(&c, "d", Lang::C);
            for b in bad {
                assert!(!d.contains(&b.to_string()), "{b} in {d:?}");
            }
            // The target itself still gets them.
            let a = compile(&c, "a", Lang::C);
            assert!(a.contains(&bad[0].to_string()) || a.contains(&bad[2].to_string()));
        }
        // The dependency follows the profile for opt/debug and its own defines.
        let c = build(
            DEP_SRC,
            &["a.c", "d/x.c", "d/inc/"],
            linux(Compiler::Gcc),
            None,
        );
        let d = compile(&c, "d", Lang::C);
        assert!(d.contains(&"-O0".to_string()) && d.contains(&"-g".to_string()));
        assert!(d.contains(&"-DDEP_PRIVATE".to_string()));
    }

    #[test]
    fn calling_for_non_compilable_units_is_an_error() {
        let src = "
[workspace]
c = \"11\"
[lib.h]
include.public = [\"inc\"]
[dependency.hdr]
path = \"hdr\"
kind = \"header-only\"
[bin.m]
sources = [\"m.c\"]
deps = [\"h\", \"hdr\"]
";
        let c = build(src, &["m.c", "hdr/", "inc/"], linux(Compiler::Gcc), None);
        assert!(compile_args(&c, idx(&c, "h"), Lang::C).is_err());
        assert!(compile_args(&c, idx(&c, "hdr"), Lang::C).is_err());
        assert!(compile_args(&c, idx(&c, "m"), Lang::C).is_ok());
    }

    #[test]
    fn system_includes_for_dependencies() {
        let files = ["a.c", "d/x.c", "d/inc/", "d/inc2/", "own/"];
        let src = "
[workspace]
c = \"11\"
[lib.a]
sources = [\"a.c\"]
include = [\"own\"]
deps = [\"d\"]
[dependency.d]
path = \"d\"
kind = \"sources\"
files = [\"x.c\"]
include.public = [\"inc\", \"inc2\"]
";
        let c = build(src, &files, linux(Compiler::Gcc), None);
        let a = compile(&c, "a", Lang::C);
        let own = pos(&a, "-Iown");
        let sys = pos(&a, "-isystem");
        assert!(own < sys, "{a:?}");
        assert_eq!(a[sys + 1], "d/inc");
        assert_eq!(a[sys + 2], "-isystem");
        assert_eq!(a[sys + 3], "d/inc2");

        let c = build(src, &files, windows(Compiler::Msvc), None);
        let a = compile(&c, "a", Lang::C);
        assert_eq!(count(&a, "/external:W0"), 1, "{a:?}");
        let first = pos(&a, "/external:Id/inc");
        assert_eq!(a[first - 1], "/external:W0");
        assert_eq!(a[first + 1], "/external:Id/inc2");
        assert!(pos(&a, "/Iown") < first);

        // No system include, no /external:W0.
        let c = build(&warn_src(""), &["a.c"], windows(Compiler::Msvc), None);
        assert_eq!(count(&compile(&c, "a", Lang::C), "/external:W0"), 0);
    }

    #[test]
    fn header_only_follows_consumer_opt() {
        let src = "
[workspace]
c = \"11\"
[lib.h]
include.public = [\"inc\"]
opt = \"none\"
[bin.m]
sources = [\"m.c\"]
deps = [\"h\"]
opt = \"max\"
";
        let c = build(src, &["m.c", "inc/"], linux(Compiler::Gcc), None);
        let a = compile(&c, "m", Lang::C);
        assert!(a.contains(&"-O3".to_string()), "{a:?}");
        assert!(!a.contains(&"-O0".to_string()));
        assert!(a.contains(&"-Iinc".to_string()));
    }

    #[test]
    fn asserts_false_defines_ndebug_once() {
        let src = "
[workspace]
c = \"11\"
[lib.a]
sources = [\"a.c\"]
defines = [\"NDEBUG\"]
deps = [\"d\"]
[dependency.d]
path = \"d\"
kind = \"sources\"
files = [\"x.c\"]
[profile.release]
defines = [\"NDEBUG\"]
";
        let files = ["a.c", "d/x.c"];
        for platform in [linux(Compiler::Gcc), windows(Compiler::Msvc)] {
            let c = build(src, &files, platform, Some("release"));
            let flag = if platform.compiler == Compiler::Msvc {
                "/DNDEBUG"
            } else {
                "-DNDEBUG"
            };
            assert_eq!(count(&compile(&c, "a", Lang::C), flag), 1);
            assert_eq!(count(&compile(&c, "d", Lang::C), flag), 1);
            assert_eq!(count(&profile_args(&c, Lang::C), flag), 1);
        }
        // Debug has asserts on: no NDEBUG anywhere.
        let c = build(
            src.replace("defines = [\"NDEBUG\"]", "").as_str(),
            &files,
            linux(Compiler::Gcc),
            None,
        );
        assert_eq!(count(&compile(&c, "d", Lang::C), "-DNDEBUG"), 0);
        assert_eq!(count(&profile_args(&c, Lang::C), "-DNDEBUG"), 0);
    }

    #[test]
    fn archiver_selection_for_lto() {
        assert_eq!(
            archiver(Compiler::Clang, Os::Linux, true, None).unwrap(),
            "llvm-ar"
        );
        assert_eq!(
            archiver(Compiler::Gcc, Os::Linux, true, None).unwrap(),
            "ar"
        );
        assert_eq!(
            archiver(Compiler::AppleClang, Os::Macos, true, None).unwrap(),
            "ar"
        );
        assert_eq!(
            archiver(Compiler::Clang, Os::Macos, true, None).unwrap(),
            "ar"
        );
        assert_eq!(
            archiver(Compiler::Clang, Os::Linux, false, None).unwrap(),
            "ar"
        );
        assert_eq!(
            archiver(Compiler::Msvc, Os::Windows, true, None).unwrap(),
            "lib.exe"
        );
        assert_eq!(
            archiver(Compiler::ClangCl, Os::Windows, false, None).unwrap(),
            "lib.exe"
        );
        assert_eq!(
            archiver(Compiler::ClangCl, Os::Windows, true, None).unwrap(),
            "llvm-lib"
        );
        for lto in [false, true] {
            assert_eq!(
                archiver(Compiler::Clang, Os::Windows, lto, None).unwrap(),
                "llvm-ar"
            );
            assert_eq!(
                archiver(Compiler::Gcc, Os::Windows, lto, None).unwrap(),
                "ar"
            );
        }
        assert_eq!(
            archiver(Compiler::Clang, Os::Windows, true, Some("my-ar")).unwrap(),
            "my-ar"
        );
        assert_eq!(
            archiver(Compiler::ClangCl, Os::Windows, true, Some("my-lib")).unwrap(),
            "my-lib"
        );
        assert_eq!(
            archiver(Compiler::Clang, Os::Linux, true, Some("my-ar")).unwrap(),
            "my-ar"
        );
        assert_eq!(
            archiver(Compiler::Msvc, Os::Windows, false, Some("my-lib")).unwrap(),
            "my-lib"
        );
    }

    #[test]
    fn lto_and_debug_flags() {
        let src = "[workspace]\nc = \"11\"\n[lib.a]\nsources = [\"a.c\"]\n";
        for (compiler, os, lto) in [
            (Compiler::Gcc, Os::Linux, vec!["-flto", "-ffat-lto-objects"]),
            (Compiler::Clang, Os::Linux, vec!["-flto=thin"]),
            (Compiler::AppleClang, Os::Macos, vec!["-flto=thin"]),
            (Compiler::Msvc, Os::Windows, vec!["/GL"]),
            (Compiler::ClangCl, Os::Windows, vec!["-flto=thin"]),
        ] {
            let c = build(src, &["a.c"], plat(os, compiler), Some("release"));
            let a = compile(&c, "a", Lang::C);
            for f in &lto {
                assert!(a.contains(&f.to_string()), "{compiler:?}: {a:?}");
            }
            let c = build(src, &["a.c"], plat(os, compiler), Some("debug"));
            let a = compile(&c, "a", Lang::C);
            assert!(!a.iter().any(|x| x.contains("lto") || x == "/GL"));
        }
        let c = build(src, &["a.c"], linux(Compiler::Gcc), None);
        assert!(compile(&c, "a", Lang::C).contains(&"-g".to_string()));
        let c = build(src, &["a.c"], windows(Compiler::Msvc), None);
        assert!(compile(&c, "a", Lang::C).contains(&"/Zi".to_string()));
        let c = build(src, &["a.c"], windows(Compiler::Msvc), Some("release"));
        assert!(!compile(&c, "a", Lang::C).contains(&"/Zi".to_string()));
    }

    #[test]
    fn msvc_runtime_follows_build_type() {
        let src = DEP_SRC;
        let files = ["a.c", "d/x.c", "d/inc/"];
        let c = build(src, &files, windows(Compiler::Msvc), None);
        for n in ["a", "d"] {
            let a = compile(&c, n, Lang::C);
            assert!(a.contains(&"/MDd".to_string()) && !a.contains(&"/MD".to_string()));
        }
        assert!(profile_args(&c, Lang::C).contains(&"/MDd".to_string()));
        let c = build(src, &files, windows(Compiler::Msvc), Some("release"));
        for n in ["a", "d"] {
            let a = compile(&c, n, Lang::C);
            assert!(a.contains(&"/MD".to_string()) && !a.contains(&"/MDd".to_string()));
        }
        // Not on gnu.
        let c = build(src, &files, linux(Compiler::Gcc), None);
        assert!(
            !compile(&c, "a", Lang::C)
                .iter()
                .any(|a| a.starts_with("/M"))
        );
    }

    #[test]
    fn cmake_build_type_rules() {
        let s = |opt, debug_info| ProfileScalars {
            opt,
            debug_info,
            asserts: true,
            lto: false,
        };
        use crate::config::types::Opt;
        assert_eq!(cmake_build_type("debug", &s(Opt::Max, false)), "Debug");
        assert_eq!(cmake_build_type("release", &s(Opt::None, true)), "Release");
        assert_eq!(
            cmake_build_type("relwithdebinfo", &s(Opt::None, false)),
            "RelWithDebInfo"
        );
        assert_eq!(cmake_build_type("fast", &s(Opt::None, false)), "Debug");
        assert_eq!(
            cmake_build_type("fast", &s(Opt::Max, true)),
            "RelWithDebInfo"
        );
        assert_eq!(cmake_build_type("fast", &s(Opt::Size, false)), "Release");
    }

    #[test]
    fn profile_args_for_cmake_deps() {
        let src = "
[workspace]
c = \"11\"
warnings = \"high\"
[profile.release]
flags = [\"-fno-plt\"]
defines = [\"P=1\"]
[lib.a]
sources = [\"a.c\"]
";
        let c = build(src, &["a.c"], linux(Compiler::Gcc), Some("release"));
        let a = profile_args(&c, Lang::C);
        assert_eq!(
            a,
            strs(&[
                "-O3",
                "-flto",
                "-ffat-lto-objects",
                "-DP=1",
                "-DNDEBUG",
                "-fno-plt"
            ])
        );
        let c = build(src, &["a.c"], windows(Compiler::Msvc), None);
        let a = profile_args(&c, Lang::Cxx);
        assert_eq!(a, strs(&["/Od", "/Zi", "/MDd"]));
        // No std, no warnings, ever.
        assert!(!a.iter().any(|x| x.contains("std") || x.starts_with("/W")));
    }

    /// bin `m` -> lib `a` -> lib `b`, plus system libs and link flags.
    fn link_fixture(platform: Platform, bin_extra: &str) -> Configured {
        let src = format!(
            "
[workspace]
c = \"11\"
[lib.b]
sources = [\"b.c\"]
system = [\"math\"]
[lib.a]
sources = [\"a.c\"]
deps = [\"b\"]
link_flags = [\"LFLAG\"]
[bin.m]
sources = [\"m.c\"]
deps = [\"a\"]
system = [\"opengl\"]
{bin_extra}"
        );
        build(&src, &["a.c", "b.c", "m.c"], platform, None)
    }

    fn artifact_of(c: &Configured) -> impl Fn(usize) -> PathBuf + '_ {
        move |u| PathBuf::from(format!("out/{}.a", c.units[u].name))
    }

    #[test]
    fn shared_lib_macros_reach_the_right_compiles() {
        let src = "[workspace]\ncxx = \"17\"\n[lib.my-lib]\nkind = \"shared\"\nsources = [\"a.cpp\"]\n[lib.st]\nsources = [\"s.cpp\"]\n[bin.app]\nsources = [\"m.cpp\"]\ndeps = [\"my-lib\", \"st\"]\n";
        let files = ["a.cpp", "s.cpp", "m.cpp"];
        for platform in [linux(Compiler::Gcc), windows(Compiler::Msvc)] {
            let c = build(src, &files, platform, None);
            let flag = |name: &str| {
                if platform.compiler == Compiler::Msvc {
                    format!("/D{name}")
                } else {
                    format!("-D{name}")
                }
            };
            let own = compile(&c, "my-lib", Lang::Cxx);
            assert_eq!(count(&own, &flag("MY_LIB_SHARED")), 1, "{own:?}");
            assert_eq!(count(&own, &flag("MY_LIB_BUILDING")), 1, "{own:?}");
            let consumer = compile(&c, "app", Lang::Cxx);
            assert_eq!(count(&consumer, &flag("MY_LIB_SHARED")), 1, "{consumer:?}");
            assert_eq!(
                count(&consumer, &flag("MY_LIB_BUILDING")),
                0,
                "{consumer:?}"
            );
            let st = compile(&c, "st", Lang::Cxx);
            assert!(
                !st.iter()
                    .any(|a| a.contains("ST_SHARED") || a.contains("ST_BUILDING")),
                "{st:?}"
            );
        }
    }

    #[test]
    fn link_order_consumer_first() {
        let c = link_fixture(linux(Compiler::Gcc), "");
        let ext = [PathBuf::from("ext/libz.a")];
        let args = link_args(&c, idx(&c, "m"), &artifact_of(&c), &ext);
        assert_eq!(
            args,
            strs(&["out/a.a", "out/b.a", "ext/libz.a", "-lGL", "-lm", "LFLAG"])
        );
    }

    #[test]
    fn link_order_msvc_is_all_linker_options() {
        let c = link_fixture(windows(Compiler::Msvc), "");
        let args = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
        assert_eq!(
            args,
            strs(&["out/a.a", "out/b.a", "opengl32.lib", "LFLAG", "/DEBUG"])
        );
    }

    #[test]
    fn clang_lto_on_windows_uses_lld() {
        let src = "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\n";
        let link = |platform, profile| {
            let c = build(src, &["m.c"], platform, Some(profile));
            link_args(&c, idx(&c, "m"), &artifact_of(&c), &[])
        };
        let lld = "-fuse-ld=lld".to_string();
        assert_eq!(
            link(windows(Compiler::Clang), "release"),
            strs(&["-flto=thin", "-fuse-ld=lld"])
        );
        // not on linux, not without lto, not for other compilers
        assert!(!link(linux(Compiler::Clang), "release").contains(&lld));
        assert!(!link(windows(Compiler::Clang), "debug").contains(&lld));
        assert!(!link(windows(Compiler::Gcc), "release").contains(&lld));
    }

    #[test]
    fn clang_cl_lto_link_has_no_ltcg() {
        let src = "[workspace]
c = \"11\"
[bin.m]
sources = [\"m.c\"]
";
        let link = |compiler| {
            let c = build(src, &["m.c"], windows(compiler), Some("release"));
            link_args(&c, idx(&c, "m"), &artifact_of(&c), &[])
        };
        assert_eq!(link(Compiler::ClangCl), Vec::<String>::new());
        assert_eq!(link(Compiler::Msvc), strs(&["/LTCG"]));
    }

    #[test]
    fn link_lto_debug_and_frameworks() {
        let c2 = build(
            "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\n",
            &["m.c"],
            linux(Compiler::Clang),
            Some("release"),
        );
        let a = link_args(&c2, idx(&c2, "m"), &artifact_of(&c2), &[]);
        assert_eq!(a, strs(&["-flto=thin"]));
        let c3 = build(
            "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\n",
            &["m.c"],
            windows(Compiler::Msvc),
            Some("release"),
        );
        assert_eq!(
            link_args(&c3, idx(&c3, "m"), &artifact_of(&c3), &[]),
            strs(&["/LTCG"])
        );
        // relwithdebinfo: both
        let c4 = build(
            "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\n",
            &["m.c"],
            windows(Compiler::Msvc),
            Some("relwithdebinfo"),
        );
        assert_eq!(
            link_args(&c4, idx(&c4, "m"), &artifact_of(&c4), &[]),
            strs(&["/DEBUG"])
        );
        // macOS window system library is a framework: two args.
        let c5 = build(
            "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\nsystem = [\"opengl\"]\n",
            &["m.c"],
            plat(Os::Macos, Compiler::AppleClang),
            None,
        );
        assert_eq!(
            link_args(&c5, idx(&c5, "m"), &artifact_of(&c5), &[]),
            strs(&["-framework", "OpenGL"])
        );
    }

    #[test]
    fn cross_triple_only_for_the_clang_family() {
        let src = "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\n";
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        std::fs::write(root.join("m.c"), "").unwrap();
        let m = parse_manifest(parse_flat(src).unwrap()).unwrap();
        let cross = |platform: Platform| {
            let mut c = configure(
                &m,
                &root,
                &Invocation::default(),
                platform,
                &BTreeMap::new(),
            )
            .unwrap();
            c.cross_triple = Some("TRIPLE".to_string());
            c
        };
        let want = "--target=TRIPLE".to_string();
        for (platform, expect) in [
            (linux(Compiler::Clang), true),
            (windows(Compiler::ClangCl), true),
            (linux(Compiler::Gcc), false),
            (plat(Os::Macos, Compiler::AppleClang), true),
            (windows(Compiler::Msvc), false),
        ] {
            let c = cross(platform);
            let m = idx(&c, "m");
            let compile = compile_args(&c, m, Lang::C).unwrap();
            let link = link_args(&c, m, &artifact_of(&c), &[]);
            let profile = profile_args(&c, Lang::C);
            assert_eq!(compile.contains(&want), expect, "{platform:?}: {compile:?}");
            assert_eq!(profile.contains(&want), expect, "{platform:?}: {profile:?}");
            // clang-cl's link line is linker options: the triple goes before `/link`.
            let in_link = expect && platform.compiler != Compiler::ClangCl;
            assert_eq!(link.contains(&want), in_link, "{platform:?}: {link:?}");
            assert_eq!(target_arg(&c).is_some(), expect);
        }
        // Not cross-compiling: nothing, even for clang.
        let mut c = cross(linux(Compiler::Clang));
        c.cross_triple = None;
        assert!(target_arg(&c).is_none());
    }

    #[test]
    fn sysroot_is_passed_to_gcc_and_the_clang_family_but_not_msvc() {
        let src = "[workspace]\nc = \"11\"\n[bin.m]\nsources = [\"m.c\"]\n";
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        std::fs::write(root.join("m.c"), "").unwrap();
        let m = parse_manifest(parse_flat(src).unwrap()).unwrap();
        let with_sysroot = |platform: Platform| {
            let mut c = configure(
                &m,
                &root,
                &Invocation::default(),
                platform,
                &BTreeMap::new(),
            )
            .unwrap();
            c.sysroot = Some(PathBuf::from("/opt/sysroot"));
            c
        };
        let want = "--sysroot=/opt/sysroot".to_string();
        for (platform, expect) in [
            (linux(Compiler::Gcc), true),
            (linux(Compiler::Clang), true),
            (plat(Os::Macos, Compiler::AppleClang), true),
            (windows(Compiler::Msvc), false),
            (windows(Compiler::ClangCl), false),
        ] {
            let c = with_sysroot(platform);
            let m = idx(&c, "m");
            let compile = compile_args(&c, m, Lang::C).unwrap();
            let link = link_args(&c, m, &artifact_of(&c), &[]);
            let profile = profile_args(&c, Lang::C);
            assert_eq!(compile.contains(&want), expect, "{platform:?}: {compile:?}");
            assert_eq!(link.contains(&want), expect, "{platform:?}: {link:?}");
            assert_eq!(profile.contains(&want), expect, "{platform:?}: {profile:?}");
        }
        // No sysroot, no flag.
        let mut c = with_sysroot(linux(Compiler::Gcc));
        c.sysroot = None;
        let m = idx(&c, "m");
        assert!(
            !compile_args(&c, m, Lang::C)
                .unwrap()
                .iter()
                .any(|a| a.starts_with("--sysroot"))
        );
    }

    #[test]
    fn a_test_programs_subsystem_follows_the_bin_rules() {
        let src = |extra: &str| format!("[test.t]\nsources = [\"t.c\"]\n{extra}");
        let args = |platform: Platform, extra: &str| {
            let c = build(&src(extra), &["t.c"], platform, None);
            let t = &c.tests[0];
            let eff = crate::configure::model::test_effective(&c, t);
            test_link_args(
                &c,
                &eff,
                t.unit.subsystem,
                &artifact_of(&c),
                &[],
                1,
                Lang::Cxx,
            )
        };
        let gui = "subsystem = \"windows\"\n";
        let a = args(windows(Compiler::Msvc), gui);
        assert_eq!(
            &a[a.len() - 2..],
            ["/SUBSYSTEM:WINDOWS", "/ENTRY:mainCRTStartup"]
        );
        let a = args(windows(Compiler::Gcc), gui);
        assert_eq!(a.last().unwrap(), "-mwindows");
        // Ignored elsewhere, and the console subsystem adds nothing.
        for (p, extra) in [
            (linux(Compiler::Gcc), gui),
            (plat(Os::Macos, Compiler::AppleClang), gui),
            (windows(Compiler::Msvc), "subsystem = \"console\"\n"),
            (windows(Compiler::Msvc), ""),
        ] {
            let a = args(p, extra);
            assert!(
                !a.iter().any(|x| x.contains("indows")
                    || x.contains("ENTRY")
                    || x.contains("SUBSYSTEM")),
                "{a:?}"
            );
        }
    }

    #[test]
    fn subsystem_only_on_windows() {
        let extra = "subsystem = \"windows\"\n";
        let c = link_fixture(windows(Compiler::Msvc), extra);
        let a = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
        assert_eq!(
            &a[a.len() - 2..],
            ["/SUBSYSTEM:WINDOWS", "/ENTRY:mainCRTStartup"]
        );
        let c = link_fixture(windows(Compiler::Gcc), extra);
        let a = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
        assert_eq!(a.last().unwrap(), "-mwindows");
        let c = link_fixture(windows(Compiler::ClangCl), extra);
        let a = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
        assert!(a.contains(&"/SUBSYSTEM:WINDOWS".to_string()));
        // clang on Windows targets windows-msvc, where `-mwindows` does nothing.
        let c = link_fixture(windows(Compiler::Clang), extra);
        let a = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
        assert_eq!(
            &a[a.len() - 2..],
            ["-Wl,/SUBSYSTEM:WINDOWS", "-Wl,/ENTRY:mainCRTStartup"]
        );
        assert!(!a.contains(&"-mwindows".to_string()), "{a:?}");
        // Ignored elsewhere.
        for p in [linux(Compiler::Gcc), plat(Os::Macos, Compiler::AppleClang)] {
            let c = link_fixture(p, extra);
            let a = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
            assert!(
                !a.iter()
                    .any(|x| x.contains("indows") || x.contains("ENTRY")),
                "{a:?}"
            );
        }
        // Console subsystem and libs never get one.
        let c = link_fixture(windows(Compiler::Msvc), "subsystem = \"console\"\n");
        let a = link_args(&c, idx(&c, "m"), &artifact_of(&c), &[]);
        assert!(!a.iter().any(|x| x.starts_with("/SUBSYSTEM")));
    }

    /// A bin `m` that uses shared lib `s`, which uses static lib `a` (system
    /// lib `m`, link flag `AFLAG`). `st` is a static lib that only `m` uses.
    /// `bin_extra` goes into the bin's table; `bin_deps` is its `deps`.
    fn shared_fixture(platform: Platform, bin_deps: &str, bin_extra: &str) -> Configured {
        let src = format!(
            "
[workspace]
c = \"11\"
[lib.a]
sources = [\"a.c\"]
system = [\"math\"]
link_flags = [\"AFLAG\"]
[lib.s]
kind = \"shared\"
sources = [\"s.c\"]
deps = [\"a\"]
[lib.st]
sources = [\"t.c\"]
[bin.m]
sources = [\"m.c\"]
deps = [{bin_deps}]
{bin_extra}"
        );
        build(&src, &["a.c", "s.c", "t.c", "m.c"], platform, None)
    }

    /// The link arguments of unit `name`, with the library files the project
    /// would name: the import library of a shared library on Windows.
    fn shared_link(c: &Configured, name: &str) -> Vec<String> {
        let windows = c.platform.os == Os::Windows;
        let artifact = |u: usize| {
            let n = &c.units[u].name;
            PathBuf::from(match (c.units[u].kind, windows) {
                (UnitKind::SharedLib, true) => format!("lib/{n}.lib"),
                (UnitKind::SharedLib, false) => format!("lib/lib{n}.so"),
                _ => format!("lib/lib{n}.a"),
            })
        };
        link_args(c, idx(c, name), &artifact, &[])
    }

    #[test]
    fn a_shared_library_link_makes_a_dll_with_an_import_library() {
        let link = |compiler| shared_link(&shared_fixture(windows(compiler), "", ""), "s");
        for compiler in [Compiler::Msvc, Compiler::ClangCl] {
            assert_eq!(
                link(compiler),
                strs(&["/DLL", "/IMPLIB:lib/s.lib", "lib/liba.a", "AFLAG", "/DEBUG"]),
                "{compiler:?}"
            );
        }
        // clang on Windows targets windows-msvc: the options go to the MSVC linker.
        let clang = link(Compiler::Clang);
        assert_eq!(
            &clang[..2],
            ["-shared", "-Wl,/IMPLIB:lib/s.lib"],
            "{clang:?}"
        );
        // gcc on Windows is mingw-style.
        let gcc = link(Compiler::Gcc);
        assert_eq!(
            &gcc[..2],
            ["-shared", "-Wl,--out-implib,lib/s.lib"],
            "{gcc:?}"
        );
    }

    #[test]
    fn a_shared_library_link_sets_its_soname_or_install_name() {
        for os in [Os::Linux, Os::Bsd] {
            for compiler in [Compiler::Gcc, Compiler::Clang] {
                let l = shared_link(&shared_fixture(plat(os, compiler), "", ""), "s");
                assert_eq!(&l[..2], ["-shared", "-Wl,-soname,libs.so"], "{l:?}");
                // It reaches no shared library, so there is no run path.
                assert!(!l.iter().any(|x| x.contains("rpath")), "{l:?}");
            }
        }
        let c = shared_fixture(plat(Os::Macos, Compiler::AppleClang), "", "");
        let mac = shared_link(&c, "s");
        assert_eq!(
            &mac[..3],
            ["-dynamiclib", "-install_name", "@rpath/libs.dylib"],
            "{mac:?}"
        );
        // Its own link takes what is inside it.
        assert!(mac.contains(&"lib/liba.a".to_string()), "{mac:?}");
        assert!(mac.contains(&"AFLAG".to_string()), "{mac:?}");
        let linux = shared_link(&shared_fixture(linux(Compiler::Gcc), "", ""), "s");
        assert!(linux.contains(&"-lm".to_string()), "{linux:?}");
    }

    #[test]
    fn soname_and_install_name_use_the_output_name() {
        let src = "[workspace]\nc = \"11\"\n[lib.s]\nkind = \"shared\"\noutput = \"other\"\nsources = [\"s.c\"]\n";
        let c = build(src, &["s.c"], linux(Compiler::Gcc), None);
        assert_eq!(
            shared_link(&c, "s"),
            strs(&["-shared", "-Wl,-soname,libother.so"])
        );
        let c = build(src, &["s.c"], plat(Os::Macos, Compiler::AppleClang), None);
        assert_eq!(
            shared_link(&c, "s"),
            strs(&["-dynamiclib", "-install_name", "@rpath/libother.dylib"])
        );
    }

    #[test]
    fn a_consumer_links_the_shared_library_and_gets_run_paths() {
        let origin = ["-Wl,-rpath,$ORIGIN/../lib", "-Wl,-rpath,$ORIGIN"];
        for (os, compiler) in [
            (Os::Linux, Compiler::Gcc),
            (Os::Linux, Compiler::Clang),
            (Os::Bsd, Compiler::Clang),
        ] {
            let c = shared_fixture(plat(os, compiler), "\"s\", \"st\"", "");
            let l = shared_link(&c, "m");
            // Both libraries, in some order, then the run paths.
            let (libs, paths) = l.split_at(2);
            assert!(libs.contains(&"lib/libs.so".to_string()), "{l:?}");
            assert!(libs.contains(&"lib/libst.a".to_string()), "{l:?}");
            assert_eq!(paths, origin, "{l:?}");
        }
        let c = shared_fixture(plat(Os::Macos, Compiler::AppleClang), "\"s\", \"st\"", "");
        let l = shared_link(&c, "m");
        assert_eq!(
            &l[2..],
            ["-Wl,-rpath,@loader_path/../lib", "-Wl,-rpath,@loader_path"],
            "{l:?}"
        );
        assert!(l.contains(&"lib/libs.so".to_string()), "{l:?}");
        // Windows finds the DLL next to the program: the import library is all it names.
        for compiler in [Compiler::Msvc, Compiler::ClangCl] {
            let c = shared_fixture(windows(compiler), "\"s\", \"st\"", "");
            let l = shared_link(&c, "m");
            assert!(l.contains(&"lib/s.lib".to_string()), "{l:?}");
            assert!(l.contains(&"lib/libst.a".to_string()), "{l:?}");
            assert!(!l.iter().any(|x| x.contains("rpath")), "{l:?}");
        }
    }

    #[test]
    fn a_shared_library_that_reaches_a_shared_library_gets_run_paths_too() {
        let src = "[workspace]\nc = \"11\"\n[lib.inner]\nkind = \"shared\"\nsources = [\"i.c\"]\n[lib.outer]\nkind = \"shared\"\nsources = [\"o.c\"]\ndeps = [\"inner\"]\n[bin.m]\nsources = [\"m.c\"]\ndeps = [\"outer\"]\n";
        let c = build(src, &["i.c", "o.c", "m.c"], linux(Compiler::Gcc), None);
        let outer = shared_link(&c, "outer");
        assert_eq!(
            outer,
            strs(&[
                "-shared",
                "-Wl,-soname,libouter.so",
                "lib/libinner.so",
                "-Wl,-rpath,$ORIGIN/../lib",
                "-Wl,-rpath,$ORIGIN"
            ])
        );
        // The bin links the outer one only: the inner one is behind it.
        let bin = shared_link(&c, "m");
        assert_eq!(
            bin,
            strs(&[
                "lib/libouter.so",
                "-Wl,-rpath,$ORIGIN/../lib",
                "-Wl,-rpath,$ORIGIN"
            ])
        );
    }

    #[test]
    fn a_program_without_a_shared_library_has_no_run_path() {
        let src = "[workspace]\nc = \"11\"\n[lib.a]\nsources = [\"a.c\"]\n[bin.m]\nsources = [\"m.c\"]\ndeps = [\"a\"]\n";
        for p in [linux(Compiler::Gcc), plat(Os::Macos, Compiler::AppleClang)] {
            let c = build(src, &["a.c", "m.c"], p, None);
            assert_eq!(shared_link(&c, "m"), strs(&["lib/liba.a"]));
        }
    }

    #[test]
    fn what_is_inside_a_shared_library_stops_there() {
        // `a` is inside `s`, with its `m` library and link flag.
        let c = shared_fixture(linux(Compiler::Gcc), "\"s\"", "system = [\"opengl\"]\n");
        let l = shared_link(&c, "m");
        for inside in ["lib/liba.a", "-lm", "AFLAG"] {
            assert!(!l.contains(&inside.to_string()), "{inside} in {l:?}");
        }
        // The bin's own libraries still count.
        assert!(l.contains(&"-lGL".to_string()), "{l:?}");
        // Through a direct dependency on `a` they are the bin's too.
        let c = shared_fixture(linux(Compiler::Gcc), "\"s\", \"a\"", "");
        let l = shared_link(&c, "m");
        for direct in ["lib/liba.a", "-lm", "AFLAG"] {
            assert!(l.contains(&direct.to_string()), "{direct} not in {l:?}");
        }
    }

    #[test]
    fn code_that_goes_into_a_shared_library_is_position_independent() {
        let fpic = |platform: Platform, name: &str| {
            let c = shared_fixture(platform, "\"s\", \"st\"", "");
            count(&compile(&c, name, Lang::C), "-fPIC")
        };
        for (os, compiler) in [
            (Os::Linux, Compiler::Gcc),
            (Os::Linux, Compiler::Clang),
            (Os::Macos, Compiler::AppleClang),
        ] {
            let p = plat(os, compiler);
            // The library, and a static library that it links.
            assert_eq!(fpic(p, "s"), 1, "{p:?}");
            assert_eq!(fpic(p, "a"), 1, "{p:?}");
            // A static library no shared library takes in, and a bin.
            assert_eq!(fpic(p, "st"), 0, "{p:?}");
            assert_eq!(fpic(p, "m"), 0, "{p:?}");
        }
        // Not on Windows, whatever the compiler.
        for compiler in [
            Compiler::Msvc,
            Compiler::ClangCl,
            Compiler::Clang,
            Compiler::Gcc,
        ] {
            for name in ["s", "a"] {
                assert_eq!(fpic(windows(compiler), name), 0, "{compiler:?} {name}");
            }
        }
    }
}
