//! The `pkg-config` file of an installed library (design, "`pkg-config`
//! files"). Pure text from a configured project and its install plan: nothing
//! is written here.
//!
//! The file has the four prefix variables, then `Name`, `Description`,
//! `Version`, `Requires`, `Requires.private`, `Cflags`, `Libs` and
//! `Libs.private`; a field with nothing in it is left out.
//!
//! * `Cflags` is the include directory, the library's own public `defines` and
//!   `flags` (`<NAME>_SHARED` is one of the defines of a shared library) and
//!   those of the static libraries folded into a shared one. What other
//!   installed libraries of the project contribute comes through `Requires`.
//! * `Requires` and `Requires.private` name those libraries (by `.pc` file
//!   stem, which is their `output`) and the `system` dependencies that
//!   `pkg-config` itself found (by the module name it was found by), sorted.
//! * `Libs` is `-L${libdir} -l<output>` (nothing for a header-only library)
//!   and the public `link_flags` and `system` libraries. `Libs.private` holds
//!   what only static linking needs: the private `link_flags` and `system`
//!   libraries of a static or header-only library.
//! * A `system` dependency that `pkg-config` did not find (CMake did) has the
//!   flags forge found written out: compile flags into `Cflags` (public
//!   dependencies only), link flags into `Libs` (public) or `Libs.private`
//!   (private dependency of a static or header-only library).
//!
//! Everything is spelled GNU style (`-I`, `-D`, `-l`, `-framework`), as that is
//! what `pkg-config` consumers expect, also when the build used an MSVC-like
//! compiler (`/D`, `x.lib`): `pkg-config` on Windows is an accepted limitation.
//! Flags and link flags are written as they are in the manifest. A field has
//! each list of them once, whole (spec 4.3), and each directory, define and
//! library once.

use std::{collections::HashSet, path::PathBuf};

use crate::{
    config::{
        key::Visibility,
        types::{Define, DepKind},
        vocab::Os,
    },
    configure::{
        model::{ArgList, Configured, RawArgs, Settings, UnitKind, edges, name_index},
        system_libs::SystemLib,
    },
    executor::path_arg,
    install::{InstallError, InstallLibrary, InstallPlan, LibraryKind},
    project::Project,
};

/// The `.pc` file of every library of the plan: where it is written (below
/// the `destdir` if there is one) and what it holds.
pub fn pc_files(
    project: &Project,
    plan: &InstallPlan,
) -> Result<Vec<(PathBuf, String)>, InstallError> {
    plan.libraries
        .iter()
        .map(|lib| Ok((lib.pc_path.clone(), pc_file(project, plan, lib)?)))
        .collect()
}

