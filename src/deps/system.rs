//! `system` dependencies: libraries the host already has, found with
//! `pkg-config` or, failing that, `cmake --find-package` (spec 10.1, 10.3).

use std::{
    cell::RefCell,
    collections::VecDeque,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

use serde::{Deserialize, Serialize};

use crate::{
    config::{
        ConfigError, Diagnostics,
        types::Define,
        vocab::{Arch, Compiler, Os, Platform},
    },
    configure::{model::IncludeDir, system_libs::SystemLib},
    deps::{
        Prepared, Step, StepEnd,
        cache::{DepCache, Input, Stamp, SystemEntry, input},
        cmake::find_program,
        command_line, record_cached, record_step,
    },
    executor::path_arg,
    interrupt::Interrupt,
    platform::gnu_triple,
    project::Project,
    run_log::TimingKind,
};

/// What a finder reports, split by kind.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub include: Vec<PathBuf>,
    pub defines: Vec<Define>,
    pub cflags: Vec<String>,
    pub lib_dirs: Vec<PathBuf>,
    pub libs: Vec<String>,
    pub ldflags: Vec<String>,
    /// `pkg-config` found the package (not CMake).
    pub pkg_config: bool,
}

/// Environment variables to set for a run, on top of the process's own.
pub type Env = [(String, String)];

/// Runs `program args` with `env` added and returns its stdout. Injectable so
/// the finders can be tested without the tools.
pub type Runner<'a> = &'a dyn Fn(&str, &[String], &Env) -> Result<String, String>;

/// Like [`Runner`], and what the command printed (stdout, stderr and how it
/// ended) is also appended to the text it is given, for the probe's log.
pub type LoggedRunner<'a> =
    &'a dyn Fn(&str, &[String], &Env, &mut String) -> Result<String, String>;

/// Link options other than `-l`/`-L` that go to the linker as they are. A bare
/// `-static` is not one: it would make the whole bin static.
fn is_link_option(token: &str) -> bool {
    token.starts_with("-Wl,") || token == "-rdynamic"
}

/// The side of a build that a flag and its separate value are for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    Compile,
    Link,
    Both,
}

/// The side of `token` when it is a flag that takes the next token as its
/// value, and the two are passed on as they are. `-I`, `-isystem`, `-D`, `-L`,
/// `-l` and `-framework` are not here: what they name is read.
pub(super) fn value_flag(token: &str) -> Option<Side> {
    match token {
        "-include" | "-imacros" | "-iquote" | "-idirafter" | "-iprefix" | "-iwithprefix"
        | "-iwithprefixbefore" | "-isysroot" | "-x" | "-target" | "--sysroot" | "-Xclang"
        | "-Xpreprocessor" | "-MF" | "-MT" | "-MQ" => Some(Side::Compile),
        "-Xlinker" | "-weak_framework" | "-rpath" | "-u" | "-T" => Some(Side::Link),
        "-arch" => Some(Side::Both),
        _ => None,
    }
}

/// The value of a flag written as `-X value` or `-Xvalue`, when `token` is
/// that flag.
fn flag_value(
    token: &str,
    prefix: &str,
    rest: &mut impl Iterator<Item = String>,
) -> Option<String> {
    let tail = token.strip_prefix(prefix)?;
    if tail.is_empty() {
        rest.next()
    } else {
        Some(tail.to_owned())
    }
}

/// Splits `text` into words like a shell: whitespace separates, single and
/// double quotes group, and a backslash escapes a space, a quote or another
/// backslash (how `pkg-config` writes a path with a space). Any other
/// backslash stays, so a Windows path is not damaged.
pub fn shell_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match (ch, quote) {
            ('\\', _)
                if quote != Some('\'')
                    && chars
                        .peek()
                        .is_some_and(|n| matches!(n, ' ' | '"' | '\'' | '\\')) =>
            {
                word.push(chars.next().unwrap_or(ch));
                started = true;
            }
            (c, Some(q)) if c == q => quote = None,
            (c @ ('"' | '\''), None) => {
                quote = Some(c);
                started = true;
            }
            (c, None) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (c, _) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Sorts the tokens of a `pkg-config` or `cmake --find-package` answer.
/// `-I`, `-L`, `-l` and `-D` accept their value as the next token, `-isystem`
/// always does, and `-framework` keeps both tokens together. A flag of
/// `value_flag` keeps the next token with it, on its side. Any other bare token
/// is a library file and goes to the linker.
pub fn split_flags(tokens: &str) -> Found {
    split_tokens(shell_words(tokens))
}

/// `split_flags` for tokens that are already split into words.
pub fn split_tokens(tokens: Vec<String>) -> Found {
    let mut found = Found::default();
    let mut it = tokens.into_iter();
    while let Some(token) = it.next() {
        let token = token.as_str();
        if token == "-isystem" {
            if let Some(dir) = it.next() {
                found.include.push(PathBuf::from(dir));
            }
        } else if let Some(dir) = flag_value(token, "-I", &mut it) {
            found.include.push(PathBuf::from(dir));
        } else if let Some(def) = flag_value(token, "-D", &mut it) {
            match def.parse::<Define>() {
                Ok(d) => found.defines.push(d),
                Err(_) => found.cflags.push(format!("-D{def}")),
            }
        } else if let Some(dir) = flag_value(token, "-L", &mut it) {
            found.lib_dirs.push(PathBuf::from(dir));
        } else if let Some(lib) = flag_value(token, "-l", &mut it) {
            found.libs.push(lib);
        } else if token == "-framework" {
            if let Some(name) = it.next() {
                found.ldflags.push(token.to_owned());
                found.ldflags.push(name);
            }
        } else if let Some(side) = value_flag(token) {
            let pair: Vec<String> = std::iter::once(token.to_owned()).chain(it.next()).collect();
            if side != Side::Link {
                found.cflags.extend_from_slice(&pair);
            }
            if side != Side::Compile {
                found.ldflags.extend(pair);
            }
        } else if token == "-static" {
            // Not forwarded: see `is_link_option`.
        } else if token == "-pthread" {
            found.cflags.push(token.to_owned());
            found.ldflags.push(token.to_owned());
        } else if is_link_option(token) || !token.starts_with('-') {
            found.ldflags.push(token.to_owned());
        } else {
            found.cflags.push(token.to_owned());
        }
    }
    found
}

/// Whether every library of `found` is a static archive in one of its library
/// directories with no shared library next to it: only then does the link need
/// the package's private dependencies (`Libs.private`).
fn only_static_archives(found: &Found, exists: &dyn Fn(&Path) -> bool) -> bool {
    let has = |file: String| found.lib_dirs.iter().any(|dir| exists(&dir.join(&file)));
    !found.libs.is_empty()
        && found.libs.iter().all(|lib| {
            has(format!("lib{lib}.a"))
                && !has(format!("lib{lib}.so"))
                && !has(format!("lib{lib}.dylib"))
                && !has(format!("lib{lib}.dll.a"))
        })
}

fn pkg_config(
    program: &str,
    env: &Env,
    name: &str,
    run: Runner,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<(Found, bool), String> {
    run(program, &["--exists".into(), name.into()], env)?;
    let mut args = vec!["--cflags".to_string(), "--libs".into(), name.into()];
    let mut found = split_flags(&run(program, &args, env)?);
    found.pkg_config = true;
    // A package that resolves to a static archive needs the libraries that the
    // archive uses (e.g. GLFW's X11 dependencies, in Libs.private). A shared
    // one does not: asking for them would over-link.
    if !only_static_archives(&found, exists) {
        return Ok((found, false));
    }
    args.insert(0, "--static".to_string());
    found = split_flags(&run(program, &args, env)?);
    found.pkg_config = true;
    Ok((found, true))
}

fn cmake(name: &str, run: Runner) -> Result<Found, String> {
    let mut all = String::new();
    for mode in ["COMPILE", "LINK"] {
        let args = [
            "--find-package".to_string(),
            format!("-DNAME={name}"),
            "-DCOMPILER_ID=GNU".into(),
            "-DLANGUAGE=CXX".into(),
            format!("-DMODE={mode}"),
        ];
        all.push_str(&run("cmake", &args, &[])?);
        all.push(' ');
    }
    let found = split_flags(&all);
    if found == Found::default() || all.contains("not found") {
        return Err(format!("`{name}` not found"));
    }
    Ok(found)
}

/// Finds a package on the host: `pkg-config` first, then CMake.
#[cfg(test)]
pub fn find_package(
    name: &str,
    run: Runner,
    exists: &dyn Fn(&Path) -> bool,
) -> Result<Found, String> {
    find_package_for(name, None, run, exists, &|_| None)
}

/// The platform a cross build is for, and what the toolchain file says about
/// finding its packages.
#[derive(Debug, Clone, Copy)]
pub struct Cross<'a> {
    pub os: Os,
    pub arch: Arch,
    /// The toolchain file's `pkg_config`.
    pub pkg_config: Option<&'a str>,
    /// The toolchain file's `sysroot` (absolute).
    pub sysroot: Option<&'a Path>,
}

/// The `pkg-config` that found a package, as it was run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    pub program: String,
    pub env: Vec<(String, String)>,
    /// It was asked for the private libraries too (`--static`), so the
    /// package's private requirements are part of the answer.
    pub static_libs: bool,
}

