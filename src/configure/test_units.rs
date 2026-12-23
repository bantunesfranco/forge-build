//! Test tables (`forge test`): `[test.<name>]` and `[lib.<lib>.test.<name>]`
//! configured like a `bin`, with their programs, names and the rules that only
//! tests have. The link side of a scoped test's full access is computed by
//! `model::test_effective`.
//!
//! Tests are configured in two steps: `configure_tests` after the targets
//! (they need the libs and bins, and merge like a bin does), and
//! `check_tests` once the dependencies are in the unit list and the unit graph
//! is known.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::config::{
    ConfigError,
    key::Visibility,
    schema::{Manifest, Table, TestScope},
    types::{Opt, parse_duration},
    vocab::Os,
};
use crate::discover::{check_patterns, discover_globs};

use super::merge::{Layer, Sourced};
use super::model::{ProfileScalars, TestProgram, TestUnit, Unit, UnitKind};
use super::{
    Cx, LOGICAL, PathCx, ensure_ndebug, exe_dependency_message, invalid,
    logical_dependency_message, root_relative, scalar_bool, scalar_enum, scalar_string, strings,
    unit_deps, unit_origin, unknown_dependency_message, want_str,
};

/// A scoped test already has full access to its library.
pub(super) fn own_lib_message(lib: &str) -> String {
    format!(
        "`deps` lists `{lib}`, the library this test belongs to; a scoped test has full access to it, so remove `{lib}` from `deps`"
    )
}