/// The text of the `.pc` file of `lib`. Its paths are the real prefix
/// (`plan.prefix`), never the `destdir`.
pub fn pc_file(
    project: &Project,
    plan: &InstallPlan,
    lib: &InstallLibrary,
) -> Result<String, InstallError> {
    let c = &project.configured;
    let os = project.platform.os;
    let own = &c.units[lib.unit];
    let index = name_index(c);

    let mut requires_public: Vec<&str> = Vec::new();
    let mut requires_private: Vec<&str> = Vec::new();
    for r in &lib.requires {
        let module = c.units[r.unit].output.as_str();
        if r.public {
            requires_public.push(module);
        } else {
            requires_private.push(module);
        }
    }

    // `-I${includedir}` is not escaped: it is the one place a variable is used.
    let mut cflags = vec![Item::Named("-I${includedir}".to_string())];
    let mut libs: Vec<Item> = Vec::new();
    let mut libs_private: Vec<Item> = Vec::new();
    if lib.kind != LibraryKind::HeaderOnly {
        libs.push(Item::Named("-L${libdir}".to_string()));
        libs.push(Item::Named(format!("-l{}", escape(&lib.output))));
    }

    // Static and header-only libraries are linked into their consumers, so what
    // they need privately is needed again there; a shared library has done its
    // own linking.
    let keeps_private = lib.kind != LibraryKind::Shared;

    // The library's own settings, then those of the static libraries inside it.
    for owner in std::iter::once(lib.unit).chain(lib.folded.iter().copied()) {
        let public = &c.units[owner].public;
        push_compile(&mut cflags, &public.defines, &public.flags, &[]);
    }
    push_link(&mut libs, &own.public);
    if keeps_private {
        push_link(&mut libs_private, &own.private);
    }

    // `system` dependencies, by name.
    let mut systems = system_dependencies(c, &index, lib);
    systems.sort_by(|a, b| c.units[a.unit].name.cmp(&c.units[b.unit].name));
    let mut module_public: Vec<String> = Vec::new();
    let mut module_private: Vec<String> = Vec::new();
    for need in &systems {
        let dep = &c.units[need.unit];
        let prepared =
            project
                .prepared
                .get(&need.unit)
                .ok_or_else(|| InstallError::NotPrepared {
                    library: format!("`{}`", lib.name),
                    dependency: dep.name.clone(),
                })?;
        if let Some(module) = &prepared.pkg_config {
            if need.public {
                module_public.push(module.clone());
            } else if keeps_private {
                module_private.push(module.clone());
            }
        } else if need.public {
            let include: Vec<String> = dep
                .public
                .include
                .iter()
                .map(|i| format!("-I{}", escape(&path_arg(&i.path))))
                .collect();
            push_compile(
                &mut cflags,
                &dep.public.defines,
                &dep.public.flags,
                &include,
            );
            push_link(&mut libs, &dep.public);
        } else if keeps_private {
            push_link(&mut libs_private, &dep.public);
        }
    }
    requires_public.extend(module_public.iter().map(String::as_str));
    requires_private.extend(module_private.iter().map(String::as_str));
    // A module needed both ways is public.
    requires_public.sort_unstable();
    requires_public.dedup();
    requires_private.sort_unstable();
    requires_private.dedup();
    requires_private.retain(|m| !requires_public.contains(m));

    // Dropped from `Libs.private` what `Libs` already has.
    dedup(&mut cflags);
    dedup(&mut libs);
    dedup(&mut libs_private);
    libs_private.retain(|l| !libs.contains(l));

    let prefix = prefix_text(os, plan);
    let mut out = String::new();
    out.push_str(&format!("prefix={prefix}\n"));
    out.push_str("exec_prefix=${prefix}\n");
    out.push_str("libdir=${exec_prefix}/lib\n");
    out.push_str("includedir=${prefix}/include\n");
    out.push('\n');
    out.push_str(&format!("Name: {}\n", lib.output));
    out.push_str(&format!(
        "Description: {} (forge project {})\n",
        lib.output, c.workspace_name
    ));
    out.push_str(&format!("Version: {}\n", c.workspace_version));
    field(&mut out, "Requires", &requires_public.join(", "));
    field(&mut out, "Requires.private", &requires_private.join(", "));
    field(&mut out, "Cflags", &joined(&cflags));
    field(&mut out, "Libs", &joined(&libs));
    field(&mut out, "Libs.private", &joined(&libs_private));
    Ok(out)
}

fn field(out: &mut String, name: &str, value: &str) {
    if !value.is_empty() {
        out.push_str(&format!("{name}: {value}\n"));
    }
}

/// What a field is made of. Each is written once in it.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Item<'a> {
    /// A directory, define or library, escaped.
    Named(String),
    /// A list of `flags` or `link_flags`, written whole.
    Written(&'a ArgList),
}

fn dedup(list: &mut Vec<Item>) {
    let mut seen = HashSet::new();
    list.retain(|item| seen.insert(item.clone()));
}

fn joined(list: &[Item]) -> String {
    let mut words = Vec::new();
    for item in list {
        match item {
            Item::Named(word) => words.push(word.clone()),
            Item::Written(written) => words.extend(written.args.iter().map(|a| escape(a))),
        }
    }
    words.join(" ")
}

/// The prefix as the variable's value: the real prefix, with `/` as the
/// separator on Windows (a backslash escapes in a `.pc` file).
fn prefix_text(os: Os, plan: &InstallPlan) -> String {
    let text = path_arg(&plan.prefix);
    let text = if os == Os::Windows {
        text.replace('\\', "/")
    } else {
        text
    };
    escape(&text)
}