/// The variables that point `pkg-config` at the target's sysroot, except the
/// ones the user's environment already sets.
fn sysroot_env(
    cross: &Cross,
    sysroot: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(String, String)>, String> {
    let mut vars = Vec::new();
    if env("PKG_CONFIG_SYSROOT_DIR").is_none() {
        vars.push(("PKG_CONFIG_SYSROOT_DIR".to_string(), path_arg(sysroot)));
    }
    if env("PKG_CONFIG_LIBDIR").is_none() {
        let triple = gnu_triple(cross.os, cross.arch);
        let dirs = [
            sysroot.join("usr/lib/pkgconfig"),
            sysroot.join("usr/share/pkgconfig"),
            sysroot.join("usr/lib").join(triple).join("pkgconfig"),
        ];
        let joined = std::env::join_paths(dirs)
            .map_err(|e| format!("cannot build PKG_CONFIG_LIBDIR from the sysroot: {e}"))?;
        vars.push((
            "PKG_CONFIG_LIBDIR".to_string(),
            joined.to_string_lossy().into_owned(),
        ));
    }
    Ok(vars)
}

/// Finds a package for a cross target with a `pkg-config` that knows it. The
/// host's packages are the wrong architecture, so there is no CMake fallback
/// (`cmake --find-package` only knows the host).
fn find_cross_package(
    name: &str,
    cross: &Cross,
    run: Runner,
    exists: &dyn Fn(&Path) -> bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(Found, Tool), String> {
    let target = format!("{}-{}", cross.arch.as_str(), cross.os.as_str());
    let triple = gnu_triple(cross.os, cross.arch);
    let prefixed = format!("{triple}-pkg-config");
    let program = if let Some(program) = cross.pkg_config {
        program.to_string()
    } else if run(&prefixed, &["--version".into()], &[]).is_ok() {
        prefixed
    } else if cross.sysroot.is_some()
        || env("PKG_CONFIG_LIBDIR").is_some()
        || env("PKG_CONFIG_SYSROOT_DIR").is_some()
    {
        // The sysroot sets the variables below, and the user's own are used
        // as they are: either way plain `pkg-config` looks at the target.
        "pkg-config".to_string()
    } else {
        return Err(format!(
            concat!(
                "cannot find system package `{}` for {}: no pkg-config for the target ",
                "(set pkg_config/sysroot in the --toolchain file, install {}, ",
                "or set PKG_CONFIG_LIBDIR)"
            ),
            name, target, prefixed
        ));
    };
    let vars = match cross.sysroot {
        Some(sysroot) => sysroot_env(cross, sysroot, env)?,
        None => Vec::new(),
    };
    match pkg_config(&program, &vars, name, run, exists) {
        Ok((found, static_libs)) => Ok((
            found,
            Tool {
                program,
                env: vars,
                static_libs,
            },
        )),
        Err(e) => Err(format!(
            "cannot find system package `{name}` for {target}: {program}: {e}"
        )),
    }
}

/// Finds a package: on the host with `pkg-config` and then CMake, or, when
/// `cross` names another platform, for that platform (`find_cross_package`).
/// `env` reads the environment.
pub fn find_package_for(
    name: &str,
    cross: Option<&Cross>,
    run: Runner,
    exists: &dyn Fn(&Path) -> bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Found, String> {
    find_package_with_tool(name, cross, run, exists, env).map(|(found, _)| found)
}

/// Like [`find_package_for`], and says which `pkg-config` found the package
/// (none when CMake did).
pub fn find_package_with_tool(
    name: &str,
    cross: Option<&Cross>,
    run: Runner,
    exists: &dyn Fn(&Path) -> bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(Found, Option<Tool>), String> {
    if let Some(cross) = cross {
        return find_cross_package(name, cross, run, exists, env)
            .map(|(found, tool)| (found, Some(tool)));
    }
    let pkg = match pkg_config("pkg-config", &[], name, run, exists) {
        Ok((found, static_libs)) => {
            let tool = Tool {
                program: "pkg-config".to_string(),
                env: Vec::new(),
                static_libs,
            };
            return Ok((found, Some(tool)));
        }
        Err(e) => e,
    };
    cmake(name, run).map(|found| (found, None)).map_err(|cm| {
        format!("cannot find system package `{name}`: pkg-config: {pkg}; cmake: {cm}")
    })
}

/// The real runner: the program runs with stdin closed, in the temporary
/// directory (`cmake --find-package` writes a `CMakeFiles` directory into its
/// working directory), with the variables of `env` added to the environment.
/// What it printed, and how it ended if that was a failure, is appended to
/// `log`.
fn run_process(
    program: &str,
    args: &[String],
    env: &Env,
    log: &mut String,
    interrupt: &Interrupt,
) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            let message = if e.kind() == std::io::ErrorKind::NotFound {
                format!("{program} is not installed or not on PATH")
            } else {
                format!("cannot run {program}: {e}")
            };
            log.push_str(&format!("{message}\n"));
            message
        })?;
    interrupt.note_exit(out.status);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for part in [&stdout, &stderr] {
        log.push_str(part);
        if !part.is_empty() && !part.ends_with('\n') {
            log.push('\n');
        }
    }
    if !out.status.success() {
        match out.status.code() {
            Some(code) => log.push_str(&format!("exit status: {code}\n")),
            None => log.push_str("terminated by a signal\n"),
        }
        let detail = format!("{}{}", stdout.trim(), stderr.trim());
        return Err(format!("`{program} {}` failed: {detail}", args.join(" ")));
    }
    Ok(stdout.into_owned())
}

/// The linker spelling of a library directory.
fn lib_dir_flag(dir: &Path, msvc: bool) -> String {
    if msvc {
        format!("/LIBPATH:{}", path_arg(dir))
    } else {
        format!("-L{}", path_arg(dir))
    }
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// Turns what a finder found into the dependency's public interface. With an
/// MSVC-like linker the GNU-only tokens are dropped, with a warning.
pub fn to_prepared(
    found: &Found,
    system_headers: bool,
    msvc: bool,
    dep: &str,
    diags: &mut Diagnostics,
) -> Prepared {
    let mut prepared = Prepared::default();
    for path in &found.include {
        let dir = IncludeDir {
            path: path.clone(),
            system: system_headers,
        };
        push_unique(&mut prepared.include, dir);
    }
    for define in &found.defines {
        push_unique(&mut prepared.extra.defines, define.clone());
    }
    // What a probe answers is one list, as a manifest key is.
    let origin = format!("dependency.{dep}");
    prepared
        .extra
        .flags
        .add(&origin, "found", found.cflags.clone());
    let mut drop_option = |option: &str| {
        diags.warn_in(
            &format!("dependency.{dep}"),
            None,
            format!(
                "dependency `{dep}`: dropped link option `{option}`, which the MSVC-like linker does not take"
            ),
        );
    };
    let mut link_flags = Vec::new();
    for lib in &found.libs {
        push_unique(&mut prepared.libs, lib.clone());
        push_unique(&mut prepared.extra.system, SystemLib::Lib(lib.clone()));
    }
    for dir in &found.lib_dirs {
        push_unique(&mut prepared.lib_dirs, dir.clone());
        push_unique(&mut link_flags, lib_dir_flag(dir, msvc));
    }
    let mut it = found.ldflags.iter();
    while let Some(flag) = it.next() {
        // A value is its flag's, whatever it looks like. All these pairs are
        // GNU options: an MSVC-like linker gets neither word.
        if value_flag(flag).is_some() {
            let value = it.next();
            if !msvc {
                link_flags.push(flag.clone());
                link_flags.extend(value.cloned());
            } else if let Some(value) = value {
                drop_option(&format!("{flag} {value}"));
            } else {
                drop_option(flag);
            }
            continue;
        }
        // A framework is a library, not a flag: as a `SystemLib` it is kept
        // apart from its neighbours and rendered by the link step.
        let framework = (flag == "-framework").then(|| it.next()).flatten();
        let gnu_only = flag.starts_with("-Wl,") || flag == "-pthread" || framework.is_some();
        if msvc && gnu_only {
            drop_option(flag);
            continue;
        }
        match framework {
            Some(name) => push_unique(
                &mut prepared.extra.system,
                SystemLib::Framework(name.clone()),
            ),
            None => link_flags.push(flag.clone()),
        }
    }
    prepared.extra.link_flags.add(&origin, "found", link_flags);
    prepared
}

/// The environment variables that decide what a probe finds. `PATH` decides
/// which `pkg-config` and `cmake` run.
const PROBE_ENV: [&str; 8] = [
    "PKG_CONFIG_PATH",
    "PKG_CONFIG_LIBDIR",
    "PKG_CONFIG_SYSROOT_DIR",
    "CMAKE_PREFIX_PATH",
    "CMAKE_MODULE_PATH",
    "CMAKE_FRAMEWORK_PATH",
    "CMAKE_APPBUNDLE_PATH",
    "PATH",
];

/// What a probe reads from the machine, so that tests can supply their own.
pub struct Host<'a> {
    /// Runs the tools.
    pub run: LoggedRunner<'a>,
    /// An environment variable (`None` when it is not set).
    pub var: &'a dyn Fn(&str) -> Option<String>,
    /// The file that running a program would start.
    pub program: &'a dyn Fn(&str) -> Option<PathBuf>,
}

/// Finds a `system` dependency and adds what was found to its public
/// settings, where `effective()` carries it to the compile of every consumer
/// and to the final link of every `bin` that depends on it.
///
/// The commands it runs and what they printed go to the run log as the
/// dependency's probe log (`deps/<name>-probe.log`), with a line in
/// `build.log` and a `timings.tsv` row. A result that `cache` still vouches
/// for is used instead of running them (a line and a row say so).
pub fn prepare_system(
    project: &mut Project,
    unit: usize,
    cache: &mut DepCache,
) -> Result<Prepared, ConfigError> {
    let interrupt = project.interrupt.clone();
    let host = Host {
        run: &|program, args, env, log| run_process(program, args, env, log, &interrupt),
        var: &|key| std::env::var_os(key).map(|v| v.to_string_lossy().into_owned()),
        program: &find_program,
    };
    prepare_system_with(project, unit, &host, cache)
}

/// [`prepare_system`] on `host`.
pub fn prepare_system_with(
    project: &mut Project,
    unit: usize,
    host: &Host,
    cache: &mut DepCache,
) -> Result<Prepared, ConfigError> {
    let u = &project.configured.units[unit];
    let field = format!("dependency.{}", u.name);
    let name = u.name.clone();
    let (find, system_headers) = match u.dep.as_ref() {
        Some(dep) => (
            dep.find.clone().unwrap_or_else(|| name.clone()),
            dep.system_headers,
        ),
        None => return Err(ConfigError::invalid(field, "not a dependency")),
    };
    let platform = project.platform;
    let cross = project.configured.cross_triple.is_some().then_some(Cross {
        os: platform.os,
        arch: platform.arch,
        pkg_config: project.toolchains.pkg_config.as_deref(),
        sysroot: project.toolchains.sysroot.as_deref(),
    });
    let inputs = probe_inputs(project, &find, cross.as_ref(), host, cache.identity());

    let found = match cache.reuse_system(&name, &inputs) {
        Some(found) => {
            record_cached(&project.log, TimingKind::Probe, &name);
            found
        }
        None => {
            // Each command is written as it is run, with what it printed after it.
            let transcript = RefCell::new(String::new());
            let interrupt = project.interrupt.clone();
            let logged = |program: &str, args: &[String], env: &Env| {
                // A tool that Ctrl-C stopped must not send the probe on to
                // the next command.
                if interrupt.is_set() {
                    return Err("interrupted".to_string());
                }
                let mut text = transcript.borrow_mut();
                text.push_str(&command_line(program, args, env));
                text.push('\n');
                (host.run)(program, args, env, &mut text)
            };
            let start_ms = project.log.elapsed_ms();
            let began = Instant::now();
            let probed = find_package_with_tool(
                &find,
                cross.as_ref(),
                &logged,
                &|path| path.is_file(),
                &|key| (host.var)(key).filter(|v| !v.is_empty()),
            );
            // The `.pc` files and the directories they are looked for in are
            // among the files that keep the result valid.
            let metadata = match &probed {
                Ok((found, tool)) => pkg_config_metadata(
                    found,
                    tool.as_ref(),
                    &find,
                    cross.is_none() && (host.program)("pkg-config").is_some(),
                    host.var,
                    &logged,
                ),
                Err(_) => None,
            };
            record_step(
                &project.log,
                &Step {
                    kind: TimingKind::Probe,
                    name: &name,
                    start_ms,
                    duration: began.elapsed(),
                    end: if interrupt.is_set() {
                        StepEnd::Interrupted
                    } else if probed.is_ok() {
                        StepEnd::Ok
                    } else {
                        StepEnd::Failed(None)
                    },
                    output: &transcript.borrow(),
                },
            );
            // What the tools said may be partial: nothing is recorded.
            if interrupt.is_set() {
                return Err(ConfigError::Interrupted);
            }
            match probed {
                Ok((found, _)) => {
                    let stamps = metadata
                        .map(|metadata| validation_stamps(&found, &metadata, platform))
                        // The metadata could not be listed: probe again next time.
                        .unwrap_or_default();
                    // Nothing to tell an upgrade by, or a file whose change
                    // cannot be seen: probe again next time.
                    if stamps.iter().any(|s| s.seen.is_some())
                        && !stamps.iter().any(|s| matches!(s.seen, Some((_, None))))
                    {
                        let entry = SystemEntry {
                            inputs,
                            found: found.clone(),
                            stamps,
                        };
                        cache.record_system(&name, entry);
                    } else {
                        cache.forget_system(&name);
                    }
                    found
                }
                Err(message) => {
                    cache.forget_system(&name);
                    return Err(ConfigError::at_key(&field, "find", message));
                }
            }
        }
    };
    let msvc = matches!(
        project.platform.compiler,
        Compiler::Msvc | Compiler::ClangCl
    );
    let mut prepared = to_prepared(
        &found,
        system_headers,
        msvc,
        &name,
        &mut project.diagnostics,
    );
    prepared.pkg_config = found.pkg_config.then_some(find);

    let public = &mut project.configured.units[unit].public;
    for dir in &prepared.include {
        push_unique(&mut public.include, dir.clone());
    }
    for define in &prepared.extra.defines {
        push_unique(&mut public.defines, define.clone());
    }
    public.flags.append(&prepared.extra.flags);
    public.link_flags.append(&prepared.extra.link_flags);
    for lib in &prepared.extra.system {
        push_unique(&mut public.system, lib.clone());
    }
    Ok(prepared)
}

/// What a probe of `find` depends on: the package, the target, the compilers
/// (`identity`), the `pkg-config` that would run, the toolchain's sysroot and
/// the environment variables of [`PROBE_ENV`].
fn probe_inputs(
    project: &Project,
    find: &str,
    cross: Option<&Cross>,
    host: &Host,
    identity: &str,
) -> Vec<Input> {
    let platform = project.platform;
    let pkg_config = match cross {
        None => (host.program)("pkg-config"),
        Some(Cross {
            pkg_config: Some(program),
            ..
        }) => (host.program)(program),
        Some(cross) => (host.program)(&format!("{}-pkg-config", gnu_triple(cross.os, cross.arch)))
            .or_else(|| (host.program)("pkg-config")),
    };
    let mut inputs = vec![
        input("find", Some(find.to_string())),
        input(
            "target",
            Some(format!(
                "{}-{}",
                platform.arch.as_str(),
                platform.os.as_str()
            )),
        ),
        input("compiler", Some(identity.to_string())),
        input("pkg-config", pkg_config.as_deref().map(path_arg)),
        input(
            "sysroot",
            project.toolchains.sysroot.as_deref().map(path_arg),
        ),
    ];
    inputs.extend(PROBE_ENV.iter().map(|var| input(var, (host.var)(var))));
    inputs
}

/// The word that starts each line of `--print-requires` output
/// (`child >= 1.0` is `child`).
fn module_names(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(String::from)
}

/// The `.pc` files of `module` and of every package it requires, directly or
/// not (the private requirements too when `tool` was run with `--static`),
/// each as the directory `tool` says it is in and the module's name. `None` if
/// `tool` cannot say for one of them.
fn pc_files(tool: &Tool, module: &str, run: Runner) -> Option<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut queue = VecDeque::from([module.to_string()]);
    while let Some(module) = queue.pop_front() {
        if seen.contains(&module) {
            continue;
        }
        let args = ["--variable=pcfiledir".to_string(), module.clone()];
        let dir = run(&tool.program, &args, &tool.env).ok()?;
        let dir = dir.trim();
        if dir.is_empty() {
            return None;
        }
        files.push(Path::new(dir).join(format!("{module}.pc")));
        let mut kinds = vec!["--print-requires"];
        if tool.static_libs {
            kinds.push("--print-requires-private");
        }
        for kind in kinds {
            let args = [kind.to_string(), module.clone()];
            queue.extend(module_names(&run(&tool.program, &args, &tool.env).ok()?));
        }
        seen.push(module);
    }
    Some(files)
}