/// Configures every test table of the manifest.
pub(super) fn configure_tests(
    cx: &Cx,
    m: &Manifest,
    root: &Path,
    profile_tables: &[&Table],
    profile_scalars: &ProfileScalars,
    units: &[Unit],
    shared_removals: &mut BTreeMap<(String, String, String), bool>,
) -> Result<Vec<TestUnit>, ConfigError> {
    let mut tests = Vec::new();
    let mut program_names: HashMap<String, (String, String)> = HashMap::new();
    for (name, decl) in &m.tests {
        let origin = &decl.settings.origin;
        let mut layers = vec![Layer {
            table: &m.workspace.settings,
            alias: None,
        }];
        layers.extend(profile_tables.iter().map(|t| Layer {
            table: t,
            alias: None,
        }));
        layers.push(Layer {
            table: &decl.settings,
            alias: None,
        });
        let (mut merged, _) = cx.merge_unit(layers, None)?;
        for r in &merged.shared_removals {
            *shared_removals
                .entry((r.origin.clone(), r.raw_key.clone(), r.value.clone()))
                .or_default() |= r.removed;
        }
        if !profile_scalars.asserts {
            ensure_ndebug(&mut merged, cx.profile);
        }

        let base = match scalar_string(&merged, "root")? {
            Some(r) => root.join(r),
            None => root.to_path_buf(),
        };
        let paths = PathCx {
            root,
            own_origin: origin,
            own_base: Some(&base),
            other_base: Some(root),
            system_includes: false,
            os: cx.platform.os,
        };
        let private = paths.settings(&merged, Visibility::Private)?;
        let public = paths.settings(&merged, Visibility::Public)?;
        let deps = unit_deps(&merged)?;

        // The library of a scoped test.
        let (lib, lib_unit) = match &decl.scope {
            TestScope::TopLevel => (None, None),
            TestScope::Lib(lib) => {
                for vis in [Visibility::Private, Visibility::Public] {
                    if let Some(s) = merged
                        .list("deps", vis)
                        .iter()
                        .find(|s| s.value.as_str() == Some(lib))
                    {
                        return Err(ConfigError::at_key(
                            &s.origin,
                            &s.raw_key,
                            own_lib_message(lib),
                        ));
                    }
                }
                let index = units
                    .iter()
                    .position(|u| {
                        u.name == *lib
                            && matches!(
                                u.kind,
                                UnitKind::Lib | UnitKind::SharedLib | UnitKind::InterfaceLib
                            )
                    })
                    .ok_or_else(|| {
                        ConfigError::invalid(origin, format!("internal error: no library `{lib}`"))
                    })?;
                (Some(lib.clone()), Some(index))
            }
        };

        // `sources` as for a bin: its own patterns are relative to `root`, the
        // workspace's to the manifest directory. `programs` is the test's own.
        let mut own_patterns = Vec::new();
        let mut outer_patterns = Vec::new();
        let mut own_key: Option<&Sourced> = None;
        let mut outer_key: Option<&Sourced> = None;
        for s in merged.list("sources", Visibility::Private) {
            let pattern = want_str(s)?.to_string();
            if s.origin == *origin {
                own_patterns.push(pattern);
                own_key.get_or_insert(s);
            } else {
                outer_patterns.push(pattern);
                outer_key.get_or_insert(s);
            }
        }
        let mut program_patterns = Vec::new();
        let program_key = merged.list("programs", Visibility::Private).first();
        for s in merged.list("programs", Visibility::Private) {
            program_patterns.push(want_str(s)?.to_string());
        }
        let error_at = |from: Option<&Sourced>, key: &str, message: String| match from {
            Some(s) => ConfigError::at(origin, &s.origin, Some(s.raw_key.as_str()), message),
            None => ConfigError::at_key(origin, key, message),
        };

        let mut shared = discover_globs(root, &base, &own_patterns)?;
        shared.extend(discover_globs(root, root, &outer_patterns)?);
        shared.sort();
        shared.dedup();
        let program_files = discover_globs(root, &base, &program_patterns)?;
        if shared.is_empty() && program_files.is_empty() {
            let mut written = Vec::new();
            for (key, patterns) in [("sources", &own_patterns), ("programs", &program_patterns)] {
                if !patterns.is_empty() {
                    written.push(format!("`{key}`: {}", patterns.join(", ")));
                }
            }
            if written.is_empty() && outer_patterns.is_empty() {
                return Err(ConfigError::invalid(
                    origin,
                    "a test needs `sources` or `programs`",
                ));
            }
            let (from, key) = if own_patterns.is_empty() && program_patterns.is_empty() {
                written.push(format!("`sources`: {}", outer_patterns.join(", ")));
                (outer_key, "sources")
            } else if own_patterns.is_empty() {
                (program_key, "programs")
            } else {
                (own_key, "sources")
            };
            return Err(error_at(
                from,
                key,
                format!(
                    "`sources` and `programs` matched no C/C++ files ({}; relative to {})",
                    written.join("; "),
                    root_relative(root, &base).display()
                ),
            ));
        }
        check_patterns("sources", root, &base, &own_patterns, &shared)
            .map_err(|message| error_at(own_key, "sources", message))?;
        check_patterns("sources", root, root, &outer_patterns, &shared)
            .map_err(|message| error_at(outer_key, "sources", message))?;
        check_patterns("programs", root, &base, &program_patterns, &program_files)
            .map_err(|message| error_at(program_key, "programs", message))?;
        // Without this the table would silently become one sources-only program.
        if program_files.is_empty() && !program_patterns.is_empty() {
            return Err(error_at(
                program_key,
                "programs",
                format!(
                    "`programs` of test {name} matches no files ({}; relative to {})",
                    program_patterns.join(", "),
                    root_relative(root, &base).display()
                ),
            ));
        }

        if let Some(file) = program_files.iter().find(|f| shared.contains(f)) {
            return Err(error_at(
                program_key,
                "programs",
                format!(
                    "`{}` matches both `sources` and `programs`; a file is one or the other (`programs` makes it a program of its own, `sources` is linked into every program)",
                    file.display()
                ),
            ));
        }
        // Two programs of one table named the same.
        let mut stems: HashMap<String, &PathBuf> = HashMap::new();
        for file in &program_files {
            let stem = file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(first) = stems.insert(output_key(&stem, cx.platform.os), file) {
                return Err(error_at(
                    program_key,
                    "programs",
                    format!(
                        "`{}` and `{}` have the same name `{stem}`, so both would be the program `{name}/{stem}`; rename one of the files",
                        first.display(),
                        file.display()
                    ),
                ));
            }
        }

        // Test code in a lib or bin would be built into it.
        for (files, from, key) in [
            (&shared, own_key.or(outer_key), "sources"),
            (&program_files, program_key, "programs"),
        ] {
            for file in files {
                if let Some(other) = units.iter().find(|u| {
                    matches!(u.kind, UnitKind::Lib | UnitKind::SharedLib | UnitKind::Bin)
                        && u.sources.contains(file)
                }) {
                    return Err(error_at(
                        from,
                        key,
                        format!(
                            "`{}` is also a source of `{}`: the test code would be built into it (and a second `main` into the program); narrow the `sources` of `{}`, or move the file",
                            file.display(),
                            unit_origin(other),
                            unit_origin(other),
                        ),
                    ));
                }
            }
        }

        let programs = if program_files.is_empty() {
            vec![TestProgram {
                name: name.clone(),
                entry: None,
            }]
        } else {
            program_files
                .iter()
                .map(|file| TestProgram {
                    name: format!(
                        "{name}/{}",
                        file.file_stem().unwrap_or_default().to_string_lossy()
                    ),
                    entry: Some(file.clone()),
                })
                .collect()
        };

        let mut labels = Vec::new();
        for s in merged.list("labels", Visibility::Private) {
            let label = want_str(s)?;
            if label.contains(':') {
                return Err(invalid(
                    s,
                    format!("label `{label}` cannot contain `:` (reserved for selecting tests)"),
                ));
            }
            labels.push(label.to_string());
        }
        let args = strings(merged.list("args", Visibility::Private))?
            .into_iter()
            .map(str::to_string)
            .collect();
        let timeout = merged
            .scalar("timeout")
            .map(|s| parse_duration(want_str(s)?).map_err(|e| invalid(s, e)))
            .transpose()?;

        let unit = Unit {
            name: name.clone(),
            kind: UnitKind::Bin,
            deps,
            private,
            public,
            base_dir: base,
            sources: shared,
            warnings: scalar_enum(&merged, "warnings")?,
            warnings_as_errors: scalar_bool(&merged, "warnings_as_errors")?.unwrap_or(false),
            opt: scalar_enum::<Opt>(&merged, "opt")?,
            // Test tables take no `output`: programs are named by the table.
            output: name.clone(),
            subsystem: scalar_enum(&merged, "subsystem")?,
            dep: None,
            merged,
        };
        // Programs of different tables can name one file too (`Smoke` and
        // `smoke` on Windows).
        for program in &programs {
            if let Some(other) = program_names.insert(
                output_key(&program.name, cx.platform.os),
                (name.clone(), program.name.clone()),
            ) {
                return Err(ConfigError::at_key(
                    origin,
                    "programs",
                    format!(
                        "program `{}` of test {name} and program `{}` of test {} would be the same file on Windows (file names ignore case); rename one",
                        program.name, other.1, other.0
                    ),
                ));
            }
        }
        tests.push(TestUnit {
            name: name.clone(),
            origin: origin.clone(),
            lib,
            lib_unit,
            unit,
            labels,
            args,
            timeout,
            programs,
        });
    }
    Ok(tests)
}