/// One word of a field, as `pkg-config` reads it back: it splits a field into
/// words at white space like a shell and expands `${...}`, and `#` starts a
/// comment. So white space, quotes, a backslash and `#` get a backslash before
/// them (the way `forge` reads the output of `pkg-config` itself), and `$` is
/// doubled. A define's value with a space is `-DNAME=a\ b`.
fn escape(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for ch in word.chars() {
        match ch {
            '$' => out.push_str("$$"),
            c if c.is_whitespace() || matches!(c, '\\' | '"' | '\'' | '#') => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

fn define_text(d: &Define) -> String {
    match &d.value {
        None => format!("-D{}", escape(&d.name)),
        Some(v) => format!("-D{}={}", escape(&d.name), escape(v)),
    }
}

/// The compile words: `include` (already spelled), then the defines, then the
/// flags.
fn push_compile<'a>(
    into: &mut Vec<Item<'a>>,
    defines: &[Define],
    flags: &'a RawArgs,
    include: &[String],
) {
    into.extend(include.iter().cloned().map(Item::Named));
    into.extend(defines.iter().map(|d| Item::Named(define_text(d))));
    into.extend(flags.lists().iter().map(Item::Written));
}

/// The link words of one side: `link_flags` as written, then the system
/// libraries.
fn push_link<'a>(into: &mut Vec<Item<'a>>, side: &'a Settings) {
    into.extend(side.link_flags.lists().iter().map(Item::Written));
    for lib in &side.system {
        into.push(Item::Named(match lib {
            SystemLib::Lib(name) => format!("-l{}", escape(name)),
            SystemLib::Framework(name) => format!("-framework {}", escape(name)),
        }));
    }
}

/// A `system` dependency of an installed library.
struct SystemNeed {
    unit: usize,
    /// Reached through public dependencies only.
    public: bool,
}

/// The `system` dependencies that `lib` itself has: through its own `deps`,
/// through header-only dependencies, and for a shared library through the
/// static libraries inside it that its public side uses. (What other installed
/// libraries need is in their own `.pc`, which `Requires` names.) A shared
/// library's private ones are inside it and are not listed.
fn system_dependencies(
    c: &Configured,
    index: &std::collections::HashMap<&str, usize>,
    lib: &InstallLibrary,
) -> Vec<SystemNeed> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let shared = lib.kind == LibraryKind::Shared;
    walk(c, index, lib.unit, shared, true, &mut found, &mut seen);
    if shared {
        found.retain(|n: &SystemNeed| n.public);
    }
    found
}

fn walk(
    c: &Configured,
    index: &std::collections::HashMap<&str, usize>,
    unit: usize,
    inside: bool,
    public: bool,
    found: &mut Vec<SystemNeed>,
    seen: &mut HashSet<(usize, bool)>,
) {
    if !seen.insert((unit, public)) {
        return;
    }
    for (dep, vis) in edges(c, index, unit) {
        let p = public && vis == Visibility::Public;
        match c.units[dep].kind {
            UnitKind::Dep(DepKind::System) => match found.iter_mut().find(|n| n.unit == dep) {
                Some(n) => n.public |= p,
                None => found.push(SystemNeed {
                    unit: dep,
                    public: p,
                }),
            },
            UnitKind::Dep(DepKind::HeaderOnly) => walk(c, index, dep, inside, p, found, seen),
            // A static library inside a shared one: what its public side uses
            // is the shared library's own.
            UnitKind::Lib if inside && p => walk(c, index, dep, inside, p, found, seen),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_is_escaped_for_a_pc_file() {
        assert_eq!(escape("-DNAME=a b"), "-DNAME=a\\ b");
        assert_eq!(escape("-DQ=\"x\""), "-DQ=\\\"x\\\"");
        assert_eq!(escape("-Wl,-rpath,$ORIGIN"), "-Wl,-rpath,$$ORIGIN");
        assert_eq!(escape("a#b\\c"), "a\\#b\\\\c");
        assert_eq!(escape("-O2"), "-O2");
    }

    #[test]
    fn what_forge_reads_back_is_what_was_written() {
        for word in ["-DNAME=a b", "-DQ=\"x y\"", "-I/Program Files/x", "-Da\\b"] {
            let words = crate::deps::system::shell_words(&escape(word));
            assert_eq!(words, [word], "{word}");
        }
    }
}