/// The directories `tool` looks for `.pc` files in: the entries of
/// `PKG_CONFIG_PATH`, then those of `PKG_CONFIG_LIBDIR` if it is set (it
/// replaces what `pkg-config` was built with) or else the program's own
/// `pc_path`. `None` if they cannot be told, or one is relative (it depends on
/// where `pkg-config` ran). `var` is the environment of the process; the
/// variables of `tool` come first.
fn pc_search_dirs(
    tool: &Tool,
    var: &dyn Fn(&str) -> Option<String>,
    run: Runner,
) -> Option<Vec<PathBuf>> {
    let value = |key: &str| {
        tool.env
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .or_else(|| var(key))
            .filter(|v| !v.is_empty())
    };
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |list: &str| {
        for dir in std::env::split_paths(list).filter(|d| !d.as_os_str().is_empty()) {
            if !dir.is_absolute() {
                return false;
            }
            push_unique(&mut dirs, dir);
        }
        true
    };
    if let Some(list) = value("PKG_CONFIG_PATH")
        && !add(&list)
    {
        return None;
    }
    let builtin = match value("PKG_CONFIG_LIBDIR") {
        Some(list) => list,
        None => {
            let args = [
                "--variable".to_string(),
                "pc_path".to_string(),
                "pkg-config".to_string(),
            ];
            let list = run(&tool.program, &args, &tool.env)
                .ok()?
                .trim()
                .to_string();
            if list.is_empty() {
                return None;
            }
            list
        }
    };
    add(&builtin).then_some(dirs)
}