/// A program's file name as the file system compares it: Windows ignores case.
fn output_key(name: &str, os: Os) -> String {
    if os == Os::Windows {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

/// A scoped test links its library's objects, so the library must not come in a
/// second way, through a dependency of the test (spec "Full access").
pub(super) fn check_tests(units: &[Unit], tests: &[TestUnit]) -> Result<(), ConfigError> {
    let index: HashMap<&str, usize> = units
        .iter()
        .enumerate()
        .map(|(i, u)| (u.name.as_str(), i))
        .collect();
    // The names a lookup (`${option.dep}`) produced were not validated with
    // the literal ones.
    for t in tests {
        let origin = &t.origin;
        for (dep, _) in &t.unit.deps {
            match index.get(dep.as_str()) {
                Some(&i) if units[i].kind == UnitKind::Bin => {
                    return Err(ConfigError::at_key(
                        origin,
                        "deps",
                        exe_dependency_message(dep),
                    ));
                }
                Some(_) => {}
                None if LOGICAL.contains(&dep.as_str()) => {
                    return Err(ConfigError::at_key(
                        origin,
                        "deps",
                        logical_dependency_message(dep),
                    ));
                }
                None => {
                    return Err(ConfigError::at_key(
                        origin,
                        "deps",
                        unknown_dependency_message(dep),
                    ));
                }
            }
        }
    }
    for t in tests {
        let (Some(lib), Some(lib_unit)) = (&t.lib, t.lib_unit) else {
            continue;
        };
        for (dep, _) in &t.unit.deps {
            let Some(&start) = index.get(dep.as_str()) else {
                continue;
            };
            let mut seen = HashSet::new();
            if let Some(path) = path_to(units, &index, start, lib_unit, &mut seen) {
                let mut names = vec![t.name.as_str()];
                names.extend(path.iter().map(|i| units[*i].name.as_str()));
                return Err(ConfigError::at_key(
                    &t.origin,
                    "deps",
                    format!(
                        "library `{lib}` is reached a second way: {}; this test links the objects of `{lib}` itself, so the program would contain it twice (two copies of its globals); drop `{dep}` from `deps`",
                        names.join(" -> ")
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// The units from `from` to `to`, both included, along dependency edges of any
/// kind.
fn path_to(
    units: &[Unit],
    index: &HashMap<&str, usize>,
    from: usize,
    to: usize,
    seen: &mut HashSet<usize>,
) -> Option<Vec<usize>> {
    if from == to {
        return Some(vec![from]);
    }
    if !seen.insert(from) {
        return None;
    }
    for (dep, _) in &units[from].deps {
        let Some(&next) = index.get(dep.as_str()) else {
            continue;
        };
        if let Some(mut rest) = path_to(units, index, next, to, seen) {
            rest.insert(0, from);
            return Some(rest);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{
        configure,
        model::{Configured, Invocation, TestUnit, test_effective},
    };
    use super::*;
    use crate::config::{
        flat::parse_flat,
        schema::parse_manifest,
        vocab::{Arch, Compiler, Os, Platform},
    };

    const LINUX: Platform = Platform {
        os: Os::Linux,
        arch: Arch::X86_64,
        compiler: Compiler::Gcc,
    };
    const WINDOWS: Platform = Platform {
        os: Os::Windows,
        arch: Arch::X86_64,
        compiler: Compiler::Msvc,
    };

    fn run(src: &str, files: &[&str], platform: Platform) -> Result<Configured, ConfigError> {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        for f in files {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
        let m = parse_manifest(parse_flat(src).unwrap()).unwrap();
        configure(
            &m,
            &root,
            &Invocation::default(),
            platform,
            &BTreeMap::new(),
        )
    }

    fn cfg(src: &str, files: &[&str]) -> Configured {
        run(src, files, LINUX).unwrap()
    }

    fn err(src: &str, files: &[&str]) -> String {
        run(src, files, LINUX).unwrap_err().to_string()
    }

    fn test<'a>(c: &'a Configured, name: &str) -> &'a TestUnit {
        c.tests
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no test `{name}`"))
    }

    fn programs(t: &TestUnit) -> Vec<(&str, Option<&str>)> {
        t.programs
            .iter()
            .map(|p| (p.name.as_str(), p.entry.as_deref().and_then(|e| e.to_str())))
            .collect()
    }

    fn paths(t: &TestUnit) -> Vec<&str> {
        t.unit.sources.iter().map(|p| p.to_str().unwrap()).collect()
    }

    fn unit_index(c: &Configured, name: &str) -> usize {
        c.units.iter().position(|u| u.name == name).unwrap()
    }

    fn names(c: &Configured, units: &[usize]) -> Vec<String> {
        units.iter().map(|u| c.units[*u].name.clone()).collect()
    }

    fn has_define(s: &crate::configure::model::Settings, name: &str) -> bool {
        s.defines.iter().any(|d| d.name == name)
    }

    const ENGINE: &str = r#"
[lib.engine]
root = "engine"
sources = ["src/**/*.cpp"]
"#;

    #[test]
    fn a_manifest_without_tests_has_none() {
        let c = cfg(ENGINE, &["engine/src/a.cpp"]);
        assert!(c.tests.is_empty());
        assert_eq!(c.units.len(), 1);
    }

    #[test]
    fn one_program_named_after_the_table() {
        let c = cfg(
            "[test.smoke]\nsources = [\"tests/*.cpp\"]\nlabels = [\"fast\", \"unit\"]\nargs = [\"--data\", \"x\", \"--other\", \"x\"]\n",
            &["tests/a.cpp", "tests/b.cpp"],
        );
        let t = test(&c, "smoke");
        assert_eq!(programs(t), vec![("smoke", None)]);
        assert_eq!(paths(t), vec!["tests/a.cpp", "tests/b.cpp"]);
        assert_eq!(t.lib, None);
        assert_eq!(t.lib_unit, None);
        assert_eq!(t.origin, "test.smoke");
        assert_eq!(t.labels, vec!["fast", "unit"]);
        // A repeated argument stays.
        assert_eq!(t.args, vec!["--data", "x", "--other", "x"]);
        assert_eq!(t.timeout, None);
        // Tests are not units: nothing that walks the units sees them.
        assert!(c.units.is_empty());
    }

    #[test]
    fn programs_are_named_after_their_files() {
        let src = format!(
            "{ENGINE}
[lib.engine.test.unit]
programs = [\"engine/tests/*.cpp\"]
sources = [\"engine/tests/support/*.cpp\"]

[test.scenes]
programs = [\"tests/scenes/*.cpp\"]
sources = [\"tests/common.cpp\"]
"
        );
        let c = cfg(
            &src,
            &[
                "engine/src/a.cpp",
                "engine/tests/pool.cpp",
                "engine/tests/vec.cpp",
                "engine/tests/support/helper.cpp",
                "tests/scenes/loader.cpp",
                "tests/common.cpp",
            ],
        );
        let unit = test(&c, "engine/unit");
        assert_eq!(
            programs(unit),
            vec![
                ("engine/unit/pool", Some("engine/tests/pool.cpp")),
                ("engine/unit/vec", Some("engine/tests/vec.cpp")),
            ]
        );
        assert_eq!(paths(unit), vec!["engine/tests/support/helper.cpp"]);
        assert_eq!(unit.lib.as_deref(), Some("engine"));
        assert_eq!(unit.lib_unit, Some(unit_index(&c, "engine")));
        assert_eq!(unit.origin, "lib.engine.test.unit");

        let scenes = test(&c, "scenes");
        assert_eq!(
            programs(scenes),
            vec![("scenes/loader", Some("tests/scenes/loader.cpp"))]
        );
        assert_eq!(paths(scenes), vec!["tests/common.cpp"]);
    }

    #[test]
    fn programs_without_sources_are_enough() {
        let c = cfg("[test.t]\nprograms = [\"t/*.cpp\"]\n", &["t/a.cpp"]);
        assert_eq!(programs(test(&c, "t")), vec![("t/a", Some("t/a.cpp"))]);
        assert!(test(&c, "t").unit.sources.is_empty());
    }

    #[test]
    fn two_programs_with_one_stem_are_an_error() {
        let e = err(
            "[test.t]\nprograms = [\"t/**/*.cpp\"]\n",
            &["t/a/x.cpp", "t/b/x.cpp"],
        );
        assert!(
            e.contains("test.t")
                && e.contains("t/a/x.cpp")
                && e.contains("t/b/x.cpp")
                && e.contains("same name `x`")
                && e.contains("`t/x`"),
            "{e}"
        );
    }

    #[test]
    fn a_file_matching_both_globs_is_an_error() {
        let e = err(
            "[test.t]\nprograms = [\"t/*.cpp\"]\nsources = [\"t/**/*.cpp\"]\n",
            &["t/a.cpp", "t/h/b.cpp"],
        );
        assert!(
            e.contains("test.t") && e.contains("`t/a.cpp` matches both `sources` and `programs`"),
            "{e}"
        );
    }

    #[test]
    fn a_table_needs_a_matching_file() {
        let e = err("[test.t]\nsources = [\"t/*.cpp\"]\n", &["u/a.cpp"]);
        assert!(
            e.starts_with("test.t: ")
                && e.contains("matched no C/C++ files")
                && e.contains("t/*.cpp"),
            "{e}"
        );
        let e = err(
            "[test.t]\nsources = [\"t/*.cpp\"]\nprograms = [\"p/*.cpp\"]\n",
            &["u/a.cpp"],
        );
        assert!(e.contains("t/*.cpp") && e.contains("p/*.cpp"), "{e}");
        let e = err("[test.t]\ndeps = []\n", &[]);
        assert!(e.contains("needs `sources` or `programs`"), "{e}");
    }

    #[test]
    fn explicit_files_must_exist() {
        let e = err(
            "[test.t]\nsources = [\"a.cpp\"]\nprograms = [\"p/main.cpp\", \"p/nope.cpp\"]\n",
            &["a.cpp", "p/main.cpp"],
        );
        assert!(
            e.contains("`programs` entry `p/nope.cpp` matches no C/C++ file"),
            "{e}"
        );
        let e = err(
            "[test.t]\nsources = [\"../a.cpp\"]\nprograms = [\"p/main.cpp\"]\n",
            &["p/main.cpp"],
        );
        assert!(e.contains("cannot contain `..`"), "{e}");
    }

    #[test]
    fn timeout_resolves_per_platform() {
        let src = "[test.t]\nsources = [\"a.cpp\"]\ntimeout = \"2m\"\ntimeout.windows = \"4m\"\n";
        let on = |p| run(src, &["a.cpp"], p).unwrap().tests[0].timeout;
        assert_eq!(on(LINUX), Some(Duration::from_secs(120)));
        // The conditioned value beats the unconditioned one.
        assert_eq!(on(WINDOWS), Some(Duration::from_secs(240)));

        let only = "[test.t]\nsources = [\"a.cpp\"]\ntimeout.windows = \"500ms\"\n";
        assert_eq!(
            run(only, &["a.cpp"], WINDOWS).unwrap().tests[0].timeout,
            Some(Duration::from_millis(500))
        );
        assert_eq!(run(only, &["a.cpp"], LINUX).unwrap().tests[0].timeout, None);
    }

    #[test]
    fn a_conditioned_list_adds_to_the_list() {
        let c = run(
            "[test.t]\nsources = [\"a.cpp\"]\nlabels = [\"a\"]\nlabels.windows = [\"w\"]\nargs = [\"-x\"]\nargs.windows = [\"-w\"]\n",
            &["a.cpp"],
            WINDOWS,
        )
        .unwrap();
        assert_eq!(c.tests[0].labels, vec!["a", "w"]);
        assert_eq!(c.tests[0].args, vec!["-x", "-w"]);
    }

    #[test]
    fn programs_that_match_no_file_are_an_error_not_a_sources_only_program() {
        let e = err(
            "[test.t]\nsources = [\"harness.cpp\"]\nprograms = [\"missing/*.cpp\"]\n",
            &["harness.cpp"],
        );
        assert!(
            e.starts_with("test.t: ")
                && e.contains("`programs` of test t matches no files")
                && e.contains("missing/*.cpp"),
            "{e}"
        );
        // No active `programs` is the sources-only table, and a `programs`
        // for another platform is not active.
        let c = cfg("[test.t]\nsources = [\"harness.cpp\"]\n", &["harness.cpp"]);
        assert_eq!(programs(test(&c, "t")), vec![("t", None)]);
        let c = cfg(
            "[test.t]\nsources = [\"harness.cpp\"]\nprograms.macos = [\"missing/*.cpp\"]\n",
            &["harness.cpp"],
        );
        assert_eq!(programs(test(&c, "t")), vec![("t", None)]);
    }

    #[test]
    fn deps_from_a_lookup_are_validated_for_every_test() {
        let src = |dep: &str, extra: &str| {
            format!(
                "[option.dep]\ntype = \"string\"\ndefault = \"{dep}\"\n[lib.core]\nsources = [\"core.cpp\"]\n[bin.app]\nsources = [\"app.cpp\"]\n[test.other]\nsources = [\"o.cpp\"]\n{extra}[test.t]\nsources = [\"t.cpp\"]\ndeps = [\"${{option.dep}}\"]\n"
            )
        };
        let files = ["core.cpp", "app.cpp", "o.cpp", "t.cpp"];
        let e = err(&src("missing", ""), &files);
        assert!(
            e.starts_with("test.t: ") && e.contains("unknown dependency `missing`"),
            "{e}"
        );
        let e = err(&src("app", ""), &files);
        assert!(e.contains("cannot depend on an executable `app`"), "{e}");
        // A test is not a dependency either.
        let e = err(&src("other", ""), &files);
        assert!(e.contains("unknown dependency `other`"), "{e}");
        let e = err(&src("math", ""), &files);
        assert!(e.contains("is a system library"), "{e}");
        // A scoped test too.
        let scoped = format!(
            "{ENGINE}[option.dep]\ntype = \"string\"\ndefault = \"missing\"\n[lib.engine.test.unit]\nsources = [\"engine/t.cpp\"]\ndeps = [\"${{option.dep}}\"]\n"
        );
        let e = err(&scoped, &["engine/src/a.cpp", "engine/t.cpp"]);
        assert!(
            e.starts_with("lib.engine.test.unit: ") && e.contains("unknown dependency `missing`"),
            "{e}"
        );
        // A library is fine.
        let c = cfg(&src("core", ""), &files);
        assert_eq!(test(&c, "t").unit.deps.len(), 1);
    }

    #[test]
    fn program_names_that_differ_only_in_case_collide_on_windows_only() {
        let same_table = "[test.t]\nprograms = [\"a/*.cpp\", \"b/*.cpp\"]\n";
        let files = ["a/Smoke.cpp", "b/smoke.cpp"];
        let e = run(same_table, &files, WINDOWS).unwrap_err().to_string();
        assert!(
            e.starts_with("test.t: ") && e.contains("have the same name"),
            "{e}"
        );
        let c = cfg(same_table, &files);
        assert_eq!(c.tests[0].programs.len(), 2);

        // Two tables: `Smoke` and `smoke` are one file on Windows.
        let tables = "[test.Smoke]\nsources = [\"a.cpp\"]\n[test.smoke]\nsources = [\"b.cpp\"]\n";
        let e = run(tables, &["a.cpp", "b.cpp"], WINDOWS)
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("would be the same file on Windows")
                && e.contains("`Smoke`")
                && e.contains("`smoke`"),
            "{e}"
        );
        assert_eq!(cfg(tables, &["a.cpp", "b.cpp"]).tests.len(), 2);
    }

    #[test]
    fn test_keys_are_checked_under_any_condition() {
        let base = "[test.t]\nsources = [\"a.cpp\"]\n";
        for (extra, expect) in [
            ("args.macos = [\"${bogus}\"]\n", "bogus"),
            (
                "programs.macos = [\"${option.nope}/*.cpp\"]\n",
                "unknown option `nope`",
            ),
            ("warnings.macos = \"loud\"\n", "warnings.macos"),
            ("defines.macos = [\"1BAD\"]\n", "defines.macos"),
        ] {
            let e = err(&format!("{base}{extra}"), &["a.cpp"]);
            assert!(
                e.starts_with("test.t: ") && e.contains(expect),
                "{extra}: {e}"
            );
        }
    }

    #[test]
    fn a_scoped_test_may_not_list_its_own_library() {
        for key in ["deps", "deps.public", "deps.windows"] {
            let src = format!(
                "{ENGINE}\n[lib.engine.test.unit]\nsources = [\"engine/t.cpp\"]\n{key} = [\"engine\"]\n"
            );
            let e = err(&src, &["engine/src/a.cpp", "engine/t.cpp"]);
            assert!(
                e.starts_with("lib.engine.test.unit: ")
                    && e.contains("`deps` lists `engine`")
                    && e.contains("full access"),
                "{key}: {e}"
            );
        }
        // Another library, or the same name in a top-level test, is fine.
        let c = cfg(
            &format!(
                "{ENGINE}\n[lib.core]\nsources = [\"core.cpp\"]\n[lib.engine.test.unit]\nsources = [\"engine/t.cpp\"]\ndeps = [\"core\"]\n[test.api]\nsources = [\"api.cpp\"]\ndeps = [\"engine\"]\n"
            ),
            &["engine/src/a.cpp", "engine/t.cpp", "core.cpp", "api.cpp"],
        );
        assert_eq!(c.tests.len(), 2);
    }

    const RENDER: &str = r#"
[lib.engine]
root = "engine"
sources = ["src/**/*.cpp"]
[lib.renderer]
sources = ["renderer/*.cpp"]
deps = ["engine"]
kind = "shared"
"#;
    const RENDER_FILES: &[&str] = &["engine/src/a.cpp", "renderer/r.cpp", "engine/t.cpp"];

    #[test]
    fn the_library_reached_a_second_way_is_an_error() {
        let e = err(
            &format!(
                "{RENDER}[lib.engine.test.unit]\nsources = [\"engine/t.cpp\"]\ndeps = [\"renderer\"]\n"
            ),
            RENDER_FILES,
        );
        assert!(
            e.contains("lib.engine.test.unit")
                && e.contains("engine/unit -> renderer -> engine")
                && e.contains("reached a second way"),
            "{e}"
        );
        // Through two hops, and through a header-only library.
        let e = err(
            &format!(
                "{RENDER}[lib.facade]\ninclude.public = [\"f\"]\ndeps.public = [\"renderer\"]\n[lib.engine.test.unit]\nsources = [\"engine/t.cpp\"]\ndeps = [\"facade\"]\n"
            ),
            RENDER_FILES,
        );
        assert!(
            e.contains("engine/unit -> facade -> renderer -> engine"),
            "{e}"
        );
        // A top-level test uses the library through its public API, however it gets there.
        let c = cfg(
            &format!(
                "{RENDER}[test.t]\nsources = [\"engine/t.cpp\"]\ndeps = [\"renderer\", \"engine\"]\n"
            ),
            RENDER_FILES,
        );
        assert_eq!(c.tests.len(), 1);
    }

    #[test]
    fn a_file_of_a_test_in_a_lib_or_bin_is_an_error() {
        // The library's glob picks up the test file.
        let e = err(
            &format!("{ENGINE}[lib.engine.test.unit]\nprograms = [\"engine/src/*_test.cpp\"]\n"),
            &["engine/src/a.cpp", "engine/src/pool_test.cpp"],
        );
        assert!(
            e.starts_with("lib.engine.test.unit: ")
                && e.contains("engine/src/pool_test.cpp")
                && e.contains("lib.engine")
                && e.contains("also a source"),
            "{e}"
        );
        // A shared source of a top-level test that a bin compiles.
        let e = err(
            "[bin.app]\nsources = [\"src/*.cpp\"]\n[test.t]\nsources = [\"src/util.cpp\"]\nprograms = [\"t/*.cpp\"]\n",
            &["src/main.cpp", "src/util.cpp", "t/a.cpp"],
        );
        assert!(
            e.starts_with("test.t: ") && e.contains("src/util.cpp") && e.contains("bin.app"),
            "{e}"
        );
        // The same file in two test tables is a shared helper.
        let c = cfg(
            "[test.a]\nsources = [\"t/helper.cpp\", \"t/a.cpp\"]\n[test.b]\nsources = [\"t/helper.cpp\", \"t/b.cpp\"]\n",
            &["t/helper.cpp", "t/a.cpp", "t/b.cpp"],
        );
        assert_eq!(c.tests.len(), 2);
    }

    const FULL: &str = r#"
[lib.engine]
root = "engine"
sources = ["src/**/*.cpp"]
include.public = ["include"]
include = ["src"]
defines = ["ENGINE_INTERNAL"]
defines.public = ["ENGINE_API"]
flags = ["-fno-exceptions"]
warnings = "high"
warnings_as_errors = true
deps = ["core"]
system = ["math"]
link_flags = ["-Wl,--as-needed"]
[lib.core]
sources = ["core/*.cpp"]
include.public = ["core/include"]
defines.public = ["CORE_API"]
[lib.other]
sources = ["other/*.cpp"]
[lib.engine.test.unit]
programs = ["engine/tests/*.cpp"]
deps = ["core", "other"]
defines = ["TESTING"]
"#;
    const FULL_FILES: &[&str] = &[
        "engine/src/a.cpp",
        "core/c.cpp",
        "other/o.cpp",
        "engine/tests/pool.cpp",
    ];

    #[test]
    fn a_scoped_test_compiles_with_everything_the_library_does() {
        let c = cfg(FULL, FULL_FILES);
        let t = test(&c, "engine/unit");
        let e = test_effective(&c, t);
        // Private and public sides of the library, and what its dependencies export.
        assert!(has_define(&e.compile, "ENGINE_INTERNAL"));
        assert!(has_define(&e.compile, "ENGINE_API"));
        assert!(has_define(&e.compile, "CORE_API"));
        assert!(has_define(&e.compile, "TESTING"));
        let include: Vec<&str> = e
            .compile
            .include
            .iter()
            .map(|i| i.path.to_str().unwrap())
            .collect();
        assert!(include.contains(&"engine/src"), "{include:?}");
        assert!(include.contains(&"engine/include"), "{include:?}");
        assert!(include.contains(&"core/include"), "{include:?}");
        assert!(e.compile.flags.contains(&"-fno-exceptions".to_string()));
        // The warnings of the library stay with the library.
        assert_eq!(t.unit.warnings, None);
        assert!(!t.unit.warnings_as_errors);
        assert_eq!(
            unit(&c, "engine").warnings.map(|w| w.as_str()),
            Some("high")
        );
    }

    fn unit<'a>(c: &'a Configured, name: &str) -> &'a Unit {
        &c.units[unit_index(c, name)]
    }

    #[test]
    fn a_top_level_test_sees_the_public_api_only() {
        let src = format!("{FULL}[test.api]\nsources = [\"api.cpp\"]\ndeps = [\"engine\"]\n");
        let c = cfg(&src, &[FULL_FILES, &["api.cpp"]].concat());
        let t = test(&c, "api");
        let e = test_effective(&c, t);
        assert!(has_define(&e.compile, "ENGINE_API"));
        // `core` is a private dependency of `engine`: not exported to its dependents.
        assert!(!has_define(&e.compile, "CORE_API"));
        assert!(!has_define(&e.compile, "ENGINE_INTERNAL"));
        assert_eq!(e.link_objects, None);
        assert_eq!(names(&c, &e.link_units), vec!["engine", "core"]);
    }

    #[test]
    fn a_shared_library_test_gets_the_building_define() {
        let c = cfg(
            "[lib.my-engine]\nsources = [\"e/*.cpp\"]\nkind = \"shared\"\n[lib.my-engine.test.unit]\nsources = [\"t.cpp\"]\n",
            &["e/a.cpp", "t.cpp"],
        );
        let t = test(&c, "my-engine/unit");
        let e = test_effective(&c, t);
        assert!(has_define(&e.compile, "MY_ENGINE_BUILDING"));
        assert!(has_define(&e.compile, "MY_ENGINE_SHARED"));
    }

    #[test]
    fn a_scoped_test_links_the_objects_and_merged_inputs() {
        let c = cfg(FULL, FULL_FILES);
        let t = test(&c, "engine/unit");
        let e = test_effective(&c, t);
        assert_eq!(e.link_objects, Some(unit_index(&c, "engine")));
        // `core` is a dependency of both the library and the test: linked once.
        // The library itself is only linked through its objects.
        let linked = names(&c, &e.link_units);
        assert_eq!(linked.len(), 2, "{linked:?}");
        assert!(linked.contains(&"core".to_string()) && linked.contains(&"other".to_string()));
        assert!(!linked.contains(&"engine".to_string()));
        assert!(
            e.link_flags.contains(&"-Wl,--as-needed".to_string()),
            "{:?}",
            e.link_flags
        );
        assert!(!e.link_system.is_empty());
    }

    #[test]
    fn a_header_only_library_has_no_objects() {
        let c = cfg(
            "[lib.h]\ninclude.public = [\"h\"]\ndefines = [\"PRIV\"]\n[lib.h.test.unit]\nsources = [\"t.cpp\"]\n",
            &["t.cpp"],
        );
        let e = test_effective(&c, test(&c, "h/unit"));
        assert_eq!(e.link_objects, None);
        assert!(has_define(&e.compile, "PRIV"));
    }
}