/// What a result found by `pkg-config` or, with a `pkg-config` on the machine,
/// by CMake depends on besides the files it names: the `.pc` files of the
/// package and its requirements (a package `pkg-config` found; each one must
/// be there) and the directories those are looked for in (a new `.pc` file
/// there can change what a probe finds). `None` when they cannot be listed:
/// the result is not cached then. `has_pkg_config` says whether a CMake
/// result has a `pkg-config` to ask.
fn pkg_config_metadata(
    found: &Found,
    tool: Option<&Tool>,
    find: &str,
    has_pkg_config: bool,
    var: &dyn Fn(&str) -> Option<String>,
    run: Runner,
) -> Option<Vec<PathBuf>> {
    let default = Tool {
        program: "pkg-config".to_string(),
        env: Vec::new(),
        static_libs: false,
    };
    let tool = match tool {
        Some(tool) => tool,
        None if has_pkg_config => &default,
        None => return Some(Vec::new()),
    };
    let mut paths = Vec::new();
    if found.pkg_config {
        let files = pc_files(tool, find, run)?;
        let present = |file: &PathBuf| {
            file.is_absolute() && matches!(Stamp::of(file).seen, Some((_, Some(_))))
        };
        if !files.iter().all(present) {
            return None;
        }
        paths = files;
    }
    paths.extend(pc_search_dirs(tool, var, run)?);
    Some(paths)
}

/// The files a library of the target can be, in a library directory.
fn library_names(lib: &str, platform: Platform) -> Vec<String> {
    match (platform.os, platform.compiler) {
        (Os::Windows, Compiler::Msvc | Compiler::ClangCl) => {
            vec![format!("{lib}.lib"), format!("lib{lib}.lib")]
        }
        (Os::Windows, _) => vec![
            format!("lib{lib}.dll.a"),
            format!("lib{lib}.a"),
            format!("{lib}.lib"),
            format!("lib{lib}.lib"),
        ],
        (Os::Macos, _) => vec![
            format!("lib{lib}.dylib"),
            format!("lib{lib}.a"),
            format!("lib{lib}.tbd"),
        ],
        _ => vec![format!("lib{lib}.so"), format!("lib{lib}.a")],
    }
}

/// What keeps a result valid: the library files it names (each `-l` in each
/// `-L` directory, present or not: a shared library that appears next to a
/// static one changes what links), library files given by their path, the
/// `.pc` files and the directories they are looked for in (`metadata`) and the
/// include directories. Only absolute paths count: a relative one depends on
/// where the tool ran.
fn validation_stamps(found: &Found, metadata: &[PathBuf], platform: Platform) -> Vec<Stamp> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for lib in &found.libs {
        for dir in found.lib_dirs.iter().filter(|d| d.is_absolute()) {
            paths.extend(
                library_names(lib, platform)
                    .into_iter()
                    .map(|file| dir.join(file)),
            );
        }
    }
    paths.extend(
        found
            .ldflags
            .iter()
            .filter(|flag| !flag.starts_with('-'))
            .map(PathBuf::from),
    );
    paths.extend(metadata.iter().cloned());
    paths.extend(found.include.iter().cloned());

    let mut stamps: Vec<Stamp> = Vec::new();
    for path in paths.into_iter().filter(|p| p.is_absolute()) {
        if !stamps.iter().any(|s| s.path == path) {
            stamps.push(Stamp::of(&path));
        }
    }
    stamps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::vocab::{Arch, Os};

    #[test]
    fn a_program_that_cannot_run_says_so_in_the_log_and_the_error() {
        let mut log = String::new();
        let quiet = Interrupt::new();
        let e = run_process("forge-no-such-program-xyz", &[], &[], &mut log, &quiet).unwrap_err();
        assert_eq!(
            e,
            "forge-no-such-program-xyz is not installed or not on PATH"
        );
        assert_eq!(log, format!("{e}\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_probe_command_that_sigint_ends_sets_the_flag() {
        // A shell cannot send a signal that this process was started ignoring.
        if crate::interrupt::sigint_is_ignored() {
            return;
        }
        let interrupt = Interrupt::new();
        let args = ["-c".to_string(), "kill -INT $$".to_string()];
        run_process("sh", &args, &[], &mut String::new(), &interrupt).unwrap_err();
        assert!(interrupt.is_set());
    }

    #[test]
    fn splits_pkg_config_output() {
        let f = split_flags("-I/usr/include/x -DX=1 -pthread -L/opt/lib -lfoo -Wl,-rpath,/opt");
        assert_eq!(f.include, [PathBuf::from("/usr/include/x")]);
        assert_eq!(f.defines, ["X=1".parse::<Define>().unwrap()]);
        assert_eq!(f.cflags, ["-pthread"]);
        assert_eq!(f.lib_dirs, [PathBuf::from("/opt/lib")]);
        assert_eq!(f.libs, ["foo"]);
        assert_eq!(f.ldflags, ["-pthread", "-Wl,-rpath,/opt"]);
    }

    #[test]
    fn two_token_forms_frameworks_and_library_files() {
        let f = split_flags(
            "-I /a -isystem /b -D Y -L /c -l d -framework Cocoa /usr/lib/libGL.so -rdynamic -Wall",
        );
        assert_eq!(f.include, [PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(f.defines, ["Y".parse::<Define>().unwrap()]);
        assert_eq!(f.lib_dirs, [PathBuf::from("/c")]);
        assert_eq!(f.libs, ["d"]);
        assert_eq!(
            f.ldflags,
            ["-framework", "Cocoa", "/usr/lib/libGL.so", "-rdynamic"]
        );
        assert_eq!(f.cflags, ["-Wall"]);
    }

    #[test]
    fn paths_with_spaces_and_quotes_stay_whole() {
        assert_eq!(
            shell_words(r"-I/Program\ Files/x  -DNAME='a b' -D'Q=1' "),
            ["-I/Program Files/x", "-DNAME=a b", "-DQ=1"]
        );
        assert_eq!(
            shell_words(r#""C:/Program Files/x/lib" -lz"#),
            ["C:/Program Files/x/lib", "-lz"]
        );
        // Only a space, a quote or a backslash is escaped: a Windows path stays.
        assert_eq!(
            shell_words(r"-LC:\lib\foo C:\\x"),
            [r"-LC:\lib\foo", r"C:\x"]
        );
        assert_eq!(shell_words(""), Vec::<String>::new());
        assert_eq!(shell_words("''"), [""]);

        let f = split_flags(r"-I/Program\ Files/inc -L'/opt/my lib' -lfoo -DX=1");
        assert_eq!(f.include, [PathBuf::from("/Program Files/inc")]);
        assert_eq!(f.lib_dirs, [PathBuf::from("/opt/my lib")]);
        assert_eq!(f.defines, ["X=1".parse::<Define>().unwrap()]);
    }

    #[test]
    fn a_bare_static_is_not_forwarded_to_the_linker() {
        let f = split_flags("-lfoo -static -Wl,-Bstatic");
        assert_eq!(f.ldflags, ["-Wl,-Bstatic"]);
        assert!(f.cflags.is_empty());
    }

    #[test]
    fn static_is_asked_for_only_when_the_package_is_a_static_archive() {
        use std::{cell::RefCell, collections::BTreeSet};
        let present: BTreeSet<PathBuf> = [
            "/opt/a/lib/libglfw3.a",
            "/opt/b/lib/libz.a",
            "/opt/b/lib/libz.so",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        let exists = |p: &Path| present.contains(p);
        let calls = RefCell::new(Vec::<String>::new());
        let run = |_: &str, args: &[String], _: &Env| -> Result<String, String> {
            calls.borrow_mut().push(args.join(" "));
            Ok(if args.iter().any(|a| a == "glfw3") {
                if args.contains(&"--static".to_string()) {
                    "-L/opt/a/lib -lglfw3 -lX11"
                } else {
                    "-L/opt/a/lib -lglfw3"
                }
            } else {
                "-L/opt/b/lib -lz"
            }
            .to_string())
        };

        let f = find_package("glfw3", &run, &exists).unwrap();
        assert_eq!(f.libs, ["glfw3", "X11"]);
        assert_eq!(
            calls.borrow().last().unwrap(),
            "--static --cflags --libs glfw3"
        );

        calls.borrow_mut().clear();
        let f = find_package("zlib", &run, &exists).unwrap();
        assert_eq!(f.libs, ["z"]);
        assert!(
            !calls.borrow().iter().any(|c| c.contains("--static")),
            "{:?}",
            calls.borrow()
        );

        // Without a library directory there is nothing to inspect.
        assert!(!only_static_archives(&split_flags("-lz"), &exists));
    }

    #[test]
    fn falls_back_to_cmake() {
        let run = |program: &str, args: &[String], _: &Env| -> Result<String, String> {
            if program == "pkg-config" {
                return Err("pkg-config is not installed or not on PATH".into());
            }
            assert_eq!(program, "cmake");
            if args.iter().any(|a| a == "-DMODE=COMPILE") {
                Ok("-I/a".into())
            } else {
                Ok("-lb".into())
            }
        };
        let f = find_package("Thing", &run, &|_| false).unwrap();
        assert_eq!(f.include, [PathBuf::from("/a")]);
        assert_eq!(f.libs, ["b"]);
        assert!(!f.pkg_config);
    }

    #[test]
    fn pkg_config_wins_over_cmake() {
        let run = |program: &str, _: &[String], _: &Env| -> Result<String, String> {
            assert_eq!(program, "pkg-config");
            Ok("-lz".into())
        };
        let found = find_package("zlib", &run, &|_| false).unwrap();
        assert_eq!(found.libs, ["z"]);
        // What an installed `.pc` needs to know: `pkg-config` found it.
        assert!(found.pkg_config);
    }

    #[test]
    fn not_found_names_both_finders() {
        let run = |_: &str, _: &[String], _: &Env| -> Result<String, String> { Err("nope".into()) };
        let e = find_package("OpenGL", &run, &|_| false).unwrap_err();
        assert!(
            e.contains("pkg-config") && e.contains("cmake") && e.contains("OpenGL"),
            "{e}"
        );
    }

    #[test]
    fn cmake_answer_without_flags_is_not_found() {
        let run = |program: &str, _: &[String], _: &Env| -> Result<String, String> {
            if program == "pkg-config" {
                Err("no".into())
            } else {
                Ok("Thing not found.\n".into())
            }
        };
        assert!(
            find_package("Thing", &run, &|_| false)
                .unwrap_err()
                .contains("cmake")
        );
    }

    /// A recorded run: program, arguments, and the variables passed.
    type Call = (String, String, Vec<(String, String)>);

    /// A runner that records its calls, runs `programs` fine (a library of
    /// `-lz`, a `--version` that works) and fails for any other program.
    fn recording<'a>(
        calls: &'a std::cell::RefCell<Vec<Call>>,
        programs: &'a [&'a str],
    ) -> impl Fn(&str, &[String], &Env) -> Result<String, String> + 'a {
        move |program, args, env| {
            calls
                .borrow_mut()
                .push((program.into(), args.join(" "), env.to_vec()));
            if programs.contains(&program) {
                Ok("-lz".into())
            } else {
                Err(format!("{program} is not installed or not on PATH"))
            }
        }
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn arm_linux<'a>(pkg_config: Option<&'a str>, sysroot: Option<&'a Path>) -> Cross<'a> {
        Cross {
            os: Os::Linux,
            arch: Arch::Arm64,
            pkg_config,
            sysroot,
        }
    }

    #[test]
    fn a_native_build_runs_the_hosts_pkg_config() {
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["pkg-config"]);
        let f = find_package_for("zlib", None, &run, &|_| false, &no_env).unwrap();
        assert_eq!(f.libs, ["z"]);
        assert_eq!(
            *calls.borrow(),
            [
                ("pkg-config".into(), "--exists zlib".into(), vec![]),
                ("pkg-config".into(), "--cflags --libs zlib".into(), vec![]),
            ]
        );
        // It still falls back to cmake.
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["cmake"]);
        let _ = find_package_for("zlib", None, &run, &|_| false, &no_env);
        assert!(calls.borrow().iter().any(|(p, ..)| p == "cmake"));
    }

    #[test]
    fn a_cross_build_runs_the_toolchain_files_pkg_config_and_never_cmake() {
        let calls = std::cell::RefCell::new(Vec::new());
        let cross = arm_linux(Some("my-pkg-config"), None);
        let run = recording(&calls, &["my-pkg-config", "cmake", "pkg-config"]);
        let f = find_package_for("zlib", Some(&cross), &run, &|_| false, &no_env).unwrap();
        assert_eq!(f.libs, ["z"]);
        assert!(calls.borrow().iter().all(|(p, ..)| p == "my-pkg-config"));

        // When it does not find the package there is no cmake to ask either.
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["cmake", "pkg-config"]);
        let e = find_package_for("zlib", Some(&cross), &run, &|_| false, &no_env).unwrap_err();
        assert!(
            e.contains("zlib") && e.contains("arm64-linux") && e.contains("my-pkg-config"),
            "{e}"
        );
        assert!(calls.borrow().iter().all(|(p, ..)| p == "my-pkg-config"));
    }

    #[test]
    fn a_cross_build_uses_the_triple_prefixed_pkg_config_when_it_runs() {
        let calls = std::cell::RefCell::new(Vec::new());
        let cross = arm_linux(None, None);
        let run = recording(&calls, &["aarch64-linux-gnu-pkg-config", "pkg-config"]);
        let f = find_package_for("zlib", Some(&cross), &run, &|_| false, &no_env).unwrap();
        assert_eq!(f.libs, ["z"]);
        let calls = calls.borrow();
        assert_eq!(
            calls[0],
            (
                "aarch64-linux-gnu-pkg-config".into(),
                "--version".into(),
                vec![]
            )
        );
        assert!(
            calls[1..]
                .iter()
                .all(|(p, ..)| p == "aarch64-linux-gnu-pkg-config"),
            "{calls:?}"
        );
    }

    #[test]
    fn plain_pkg_config_is_not_used_for_a_target_unless_the_environment_is_set_up() {
        let message = concat!(
            "cannot find system package `zlib` for arm64-linux: no pkg-config for the target ",
            "(set pkg_config/sysroot in the --toolchain file, install aarch64-linux-gnu-pkg-config, ",
            "or set PKG_CONFIG_LIBDIR)"
        );
        let cross = arm_linux(None, None);
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["pkg-config", "cmake"]);
        let e = find_package_for("zlib", Some(&cross), &run, &|_| false, &no_env).unwrap_err();
        assert_eq!(e, message);
        assert!(
            calls
                .borrow()
                .iter()
                .all(|(p, a, _)| p == "aarch64-linux-gnu-pkg-config" && a == "--version")
        );

        for var in ["PKG_CONFIG_LIBDIR", "PKG_CONFIG_SYSROOT_DIR"] {
            let env = |k: &str| (k == var).then(|| "/somewhere".to_string());
            let calls = std::cell::RefCell::new(Vec::new());
            let run = recording(&calls, &["pkg-config"]);
            let f = find_package_for("zlib", Some(&cross), &run, &|_| false, &env).unwrap();
            assert_eq!(f.libs, ["z"], "{var}");
            let calls = calls.borrow();
            let last = calls.last().unwrap();
            assert_eq!(last.0, "pkg-config");
            // The user's variables are inherited as they are, not replaced.
            assert!(last.2.is_empty(), "{var}: {last:?}");
        }
    }

    #[test]
    fn a_toolchain_sysroot_points_pkg_config_at_the_target() {
        let sysroot = Path::new("sys").join("root");
        let cross = arm_linux(Some("my-pkg-config"), Some(&sysroot));
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["my-pkg-config"]);
        find_package_for("zlib", Some(&cross), &run, &|_| false, &no_env).unwrap();
        let libdir = std::env::join_paths([
            sysroot.join("usr/lib/pkgconfig"),
            sysroot.join("usr/share/pkgconfig"),
            sysroot
                .join("usr/lib")
                .join("aarch64-linux-gnu")
                .join("pkgconfig"),
        ])
        .unwrap()
        .to_string_lossy()
        .into_owned();
        let want = vec![
            (
                "PKG_CONFIG_SYSROOT_DIR".to_string(),
                sysroot.to_string_lossy().into_owned(),
            ),
            ("PKG_CONFIG_LIBDIR".to_string(), libdir),
        ];
        let calls = calls.borrow();
        assert!(!calls.is_empty());
        for (_, args, env) in calls.iter() {
            assert_eq!(*env, want, "{args}");
        }
        let sep = if cfg!(windows) { ';' } else { ':' };
        assert_eq!(want[1].1.matches(sep).count(), 2);

        // The user's own variables win, each on its own.
        let env = |k: &str| (k == "PKG_CONFIG_LIBDIR").then(|| "/mine".to_string());
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["my-pkg-config"]);
        find_package_for("zlib", Some(&cross), &run, &|_| false, &env).unwrap();
        for (_, _, passed) in calls.borrow().iter() {
            assert_eq!(*passed, want[..1]);
        }
        let env = |_: &str| Some("/mine".to_string());
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["my-pkg-config"]);
        find_package_for("zlib", Some(&cross), &run, &|_| false, &env).unwrap();
        assert!(calls.borrow().iter().all(|(.., passed)| passed.is_empty()));
    }

    #[test]
    fn a_sysroot_alone_is_enough_to_use_plain_pkg_config() {
        let sysroot = PathBuf::from("sysroot");
        let cross = arm_linux(None, Some(&sysroot));
        let calls = std::cell::RefCell::new(Vec::new());
        let run = recording(&calls, &["pkg-config"]);
        let f = find_package_for("zlib", Some(&cross), &run, &|_| false, &no_env).unwrap();
        assert_eq!(f.libs, ["z"]);
        let calls = calls.borrow();
        let last = calls.last().unwrap();
        assert_eq!(last.0, "pkg-config");
        assert_eq!(last.2.len(), 2);
    }

    #[test]
    fn library_directories_follow_the_linker_family() {
        let found = split_flags("-L/opt/lib -lfoo -Wl,-rpath,/opt -pthread -framework Cocoa");
        let mut diags = Diagnostics::default();

        let gcc = to_prepared(&found, true, false, "dep", &mut diags);
        assert_eq!(
            gcc.extra.link_flags.to_vec(),
            ["-L/opt/lib", "-Wl,-rpath,/opt", "-pthread"]
        );
        assert_eq!(
            gcc.extra.system,
            [
                SystemLib::Lib("foo".into()),
                SystemLib::Framework("Cocoa".into())
            ]
        );
        assert_eq!(gcc.extra.flags.to_vec(), ["-pthread"]);
        assert!(diags.items.is_empty());

        let msvc = to_prepared(&found, false, true, "dep", &mut diags);
        assert_eq!(msvc.extra.link_flags.to_vec(), ["/LIBPATH:/opt/lib"]);
        assert_eq!(diags.items.len(), 3);
        assert!(diags.items.iter().all(|(_, m)| m.contains("`dep`")));
    }

    #[test]
    fn every_option_a_probe_answers_is_kept_in_order() {
        let found = split_flags(
            "-fx -fy -fx -Wl,-weak_library -Wl,a -Wl,-weak_library -Wl,b -L/opt/lib -L/opt/lib",
        );
        let mut diags = Diagnostics::default();
        let p = to_prepared(&found, false, false, "dep", &mut diags);
        assert_eq!(p.extra.flags.to_vec(), ["-fx", "-fy", "-fx"]);
        // A library directory is a place, so it is named once.
        assert_eq!(
            p.extra.link_flags.to_vec(),
            [
                "-L/opt/lib",
                "-Wl,-weak_library",
                "-Wl,a",
                "-Wl,-weak_library",
                "-Wl,b"
            ]
        );
    }

    #[test]
    fn every_framework_is_kept_as_a_system_library() {
        let found = split_flags("-lfoo -framework OpenGL -framework Cocoa");
        let mut diags = Diagnostics::default();
        let p = to_prepared(&found, false, false, "dep", &mut diags);
        assert_eq!(
            p.extra.system,
            [
                SystemLib::Lib("foo".into()),
                SystemLib::Framework("OpenGL".into()),
                SystemLib::Framework("Cocoa".into())
            ]
        );
        assert!(!p.extra.link_flags.iter().any(|f| f == "-framework"));
        assert!(diags.items.is_empty());
    }

    /// The compile and the link side of a `pkg-config` answer.
    fn sides(answer: &str) -> (Vec<String>, Vec<String>) {
        let found = split_flags(answer);
        (found.cflags, found.ldflags)
    }

    #[test]
    fn a_compile_flag_keeps_its_separate_value_on_the_compile_side() {
        for flag in [
            "-include",
            "-imacros",
            "-iquote",
            "-idirafter",
            "-iprefix",
            "-iwithprefix",
            "-iwithprefixbefore",
            "-isysroot",
            "-x",
            "-target",
            "--sysroot",
            "-Xclang",
            "-Xpreprocessor",
            "-MF",
            "-MT",
            "-MQ",
        ] {
            let (cflags, ldflags) = sides(&format!("{flag} value -Wall"));
            assert_eq!(cflags, [flag, "value", "-Wall"], "{flag}");
            assert!(ldflags.is_empty(), "{flag}: {ldflags:?}");
        }
    }

    #[test]
    fn a_link_flag_keeps_its_separate_value_on_the_link_side() {
        for flag in ["-Xlinker", "-weak_framework", "-rpath", "-u", "-T"] {
            let (cflags, ldflags) = sides(&format!("{flag} value -Wl,x"));
            assert_eq!(ldflags, [flag, "value", "-Wl,x"], "{flag}");
            assert!(cflags.is_empty(), "{flag}: {cflags:?}");
        }
    }

    #[test]
    fn arch_and_its_value_go_to_both_sides() {
        let (cflags, ldflags) = sides("-arch arm64 -arch x86_64");
        assert_eq!(cflags, ["-arch", "arm64", "-arch", "x86_64"]);
        assert_eq!(ldflags, ["-arch", "arm64", "-arch", "x86_64"]);
    }

    #[test]
    fn the_value_is_taken_even_when_it_looks_like_a_flag() {
        let (cflags, ldflags) = sides("-Xlinker --no-undefined -Xclang -DX -Xlinker -lfoo");
        assert_eq!(cflags, ["-Xclang", "-DX"]);
        assert_eq!(ldflags, ["-Xlinker", "--no-undefined", "-Xlinker", "-lfoo"]);
    }

    #[test]
    fn a_value_taking_flag_at_the_end_is_kept_alone_on_its_side() {
        assert_eq!(sides("-include"), (vec!["-include".into()], vec![]));
        assert_eq!(sides("-Xlinker"), (vec![], vec!["-Xlinker".into()]));
        assert_eq!(sides("-arch"), (vec!["-arch".into()], vec!["-arch".into()]));
    }

    #[test]
    fn a_joined_form_takes_no_value() {
        let (cflags, ldflags) = sides("-iquotedir -xc++ -Ttext=0 --sysroot=/sdk lib.a");
        assert_eq!(
            cflags,
            ["-iquotedir", "-xc++", "-Ttext=0", "--sysroot=/sdk"]
        );
        assert_eq!(ldflags, ["lib.a"]);
    }

    #[test]
    fn a_frameworks_name_after_xlinker_stays_with_its_xlinker() {
        let found = split_flags("-Xlinker -framework -Xlinker Cocoa");
        let mut diags = Diagnostics::default();
        let p = to_prepared(&found, false, false, "dep", &mut diags);
        assert_eq!(
            p.extra.link_flags.to_vec(),
            ["-Xlinker", "-framework", "-Xlinker", "Cocoa"]
        );
        assert!(p.extra.system.is_empty(), "{:?}", p.extra.system);
    }

    #[test]
    fn an_msvc_like_linker_gets_neither_word_of_a_gnu_pair() {
        let found = split_flags(concat!(
            "-Xlinker --no-undefined -weak_framework Cocoa -rpath /opt/lib -u sym ",
            "-T layout.ld -arch arm64 other.lib -u"
        ));
        let mut diags = Diagnostics::default();
        let p = to_prepared(&found, false, true, "dep", &mut diags);
        assert_eq!(p.extra.link_flags.to_vec(), ["other.lib"]);
        // The compile side of `-arch` is not the linker's business.
        assert_eq!(p.extra.flags.to_vec(), ["-arch", "arm64"]);
        let warnings: Vec<&str> = diags.items.iter().map(|(_, m)| m.as_str()).collect();
        let dropped = [
            "-Xlinker --no-undefined",
            "-weak_framework Cocoa",
            "-rpath /opt/lib",
            "-u sym",
            "-T layout.ld",
            "-arch arm64",
            "-u",
        ];
        let expected = dropped.map(|option| {
            format!(
                "dependency `dep`: dropped link option `{option}`, which the MSVC-like linker does not take"
            )
        });
        assert_eq!(warnings, expected);
    }

    #[test]
    fn includes_are_system_includes_only_when_asked() {
        let found = split_flags("-I/x -I/x");
        let mut diags = Diagnostics::default();
        let on = to_prepared(&found, true, false, "d", &mut diags);
        let off = to_prepared(&found, false, false, "d", &mut diags);
        assert_eq!(on.include.len(), 1);
        assert!(on.include[0].system && !off.include[0].system);
    }
}
