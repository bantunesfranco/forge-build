//! The typed manifest (spec 0.3).
//!
//! `read_manifest` turns the flat-key TOML table into a [`Manifest`] and
//! reports every unknown table and key; `parse_manifest` gives the first.
//! Setting values stay raw `toml::Value`s because lookups (`${option.x}`) are
//! expanded later; only structural keys (`kind`, `git`, `type`, `when`, ...)
//! are validated here.

use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::path::PathBuf;
use std::time::Duration;

use super::flat::Locations;
use super::key::{Key, KeyRule, parse_key};
use super::types::{DepKind, parse_duration};
use super::vocab::{Arch, Axis, CompilerCond, Condition, Os, Platform};
use super::{ConfigError, keep};

// ---------------------------------------------------------------- types

/// One setting: the parsed key, the key as written, and its raw value.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub key: Key,
    pub raw_key: String,
    pub value: toml::Value,
}

/// A table of settings. Entries are in the order `toml::Table` yields them,
/// which is alphabetical by key (no `preserve_order`); the merge step sorts by
/// condition rank, so file order carries no meaning.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    /// Where the table came from, e.g. `lib.engine` or `feature.simd.avx2`.
    pub origin: String,
    pub entries: Vec<Entry>,
}

impl Table {
    /// Entries whose key name is `name`, with any suffixes.
    pub fn scalar(&self, name: &str) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.key.name == name)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Workspace {
    pub name: String,
    pub version: String,
    pub c: Option<String>,
    pub cxx: Option<String>,
    pub requires: BTreeMap<String, String>,
    pub settings: Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionType {
    Bool,
    Enum,
    String,
    Int,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OptionDecl {
    pub ty: OptionType,
    pub values: Vec<String>,
    pub defaults: Vec<(Option<Condition>, toml::Value)>,
    pub doc: Option<String>,
}

/// A feature guard: every set axis must match (implicit AND).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct When {
    pub os: Option<Os>,
    pub compiler: Option<CompilerCond>,
    pub arch: Option<Arch>,
}

impl When {
    pub fn matches(&self, p: &Platform) -> bool {
        self.os.is_none_or(|o| o == p.os)
            && self.compiler.is_none_or(|c| c.matches(p.compiler))
            && self.arch.is_none_or(|a| a == p.arch)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeatureBody {
    pub when: When,
    pub settings: Table,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FeatureDecl {
    /// A feature with no matching option: always on when listed.
    Bundle(FeatureBody),
    /// A feature named like an option: one body per option value.
    Variants(BTreeMap<String, FeatureBody>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum DepSource {
    Git {
        url: String,
        rev: String,
    },
    Path(PathBuf),
    /// `system` kind: found on the host.
    Host,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DependencyDecl {
    pub kind: DepKind,
    pub source: DepSource,
    pub alias: Option<toml::Value>,
    pub find: Option<String>,
    pub system_headers: bool,
    /// Names from `expose = { target = ... }`.
    pub expose: Vec<String>,
    /// Every other key, including `options`, `files`, `libs`, `lib_dir`, `root`.
    pub settings: Table,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Lib,
    Bin,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TargetDecl {
    pub kind: TargetKind,
    pub settings: Table,
}

/// Where a test table is written. This decides what the test may see of
/// libraries: a scoped test has full access to its library, a top-level test
/// only the public API through `deps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestScope {
    /// `[test.<name>]`.
    TopLevel,
    /// `[lib.<lib>.test.<name>]`, with the name of the library.
    Lib(String),
}

/// A test table: `[test.<name>]` or `[lib.<lib>.test.<name>]`.
#[derive(Debug, Clone, PartialEq)]
pub struct TestDecl {
    /// The full name: `<name>` for a top-level table, `<lib>/<name>` for a scoped one.
    pub name: String,
    pub scope: TestScope,
    /// Every key of the table, including `programs`, `labels`, `args` and
    /// `timeout`, with the suffixes as written. Nothing of the library's own
    /// table is in here, even for a scoped test.
    pub settings: Table,
    /// The `timeout` keys, each with the condition it was written under.
    pub timeouts: Vec<(Option<Condition>, Duration)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Manifest {
    pub workspace: Workspace,
    pub options: BTreeMap<String, OptionDecl>,
    pub features: BTreeMap<String, FeatureDecl>,
    pub profiles: BTreeMap<String, Table>,
    pub dependencies: BTreeMap<String, DependencyDecl>,
    pub targets: BTreeMap<String, TargetDecl>,
    /// Test tables by full name (`scenes`, `engine/unit`). Not in `targets`:
    /// configuring and building ignore them until `forge test` uses them.
    pub tests: BTreeMap<String, TestDecl>,
    /// Where the tables and keys are in the file; empty unless the manifest was read by `config::load`.
    pub locations: Locations,
}

/// What could not be read into the [`Manifest`]. The names of its tables still
/// count as declared, so that nothing which names one is called wrong too.
#[derive(Debug, Default)]
pub(crate) struct Unread {
    pub libs: BTreeSet<String>,
    pub bins: BTreeSet<String>,
    pub tests: BTreeSet<String>,
    pub dependencies: BTreeSet<String>,
    pub features: BTreeSet<String>,
    pub options: BTreeSet<String>,
    /// The names under a header forge does not know, which may be a known one
    /// misspelled.
    pub misplaced: BTreeSet<String>,
    /// The settings of the tables left out of the manifest, to check them still.
    pub tables: Vec<Table>,
}

// ---------------------------------------------------------------- key rules

const VIS_LISTS: &[&str] = &[
    "include",
    "defines",
    "flags",
    "link_flags",
    "system",
    "deps",
];
const TARGET_LISTS_NOVIS: &[&str] = &["sources", "features"];
const TARGET_SCALARS: &[&str] = &["warnings", "warnings_as_errors", "opt", "output"];
const BIN_SCALARS: &[&str] = &[
    "warnings",
    "warnings_as_errors",
    "opt",
    "output",
    "subsystem",
];
/// A test table takes every `bin` key except `output`, and these.
const TEST_LISTS_NOVIS: &[&str] = &["sources", "features", "programs", "labels", "args"];
const TEST_SCALARS: &[&str] = &[
    "warnings",
    "warnings_as_errors",
    "opt",
    "subsystem",
    "timeout",
];
const WORKSPACE_SCALARS: &[&str] = &["warnings", "warnings_as_errors"];
const WORKSPACE_PLAIN: &[&str] = &["name", "version", "c", "cxx", "requires"];
const PROFILE_VIS_LISTS: &[&str] = &["include", "defines", "flags", "link_flags", "system"];
const PROFILE_SCALARS: &[&str] = &[
    "warnings",
    "warnings_as_errors",
    "opt",
    "debug_info",
    "asserts",
    "lto",
];
const DEP_LISTS: &[&str] = &["features", "files", "libs"];
const DEP_SCALARS: &[&str] = &["lib_dir", "options"];
const DEP_PLAIN: &[&str] = &[
    "kind",
    "git",
    "rev",
    "path",
    "root",
    "alias",
    "find",
    "system_headers",
    "expose",
];

/// The key names one table kind accepts, grouped by what suffixes they take.
pub(crate) struct Rules {
    /// Lists with visibility and condition.
    vis_lists: &'static [&'static str],
    /// Lists with a condition only.
    cond_lists: &'static [&'static str],
    /// Non-lists with a condition.
    cond_scalars: &'static [&'static str],
    /// Non-lists with no suffix at all.
    plain: &'static [&'static str],
}

impl Rules {
    /// Every key name, the lists first.
    pub(crate) fn names(&self) -> impl Iterator<Item = &'static str> {
        [
            self.vis_lists,
            self.cond_lists,
            self.cond_scalars,
            self.plain,
        ]
        .into_iter()
        .flatten()
        .copied()
    }

    pub(crate) fn rule(&self, name: &str) -> Option<KeyRule> {
        let has = |set: &[&str]| set.contains(&name);
        if has(self.vis_lists) {
            Some(KeyRule {
                visibility: true,
                condition: true,
                list: true,
            })
        } else if has(self.cond_lists) {
            Some(KeyRule {
                visibility: false,
                condition: true,
                list: true,
            })
        } else if has(self.cond_scalars) {
            Some(KeyRule {
                visibility: false,
                condition: true,
                list: false,
            })
        } else if has(self.plain) {
            Some(KeyRule {
                visibility: false,
                condition: false,
                list: false,
            })
        } else {
            None
        }
    }
}

pub(crate) const WORKSPACE_RULES: Rules = Rules {
    vis_lists: VIS_LISTS,
    cond_lists: TARGET_LISTS_NOVIS,
    cond_scalars: WORKSPACE_SCALARS,
    plain: WORKSPACE_PLAIN,
};
pub(crate) const LIB_RULES: Rules = Rules {
    vis_lists: VIS_LISTS,
    cond_lists: TARGET_LISTS_NOVIS,
    cond_scalars: TARGET_SCALARS,
    plain: &["root", "kind"],
};
pub(crate) const BIN_RULES: Rules = Rules {
    vis_lists: VIS_LISTS,
    cond_lists: TARGET_LISTS_NOVIS,
    cond_scalars: BIN_SCALARS,
    plain: &["root"],
};
pub(crate) const TEST_RULES: Rules = Rules {
    vis_lists: VIS_LISTS,
    cond_lists: TEST_LISTS_NOVIS,
    cond_scalars: TEST_SCALARS,
    plain: &["root"],
};
pub(crate) const PROFILE_RULES: Rules = Rules {
    vis_lists: PROFILE_VIS_LISTS,
    cond_lists: &[],
    cond_scalars: PROFILE_SCALARS,
    plain: &[],
};
pub(crate) const FEATURE_RULES: Rules = Rules {
    vis_lists: VIS_LISTS,
    cond_lists: &[],
    cond_scalars: &[],
    plain: &["when"],
};
pub(crate) const DEPENDENCY_RULES: Rules = Rules {
    vis_lists: VIS_LISTS,
    cond_lists: DEP_LISTS,
    cond_scalars: DEP_SCALARS,
    plain: DEP_PLAIN,
};
pub(crate) const OPTION_RULES: Rules = Rules {
    vis_lists: &[],
    cond_lists: &[],
    cond_scalars: &["default"],
    plain: &["type", "values", "doc"],
};

/// Keys whose value is legitimately a table.
pub(crate) const TABLE_VALUED: &[&str] = &["when", "alias", "expose", "requires", "options"];

/// The keys that the tables `requires` and `expose` take.
pub(crate) const REQUIRES_KEYS: &[&str] = &["tool"];
pub(crate) const EXPOSE_KEYS: &[&str] = &["target"];

/// What the `type` of an option takes.
pub(crate) const OPTION_TYPES: &[(&str, OptionType)] = &[
    ("bool", OptionType::Bool),
    ("enum", OptionType::Enum),
    ("string", OptionType::String),
    ("int", OptionType::Int),
];

// ---------------------------------------------------------------- parsing

pub(crate) const TOP_LEVEL: &[&str] = &[
    "workspace",
    "option",
    "feature",
    "profile",
    "dependency",
    "lib",
    "bin",
    "test",
];

/// The manifest in `t`, or the first mistake in it.
pub fn parse_manifest(t: toml::Table) -> Result<Manifest, ConfigError> {
    let mut errors = Vec::new();
    let (manifest, _) = read_manifest(t, &mut errors);
    match errors.into_iter().next() {
        Some(error) => Err(error),
        None => Ok(manifest),
    }
}

/// Everything of the manifest in `t` that can be read. Every mistake is added
/// to `errors`: a bad entry costs that entry, and a table that needs it goes to
/// [`Unread`].
pub(crate) fn read_manifest(t: toml::Table, errors: &mut Vec<ConfigError>) -> (Manifest, Unread) {
    let mut unread = Unread::default();
    for (name, value) in &t {
        if TOP_LEVEL.contains(&name.as_str()) {
            continue;
        }
        let Some(table) = value.as_table() else {
            errors.push(ConfigError::at(
                "manifest",
                "",
                Some(name.as_str()),
                format!(
                    "`{name}` is a key outside any table; keys go inside a table such as `[workspace]` (tables: {})",
                    TOP_LEVEL.join(", ")
                ),
            ));
            continue;
        };
        errors.push(ConfigError::at(
            "manifest",
            name,
            None,
            format!(
                "unknown table `{name}` (expected one of: {})",
                TOP_LEVEL.join(", ")
            ),
        ));
        unread.misplaced.insert(name.clone());
        unread.misplaced.extend(table.keys().cloned());
    }

    let workspace = parse_workspace(t.get("workspace"), errors);

    let mut options = BTreeMap::new();
    for (name, body) in section(&t, "option", check_name, errors, &mut unread.options) {
        match parse_option(&format!("option.{name}"), body, errors) {
            Some(option) => {
                options.insert(name.clone(), option);
            }
            None => {
                unread.options.insert(name.clone());
            }
        }
    }

    let mut features = BTreeMap::new();
    for (name, body) in section(&t, "feature", check_name, errors, &mut unread.features) {
        let origin = format!("feature.{name}");
        let mut sub_tables = body.iter().filter(|(k, v)| v.is_table() && *k != "when");
        let option_unread = unread.options.contains(name) || unread.misplaced.contains(name);
        let decl = match options.get(name) {
            Some(opt) => parse_variants(&origin, name, body, Some(opt), errors, &mut unread.tables),
            // Which values the option has is not known, so none is called wrong.
            None if option_unread && sub_tables.next().is_some() => {
                parse_variants(&origin, name, body, None, errors, &mut unread.tables)
            }
            None => {
                let mut own = body.clone();
                if let Some((child, _)) = sub_tables.next() {
                    errors.push(ConfigError::at(
                        &origin,
                        format!("{origin}.{child}"),
                        None,
                        format!(
                            "`{child}` is a sub-table, but there is no option `{name}`, so this is a bundle and takes its keys directly (declare `[option.{name}]` to give it one table per option value)"
                        ),
                    ));
                    for (child, value) in body {
                        if let Some(sub) = value.as_table().filter(|_| child != "when") {
                            let sub_origin = format!("{origin}.{child}");
                            let sub = parse_feature_body(&sub_origin, sub, errors);
                            unread.tables.push(sub.settings);
                            own.remove(child);
                        }
                    }
                }
                FeatureDecl::Bundle(parse_feature_body(&origin, &own, errors))
            }
        };
        features.insert(name.clone(), decl);
    }

    let mut profiles = BTreeMap::new();
    for (name, body) in section(&t, "profile", check_name, errors, &mut BTreeSet::new()) {
        let origin = format!("profile.{name}");
        let entries = parse_entries(&origin, body, &PROFILE_RULES, errors);
        profiles.insert(name.clone(), Table { origin, entries });
    }

    let mut dependencies = BTreeMap::new();
    let declared = section(
        &t,
        "dependency",
        check_name,
        errors,
        &mut unread.dependencies,
    );
    for (name, body) in declared {
        match parse_dependency(&format!("dependency.{name}"), body, errors) {
            Ok(dependency) => {
                dependencies.insert(name.clone(), dependency);
            }
            Err(settings) => {
                unread.dependencies.insert(name.clone());
                unread.tables.push(settings);
            }
        }
    }

    let mut targets: BTreeMap<String, TargetDecl> = BTreeMap::new();
    let mut tests: BTreeMap<String, TestDecl> = BTreeMap::new();
    for (section_name, kind, rules) in [
        ("lib", TargetKind::Lib, &LIB_RULES),
        ("bin", TargetKind::Bin, &BIN_RULES),
    ] {
        let not_tables = match kind {
            TargetKind::Lib => &mut unread.libs,
            TargetKind::Bin => &mut unread.bins,
        };
        for (name, body) in section(&t, section_name, check_name, errors, not_tables) {
            let origin = format!("{section_name}.{name}");
            if let Some(prev) = targets.get(name) {
                let prev_section = match prev.kind {
                    TargetKind::Lib => "lib",
                    TargetKind::Bin => "bin",
                };
                errors.push(duplicate(&origin, name, prev_section));
            }
            let body = match kind {
                TargetKind::Lib => {
                    let (rest, scoped) =
                        split_lib_tests(&origin, name, body, errors, &mut unread.tests);
                    for (test, test_body) in scoped {
                        let decl = parse_test(
                            format!("{origin}.test.{test}"),
                            format!("{name}/{test}"),
                            TestScope::Lib(name.clone()),
                            test_body,
                            errors,
                        );
                        tests.insert(decl.name.clone(), decl);
                    }
                    rest
                }
                TargetKind::Bin => reject_bin_tests(&origin, body, errors),
            };
            let entries = parse_entries(&origin, &body, rules, errors);
            let settings = Table { origin, entries };
            match targets.entry(name.clone()) {
                btree_map::Entry::Vacant(slot) => {
                    slot.insert(TargetDecl { kind, settings });
                }
                btree_map::Entry::Occupied(_) => unread.tables.push(settings),
            }
        }
    }
    let dependency_names: BTreeSet<&String> =
        dependencies.keys().chain(&unread.dependencies).collect();
    for name in dependency_names {
        if let Some(prev) = targets.get(name) {
            let prev_section = match prev.kind {
                TargetKind::Lib => "lib",
                TargetKind::Bin => "bin",
            };
            errors.push(duplicate(
                &format!("dependency.{name}"),
                name,
                &format!("{prev_section}.{name}"),
            ));
        }
    }

    // Top-level tests. Their names get a message of their own before the
    // general name rule, because `/` and `:` mean something for tests.
    for (name, body) in section(&t, "test", check_test_name, errors, &mut unread.tests) {
        let decl = parse_test(
            format!("test.{name}"),
            name.clone(),
            TestScope::TopLevel,
            body,
            errors,
        );
        // A scoped test keeps its name against one written with a `/`.
        tests.entry(decl.name.clone()).or_insert(decl);
    }

    let manifest = Manifest {
        workspace,
        options,
        features,
        profiles,
        dependencies,
        targets,
        tests,
        locations: Locations::default(),
    };
    check_test_names(&manifest, &unread, errors);
    check_no_test_deps(&manifest, &unread, errors);
    (manifest, unread)
}

// ---------------------------------------------------------------- tests

/// The key `test` in a table, flat (`test`, `test.public`) or as a sub-table.
fn is_test_key(raw: &str) -> bool {
    raw == "test" || raw.starts_with("test.")
}

/// A test name is a name (see [`check_name`]) without `/` and `:`. A scoped
/// test's full name is `<lib>/<name>`, which only forge writes, and `:` is
/// reserved for selecting tests.
fn check_test_name(origin: &str, name: &str) -> Result<(), ConfigError> {
    for (c, why) in [
        (
            '/',
            "a scoped test is named `<lib>/<name>`, after the library it is written under",
        ),
        (':', "`:` is reserved for selecting tests"),
    ] {
        if name.contains(c) {
            return Err(ConfigError::invalid(
                origin,
                format!("test name `{name}` cannot contain `{c}` ({why})"),
            ));
        }
    }
    check_name(origin, name)
}

/// A scoped test table: its name and body.
type ScopedTest<'a> = (&'a String, &'a toml::Table);

/// Splits the sub-tables `[lib.<lib>.test.<name>]` off the body of a lib table.
/// Inside a lib table `test` is reserved: it holds test tables and nothing else.
fn split_lib_tests<'a>(
    origin: &str,
    lib: &str,
    body: &'a toml::Table,
    errors: &mut Vec<ConfigError>,
    unread: &mut BTreeSet<String>,
) -> (toml::Table, Vec<ScopedTest<'a>>) {
    let mut rest = toml::Table::new();
    let mut scoped = Vec::new();
    for (raw, value) in body {
        if !is_test_key(raw) {
            rest.insert(raw.clone(), value.clone());
            continue;
        }
        let Some(tests) = value.as_table().filter(|_| raw == "test") else {
            errors.push(ConfigError::at_key(
                origin,
                raw,
                format!(
                    "`{raw}`: `test` is reserved in a lib table: it only holds test tables \
                     (`[lib.{lib}.test.<name>]`); conditions go on the keys inside a test table, \
                     such as `timeout.windows`"
                ),
            ));
            continue;
        };
        for (name, test) in tests {
            let test_origin = format!("{origin}.test.{name}");
            keep(errors, check_test_name(&test_origin, name));
            match test.as_table() {
                Some(test) => scoped.push((name, test)),
                None => {
                    unread.insert(format!("{lib}/{name}"));
                    errors.push(ConfigError::invalid(
                        format!("{origin}.test"),
                        format!(
                            "`{name}` is not a test table: the tests of `{origin}` are written `[lib.{lib}.test.<name>]`"
                        ),
                    ));
                }
            }
        }
    }
    (rest, scoped)
}

/// Only `lib` tables take tests. The body of a bin table, without them.
fn reject_bin_tests(
    origin: &str,
    body: &toml::Table,
    errors: &mut Vec<ConfigError>,
) -> toml::Table {
    let mut rest = toml::Table::new();
    for (raw, value) in body {
        if !is_test_key(raw) {
            rest.insert(raw.clone(), value.clone());
            continue;
        }
        let message = "a bin takes no tests: write a top-level `[test.<name>]` table (only `lib` tables take scoped tests)";
        // A sub-table `[bin.b.test.x]` is located at its own header.
        errors.push(match value.as_table().and_then(|t| t.keys().next()) {
            Some(first) if raw == "test" => {
                ConfigError::invalid(format!("{origin}.test.{first}"), message)
            }
            _ => ConfigError::at_key(origin, raw, format!("`{raw}`: {message}")),
        });
    }
    rest
}

/// Parses one test table. `origin` is where it is written (`test.scenes`,
/// `lib.engine.test.unit`) and `name` its full name.
fn parse_test(
    origin: String,
    name: String,
    scope: TestScope,
    body: &toml::Table,
    errors: &mut Vec<ConfigError>,
) -> TestDecl {
    let mut body = body.clone();
    // `output` is a `bin` key that does not apply: the program names come from
    // the table and its files.
    let outputs: Vec<String> = body
        .keys()
        .filter(|k| key_name(k) == "output")
        .cloned()
        .collect();
    for raw in outputs {
        errors.push(ConfigError::at_key(
            &origin,
            &raw,
            format!(
                "`{raw}` is not allowed on a test table: its programs are named after the table and their files (`{name}`, or `{name}/<file name>` for `programs`)"
            ),
        ));
        body.remove(&raw);
    }
    let mut entries = parse_entries(&origin, &body, &TEST_RULES, errors);
    let mut timeouts = Vec::new();
    entries.retain(|e| read_test_entry(&origin, e, &mut timeouts, errors));
    TestDecl {
        name,
        scope,
        settings: Table { origin, entries },
        timeouts,
    }
}

/// Checks a key that only tests take. False drops it, so that the later checks
/// do not report its value again.
fn read_test_entry(
    origin: &str,
    e: &Entry,
    timeouts: &mut Vec<(Option<Condition>, Duration)>,
    errors: &mut Vec<ConfigError>,
) -> bool {
    match e.key.name.as_str() {
        "programs" | "args" => keep(errors, test_strings(origin, e)).is_some(),
        "labels" => {
            let Some(labels) = keep(errors, test_strings(origin, e)) else {
                return false;
            };
            let before = errors.len();
            for label in labels.iter().filter(|label| label.contains(':')) {
                errors.push(ConfigError::at_key(
                    origin,
                    &e.raw_key,
                    format!("label `{label}` cannot contain `:` (reserved for selecting tests)"),
                ));
            }
            errors.len() == before
        }
        "timeout" => {
            let bad = |message: String| {
                ConfigError::at_key(origin, &e.raw_key, format!("`{}`: {message}", e.raw_key))
            };
            let duration = e
                .value
                .as_str()
                .ok_or_else(|| bad("must be a string such as \"30s\" or \"2m\"".into()))
                .and_then(|text| {
                    if text.contains("${") {
                        return Err(bad("takes a literal duration, not a lookup".into()));
                    }
                    parse_duration(text).map_err(bad)
                });
            keep(errors, duration)
                .map(|duration| timeouts.push((e.key.condition, duration)))
                .is_some()
        }
        _ => true,
    }
}

/// The strings of a list key of a test table.
fn test_strings<'a>(origin: &str, e: &'a Entry) -> Result<Vec<&'a str>, ConfigError> {
    let bad = || {
        ConfigError::at_key(
            origin,
            &e.raw_key,
            format!("`{}` must be an array of strings", e.raw_key),
        )
    };
    e.value
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|x| x.as_str().ok_or_else(bad))
        .collect()
}

/// A test name is also what `forge build <name>` takes, so it must differ from
/// the name of every lib, bin and dependency.
fn check_test_names(m: &Manifest, unread: &Unread, errors: &mut Vec<ConfigError>) {
    for (name, test) in &m.tests {
        let other = match m.targets.get(name) {
            Some(t) => match t.kind {
                TargetKind::Lib => "lib",
                TargetKind::Bin => "bin",
            },
            None if unread.libs.contains(name) => "lib",
            None if unread.bins.contains(name) => "bin",
            None if m.dependencies.contains_key(name) || unread.dependencies.contains(name) => {
                "dependency"
            }
            None => continue,
        };
        errors.push(ConfigError::invalid(
            &test.settings.origin,
            format!(
                "test `{name}` has the same name as {other} `{name}`: test names must differ from targets and dependencies (`forge build {name}` would be ambiguous)"
            ),
        ));
    }
}

/// A test is run, not linked: no `deps` list may name one.
fn check_no_test_deps(m: &Manifest, unread: &Unread, errors: &mut Vec<ConfigError>) {
    let mut tables: Vec<&Table> = vec![&m.workspace.settings];
    for feature in m.features.values() {
        match feature {
            FeatureDecl::Bundle(body) => tables.push(&body.settings),
            FeatureDecl::Variants(variants) => {
                tables.extend(variants.values().map(|body| &body.settings));
            }
        }
    }
    tables.extend(m.dependencies.values().map(|d| &d.settings));
    tables.extend(m.targets.values().map(|t| &t.settings));
    tables.extend(m.tests.values().map(|t| &t.settings));
    tables.extend(&unread.tables);
    for table in tables {
        for e in table
            .entries
            .iter()
            .filter(|e| e.key.name == "deps" && !e.key.remove)
        {
            let Some(items) = e.value.as_array() else {
                continue;
            };
            for dep in items.iter().filter_map(toml::Value::as_str) {
                if m.tests.contains_key(dep) || unread.tests.contains(dep) {
                    errors.push(ConfigError::at_key(
                        &table.origin,
                        &e.raw_key,
                        format!(
                            "`{dep}` is a test, and nothing can depend on a test; list a library or dependency"
                        ),
                    ));
                }
            }
        }
    }
}

fn duplicate(origin: &str, name: &str, other: &str) -> ConfigError {
    ConfigError::invalid(
        origin,
        format!("`{name}` is declared more than once (also as `{other}`)"),
    )
}

/// `[name.*]`: every child must be a table with a name that `check` takes. A
/// child with a bad name is still read; one that is not a table goes to
/// `not_tables`.
fn section<'a>(
    t: &'a toml::Table,
    name: &str,
    check: fn(&str, &str) -> Result<(), ConfigError>,
    errors: &mut Vec<ConfigError>,
    not_tables: &mut BTreeSet<String>,
) -> Vec<(&'a String, &'a toml::Table)> {
    let Some(v) = t.get(name) else {
        return Vec::new();
    };
    let Some(tables) = v.as_table() else {
        errors.push(ConfigError::at(
            "manifest",
            "",
            Some(name),
            format!("`{name}` must be a table"),
        ));
        return Vec::new();
    };
    let mut children = Vec::new();
    for (child, v) in tables {
        let origin = format!("{name}.{child}");
        keep(errors, check(&origin, child));
        match v.as_table() {
            Some(body) => children.push((child, body)),
            None => {
                errors.push(ConfigError::at(
                    &origin,
                    name,
                    Some(child.as_str()),
                    "expected a table",
                ));
                not_tables.insert(child.clone());
            }
        }
    }
    children
}

/// Names match `[A-Za-z_][A-Za-z0-9_-]*`.
fn check_name(origin: &str, name: &str) -> Result<(), ConfigError> {
    let valid = !name.is_empty()
        && name.chars().enumerate().all(|(i, c)| {
            if i == 0 {
                c.is_ascii_alphabetic() || c == '_'
            } else {
                c.is_ascii_alphanumeric() || c == '_' || c == '-'
            }
        });
    if valid {
        Ok(())
    } else {
        Err(ConfigError::invalid(
            origin,
            format!(
                "`{name}` is not a valid name (letters, digits, `_` and `-`, not starting with a digit or `-`)"
            ),
        ))
    }
}

/// Runs every key of `body` through the key grammar with `rules`, and gives
/// those that pass.
fn parse_entries(
    origin: &str,
    body: &toml::Table,
    rules: &Rules,
    errors: &mut Vec<ConfigError>,
) -> Vec<Entry> {
    body.iter()
        .filter_map(|(raw, value)| keep(errors, parse_entry(origin, raw, value, rules)))
        .collect()
}

fn parse_entry(
    origin: &str,
    raw: &str,
    value: &toml::Value,
    rules: &Rules,
) -> Result<Entry, ConfigError> {
    let key = parse_key(raw, |n| rules.rule(n)).map_err(|message| {
        ConfigError::at_key(origin, raw, with_table_hint(raw, message, rules))
    })?;
    if value.is_table() && !TABLE_VALUED.contains(&key.name.as_str()) {
        return Err(ConfigError::at_key(
            origin,
            raw,
            format!("`{raw}` must be a value, not a table"),
        ));
    }
    if key.remove {
        check_sequences(origin, raw, &key.name, value)?;
    }
    Ok(Entry {
        key,
        raw_key: raw.to_owned(),
        value: value.clone(),
    })
}

/// An entry of a `remove.flags` or `remove.link_flags` list may be an array of
/// strings, removing those entries only where they are next to each other in
/// that order (spec 4.4). No other removal takes an array.
fn check_sequences(
    origin: &str,
    raw: &str,
    name: &str,
    value: &toml::Value,
) -> Result<(), ConfigError> {
    for entry in value.as_array().into_iter().flatten() {
        let Some(sequence) = entry.as_array() else {
            continue;
        };
        let problem = if !matches!(name, "flags" | "link_flags") {
            "only `remove.flags` and `remove.link_flags` take an array as an entry"
        } else if sequence.is_empty() {
            "a sequence cannot be empty"
        } else if sequence.iter().any(|x| !x.is_str()) {
            "every entry of a sequence must be a string"
        } else {
            continue;
        };
        return Err(ConfigError::at_key(
            origin,
            raw,
            format!("`{raw}`: {problem}, found `{entry}`"),
        ));
    }
    Ok(())
}

/// For a dotted key such as `requires.tool` or `options.GLFW_X`, whose first
/// segment takes a table: `message` plus the inline-table spelling.
fn with_table_hint(raw: &str, message: String, rules: &Rules) -> String {
    match raw.split_once('.') {
        Some((name, rest)) if TABLE_VALUED.contains(&name) && rules.rule(name).is_some() => {
            format!(
                "{message}; `{name}` takes an inline table and a dotted key is a flat name here, so write `{name} = {{ {rest} = ... }}` for a table entry"
            )
        }
        _ => message,
    }
}

/// The name in a key as written, without `remove.` and the suffixes.
fn key_name(raw: &str) -> &str {
    holder(raw.strip_prefix("remove.").unwrap_or(raw))
}

/// Whether `body` has a key for `name`, however wrong.
fn written(body: &toml::Table, name: &str) -> bool {
    body.keys().any(|k| key_name(k) == name)
}

/// Whether the key `name` is missing: there is none, however wrong, and no key
/// unknown to `rules`, which may be it misspelled.
fn missing(body: &toml::Table, name: &str, rules: &Rules) -> bool {
    !written(body, name) && body.keys().all(|k| rules.rule(key_name(k)).is_some())
}

/// Removes the structural entry `name` (a key with no suffixes) from `entries`.
fn take(entries: &mut Vec<Entry>, name: &str) -> Option<Entry> {
    let at = entries.iter().position(|e| e.raw_key == name)?;
    Some(entries.remove(at))
}

/// The key that holds `name`, which is dotted (`requires.tool`) for an entry of a table-valued key.
fn holder(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

fn want_string(origin: &str, key: &str, v: &toml::Value) -> Result<String, ConfigError> {
    v.as_str().map(str::to_owned).ok_or_else(|| {
        ConfigError::at_key(origin, holder(key), format!("`{key}` must be a string"))
    })
}

fn take_string(
    origin: &str,
    entries: &mut Vec<Entry>,
    name: &str,
) -> Result<Option<String>, ConfigError> {
    take(entries, name)
        .map(|e| want_string(origin, name, &e.value))
        .transpose()
}

fn want_string_array(origin: &str, key: &str, v: &toml::Value) -> Result<Vec<String>, ConfigError> {
    let bad = || {
        ConfigError::at_key(
            origin,
            holder(key),
            format!("`{key}` must be an array of strings"),
        )
    };
    v.as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|x| x.as_str().map(str::to_owned).ok_or_else(bad))
        .collect()
}

// ---------------------------------------------------------------- workspace

fn parse_workspace(v: Option<&toml::Value>, errors: &mut Vec<ConfigError>) -> Workspace {
    let origin = "workspace";
    let empty = || Workspace {
        settings: Table {
            origin: origin.into(),
            entries: Vec::new(),
        },
        ..Workspace::default()
    };
    let Some(v) = v else {
        return empty();
    };
    let Some(body) = v.as_table() else {
        errors.push(ConfigError::at(
            "manifest",
            "",
            Some("workspace"),
            "`workspace` must be a table",
        ));
        return empty();
    };
    let mut body = body.clone();
    body.retain(|raw, _| {
        let is_opt = holder(raw) == "opt";
        if is_opt {
            errors.push(ConfigError::at_key(
                origin,
                raw,
                format!(
                    "`{raw}` has no effect here, because every profile sets its own; put it in `[profile.<name>]` or in a target"
                ),
            ));
        }
        !is_opt
    });
    let mut entries = parse_entries(origin, &body, &WORKSPACE_RULES, errors);

    let mut string = |name| keep(errors, take_string(origin, &mut entries, name)).flatten();
    let name = string("name").unwrap_or_default();
    let version = string("version").unwrap_or_default();
    let c = string("c");
    let cxx = string("cxx");

    let mut requires = BTreeMap::new();
    if let Some(e) = take(&mut entries, "requires") {
        match e.value.as_table() {
            None => errors.push(ConfigError::at_key(
                origin,
                "requires",
                "`requires` must be a table, e.g. { tool = \">=0.1\" }",
            )),
            Some(table) => {
                for (k, val) in table {
                    if !REQUIRES_KEYS.contains(&k.as_str()) {
                        errors.push(ConfigError::at_key(
                            origin,
                            "requires",
                            format!("unknown key `{k}` in `requires` (only `tool` is supported)"),
                        ));
                    } else if let Some(v) =
                        keep(errors, want_string(origin, &format!("requires.{k}"), val))
                    {
                        requires.insert(k.clone(), v);
                    }
                }
            }
        }
    }

    Workspace {
        name,
        version,
        c,
        cxx,
        requires,
        settings: Table {
            origin: origin.into(),
            entries,
        },
    }
}

// ---------------------------------------------------------------- options

/// `None` when the option's type or values cannot be told, which is in `errors`.
fn parse_option(
    origin: &str,
    body: &toml::Table,
    errors: &mut Vec<ConfigError>,
) -> Option<OptionDecl> {
    let entries = parse_entries(origin, body, &OPTION_RULES, errors);
    let mut ty = None;
    let mut values = None;
    let mut defaults = Vec::new();
    let mut doc = None;
    for e in entries {
        match e.key.name.as_str() {
            "type" => {
                let Some(text) = keep(errors, want_string(origin, "type", &e.value)) else {
                    continue;
                };
                ty = OPTION_TYPES
                    .iter()
                    .find(|(name, _)| *name == text)
                    .map(|&(_, ty)| ty);
                if ty.is_none() {
                    errors.push(ConfigError::at_key(
                        origin,
                        &e.raw_key,
                        format!(
                            "unknown option type `{text}` (expected bool, enum, string or int)"
                        ),
                    ));
                }
            }
            "values" => {
                let Some(list) = keep(errors, want_string_array(origin, "values", &e.value)) else {
                    continue;
                };
                if let Some(dup) = list
                    .iter()
                    .enumerate()
                    .find_map(|(i, v)| list[..i].contains(v).then_some(v))
                {
                    errors.push(ConfigError::at_key(
                        origin,
                        &e.raw_key,
                        format!("`values` lists `{dup}` more than once"),
                    ));
                }
                values = Some(list);
            }
            "default" => {
                if e.value.is_array() || e.value.is_table() {
                    errors.push(ConfigError::at_key(
                        origin,
                        &e.raw_key,
                        format!("`{}` must be a single value", e.raw_key),
                    ));
                } else {
                    defaults.push((e.key.condition, e.value));
                }
            }
            "doc" => doc = keep(errors, want_string(origin, "doc", &e.value)),
            _ => {}
        }
    }

    let Some(ty) = ty else {
        if missing(body, "type", &OPTION_RULES) {
            errors.push(ConfigError::invalid(
                origin,
                "missing `type` (bool, enum, string or int)",
            ));
        }
        return None;
    };
    let values = match (ty, values) {
        (OptionType::Enum, Some(v)) if !v.is_empty() => v,
        (OptionType::Enum, values) => {
            if values.is_some() || missing(body, "values", &OPTION_RULES) {
                errors.push(ConfigError::at_key(
                    origin,
                    "values",
                    "an enum option needs a non-empty `values` list",
                ));
            }
            return None;
        }
        (_, Some(_)) => {
            errors.push(ConfigError::at_key(
                origin,
                "values",
                "`values` is only valid for enum options",
            ));
            return None;
        }
        (_, None) if written(body, "values") => return None,
        (_, None) => Vec::new(),
    };
    Some(OptionDecl {
        ty,
        values,
        defaults,
        doc,
    })
}

// ---------------------------------------------------------------- features

/// One table per value of the option `opt`, or, without it, per whatever
/// sub-tables there are.
fn parse_variants(
    origin: &str,
    name: &str,
    body: &toml::Table,
    opt: Option<&OptionDecl>,
    errors: &mut Vec<ConfigError>,
    unread: &mut Vec<Table>,
) -> FeatureDecl {
    let mut variants = BTreeMap::new();
    for (variant, v) in body {
        let variant_origin = format!("{origin}.{variant}");
        // Without the option, `when` is taken for the guard it is in a bundle.
        let Some(sub) = v.as_table().filter(|_| opt.is_some() || variant != "when") else {
            if opt.is_some() {
                errors.push(ConfigError::at_key(
                    origin,
                    variant,
                    format!(
                        "`{variant}` must be a sub-table: `{name}` is also an option, \
                         so this feature takes one `[{origin}.<value>]` table per option value"
                    ),
                ));
            }
            continue;
        };
        let known = opt.map_or(Ok(()), |opt| {
            check_variant(&variant_origin, name, variant, opt)
        });
        let known = keep(errors, known).is_some();
        let body = parse_feature_body(&variant_origin, sub, errors);
        if known {
            variants.insert(variant.clone(), body);
        } else {
            unread.push(body.settings);
        }
    }
    FeatureDecl::Variants(variants)
}

/// Whether `variant` is a value of the option `name`.
fn check_variant(
    origin: &str,
    name: &str,
    variant: &str,
    opt: &OptionDecl,
) -> Result<(), ConfigError> {
    let known = match opt.ty {
        OptionType::Bool => vec!["true".to_string(), "false".to_string()],
        OptionType::Enum => opt.values.clone(),
        OptionType::String | OptionType::Int => {
            return Err(ConfigError::invalid(
                origin,
                format!(
                    "option `{name}` is not a bool or enum option, so `{variant}` cannot be a variant"
                ),
            ));
        }
    };
    if known.iter().any(|value| value == variant) {
        Ok(())
    } else {
        Err(ConfigError::invalid(
            origin,
            format!(
                "`{variant}` is not a value of option `{name}` (expected one of: {})",
                known.join(", ")
            ),
        ))
    }
}

fn parse_feature_body(
    origin: &str,
    body: &toml::Table,
    errors: &mut Vec<ConfigError>,
) -> FeatureBody {
    let mut entries = parse_entries(origin, body, &FEATURE_RULES, errors);
    let when = match take(&mut entries, "when") {
        Some(e) => parse_when(origin, &e.value, errors),
        None => When::default(),
    };
    FeatureBody {
        when,
        settings: Table {
            origin: origin.into(),
            entries,
        },
    }
}

fn parse_when(origin: &str, v: &toml::Value, errors: &mut Vec<ConfigError>) -> When {
    let mut when = When::default();
    let Some(table) = v.as_table() else {
        errors.push(ConfigError::at_key(
            origin,
            "when",
            "`when` must be a table of equalities, e.g. { os = \"windows\" }",
        ));
        return when;
    };
    for (axis, val) in table {
        let Some(name) = val.as_str() else {
            errors.push(ConfigError::at_key(
                origin,
                "when",
                format!("`when.{axis}` must be a single name (no lists, no nested tables)"),
            ));
            continue;
        };
        let bad = |message: String| {
            ConfigError::at_key(origin, "when", format!("`when.{axis}`: {message}"))
        };
        match axis.parse() {
            Ok(Axis::Os) => when.os = keep(errors, name.parse().map_err(bad)),
            Ok(Axis::Compiler) => when.compiler = keep(errors, name.parse().map_err(bad)),
            Ok(Axis::Arch) => when.arch = keep(errors, name.parse().map_err(bad)),
            Err(_) => errors.push(ConfigError::at_key(
                origin,
                "when",
                format!("unknown `when` axis `{axis}` (expected os, compiler or arch)"),
            )),
        }
    }
    when
}

// ---------------------------------------------------------------- dependencies

/// The dependency, or, when its kind or source cannot be told, its settings.
/// Every mistake is added to `errors`.
fn parse_dependency(
    origin: &str,
    body: &toml::Table,
    errors: &mut Vec<ConfigError>,
) -> Result<DependencyDecl, Table> {
    let mut entries = parse_entries(origin, body, &DEPENDENCY_RULES, errors);
    // Their lookups are checked, also where the dependency cannot be read.
    let lookups: Vec<Entry> = (entries.iter())
        .filter(|e| matches!(e.raw_key.as_str(), "path" | "find") && e.value.is_str())
        .cloned()
        .collect();
    let mut string = |name, errors: &mut Vec<ConfigError>| {
        keep(errors, take_string(origin, &mut entries, name)).flatten()
    };

    let kind = string("kind", errors);
    if kind.is_none() && missing(body, "kind", &DEPENDENCY_RULES) {
        errors.push(ConfigError::invalid(
            origin,
            format!(
                "missing `kind` (one of: {})",
                DepKind::ALL
                    .iter()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    let kind: Option<DepKind> = kind.and_then(|kind| {
        let kind = kind
            .parse()
            .map_err(|message: String| ConfigError::at_key(origin, "kind", message));
        keep(errors, kind)
    });

    let git = string("git", errors);
    let rev = string("rev", errors);
    let path = string("path", errors);
    let find = string("find", errors);

    for (field, value) in [("git", &git), ("rev", &rev)] {
        if value.as_deref().is_some_and(|v| v.contains("${")) {
            errors.push(ConfigError::at_key(
                origin,
                field,
                format!("`{field}` takes no lookups: the lockfile pins one commit per dependency"),
            ));
        }
    }
    let refused = [("git", &git), ("rev", &rev), ("path", &path)]
        .iter()
        .any(|(name, value)| value.is_none() && !missing(body, name, &DEPENDENCY_RULES));
    let source = match kind {
        Some(kind) if !refused => keep(errors, dependency_source(origin, kind, git, rev, path)),
        _ => None,
    };
    let needs_find = kind == Some(DepKind::System) && find.is_none();
    if needs_find && missing(body, "find", &DEPENDENCY_RULES) {
        errors.push(ConfigError::invalid(
            origin,
            "kind `system` needs `find` (the host package name)",
        ));
    }

    let system_headers = take(&mut entries, "system_headers").and_then(|e| {
        let value = e.value.as_bool().ok_or_else(|| {
            ConfigError::at_key(
                origin,
                "system_headers",
                "`system_headers` must be true or false",
            )
        });
        keep(errors, value)
    });
    let alias = match take(&mut entries, "alias") {
        Some(e) if e.value.is_table() => Some(e.value),
        Some(_) => {
            errors.push(ConfigError::at_key(
                origin,
                "alias",
                "`alias` must be an inline table, e.g. { os = { macos = \"osx\" } }",
            ));
            None
        }
        None => None,
    };
    let expose = match take(&mut entries, "expose") {
        Some(e) => parse_expose(origin, &e.value, errors),
        None => Vec::new(),
    };
    entries.retain(|e| {
        let bad = e.key.name == "options" && !e.value.is_table();
        if bad {
            errors.push(ConfigError::at_key(
                origin,
                &e.raw_key,
                format!("`{}` must be an inline table of cache variables", e.raw_key),
            ));
        }
        !bad
    });

    let mut settings = Table {
        origin: origin.into(),
        entries,
    };
    match (kind, source) {
        (Some(kind), Some(source)) if !needs_find => Ok(DependencyDecl {
            kind,
            source,
            alias,
            find,
            system_headers: system_headers.unwrap_or(true),
            expose,
            settings,
        }),
        _ => {
            settings.entries.extend(lookups);
            Err(settings)
        }
    }
}

/// Whether a dependency of `kind` that has these keys can still be right.
pub(crate) fn source_allows(kind: DepKind, git: bool, rev: bool, path: bool) -> bool {
    let given = |is: bool| is.then(String::new);
    // Each of `git` and `rev` needs the other, so one stands for both.
    let git = git || rev;
    dependency_source("", kind, given(git), given(git), given(path)).is_ok()
}

/// Where a dependency of `kind` with these keys comes from.
fn dependency_source(
    origin: &str,
    kind: DepKind,
    git: Option<String>,
    rev: Option<String>,
    path: Option<String>,
) -> Result<DepSource, ConfigError> {
    match (kind, git, path) {
        (DepKind::System, None, None) if rev.is_none() => Ok(DepSource::Host),
        (DepKind::System, ..) => Err(ConfigError::invalid(
            origin,
            "kind `system` finds a host package by name; it takes neither `git`, `path` nor `rev`",
        )),
        (_, Some(url), None) => match rev {
            Some(rev) => Ok(DepSource::Git { url, rev }),
            None => Err(ConfigError::at_key(
                origin,
                "git",
                "`git` requires `rev` (a tag, branch or commit)",
            )),
        },
        (_, None, Some(path)) => {
            if rev.is_some() {
                return Err(ConfigError::at_key(
                    origin,
                    "rev",
                    "`rev` is only valid together with `git`",
                ));
            }
            Ok(DepSource::Path(PathBuf::from(path)))
        }
        _ => Err(ConfigError::invalid(
            origin,
            "needs exactly one of `git` or `path`",
        )),
    }
}

/// The names in `expose = { target = ... }`.
fn parse_expose(origin: &str, v: &toml::Value, errors: &mut Vec<ConfigError>) -> Vec<String> {
    let mut names = Vec::new();
    let Some(table) = v.as_table() else {
        errors.push(ConfigError::at_key(
            origin,
            "expose",
            "`expose` must be a table, e.g. { target = \"glfw\" }",
        ));
        return names;
    };
    for (k, val) in table {
        if !EXPOSE_KEYS.contains(&k.as_str()) {
            errors.push(ConfigError::at_key(
                origin,
                "expose",
                format!("unknown key `{k}` in `expose` (only `target` is supported)"),
            ));
            continue;
        }
        match val {
            toml::Value::String(s) => names.push(s.clone()),
            other => {
                if let Some(list) = keep(errors, want_string_array(origin, "expose.target", other))
                {
                    names = list;
                }
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::flat::parse_flat;

    fn m(src: &str) -> Result<Manifest, ConfigError> {
        parse_manifest(parse_flat(src).unwrap())
    }

    fn err(src: &str) -> String {
        m(src).unwrap_err().to_string()
    }

    #[test]
    fn spec_example_is_valid() {
        m(include_str!("../../tests/fixtures/spec_example.toml")).unwrap();
    }

    #[test]
    fn unknown_table_is_error() {
        assert!(err("[build]\n").contains("unknown table `build`"));
    }

    #[test]
    fn legacy_dependencies_table_is_error() {
        assert!(err("[dependencies.x]\npath=\"a\"\n").contains("unknown table `dependencies`"));
    }

    #[test]
    fn bare_top_level_key_is_not_an_unknown_table() {
        let e = err("name = \"x\"\n");
        assert!(e.contains("`name` is a key outside any table"), "{e}");
    }

    #[test]
    fn dotted_table_keys_get_the_inline_table_hint() {
        let e = err("[workspace]\nrequires.tool = \">=0.1\"\n");
        assert!(e.contains("requires = { tool = ... }"), "{e}");
        let e = err("[dependency.d]\nkind = \"cmake\"\npath = \"d\"\nexpose.target = \"x\"\n");
        assert!(e.contains("expose = { target = ... }"), "{e}");
        let e = err("[dependency.d]\nkind = \"cmake\"\npath = \"d\"\noptions.GLFW_X = true\n");
        assert!(e.contains("options = { GLFW_X = ... }"), "{e}");
        // Not a table-valued key of this table: the plain message.
        let e = err("[lib.a]\nalias.arch = { x86_64 = \"x\" }\n");
        assert!(
            e.contains("unknown key `alias`") && !e.contains("inline table"),
            "{e}"
        );
    }

    #[test]
    fn feature_sub_table_without_an_option_says_bundle() {
        let e = err("[feature.simd.avx2]\ndefines = [\"A\"]\n");
        assert!(
            e.contains("feature.simd") && e.contains("no option `simd`") && e.contains("bundle"),
            "{e}"
        );
        // `when` is the one sub-table a bundle has.
        m("[feature.f]\nwhen = { os = \"linux\" }\n").unwrap();
    }

    #[test]
    fn duplicate_enum_values_are_rejected() {
        let e =
            err("[option.o]\ntype = \"enum\"\nvalues = [\"a\", \"b\", \"a\"]\ndefault = \"a\"\n");
        assert!(
            e.contains("option.o") && e.contains("`a` more than once"),
            "{e}"
        );
    }

    #[test]
    fn unknown_key_names_table() {
        assert!(
            err("[lib.a]\nsources=[\"a.c\"]\ndefnes=[]\n").contains("lib.a: unknown key `defnes`")
        );
    }

    #[test]
    fn variant_feature_detected_by_option_name() {
        let x = m("[option.simd]\ntype=\"enum\"\nvalues=[\"none\",\"avx2\"]\ndefault=\"none\"\n[feature.simd.avx2]\nwhen={arch=\"x86_64\"}\n[feature.simd.none]\n").unwrap();
        assert!(matches!(&x.features["simd"], FeatureDecl::Variants(v) if v.len() == 2));
    }

    #[test]
    fn variant_name_must_be_option_value() {
        let e = err(
            "[option.simd]\ntype=\"enum\"\nvalues=[\"none\"]\ndefault=\"none\"\n[feature.simd.avx9]\n",
        );
        assert!(e.contains("avx9"), "{e}");
    }

    #[test]
    fn enum_option_needs_values() {
        assert!(err("[option.o]\ntype=\"enum\"\ndefault=\"a\"\n").contains("values"));
    }

    #[test]
    fn dependency_needs_one_source() {
        assert!(
            err("[dependency.d]\nkind=\"header-only\"\n")
                .contains("exactly one of `git` or `path`")
        );
        assert!(
            err("[dependency.d]\nkind=\"header-only\"\npath=\"a\"\ngit=\"u\"\nrev=\"x\"\n")
                .contains("exactly one")
        );
        assert!(
            err("[dependency.d]\nkind=\"system\"\nfind=\"X\"\npath=\"a\"\n").contains("system")
        );
    }

    #[test]
    fn git_and_rev_take_no_lookups() {
        let e = err("[dependency.d]\nkind=\"header-only\"\ngit=\"u/${os}\"\nrev=\"x\"\n");
        assert!(
            e.contains("dependency.d") && e.contains("`git` takes no lookups"),
            "{e}"
        );
        let e = err("[dependency.d]\nkind=\"header-only\"\ngit=\"u\"\nrev=\"${arch}\"\n");
        assert!(e.contains("`rev` takes no lookups"), "{e}");
    }

    #[test]
    fn git_needs_rev() {
        assert!(err("[dependency.d]\nkind=\"header-only\"\ngit=\"u\"\n").contains("rev"));
    }

    #[test]
    fn when_rejects_lists_and_unknown_axes() {
        assert!(err("[feature.f]\nwhen={os=[\"linux\"]}\n").contains("when"));
        assert!(err("[feature.f]\nwhen={host=\"linux\"}\n").contains("host"));
    }

    #[test]
    fn feature_rejects_scalars() {
        assert!(err("[feature.f]\nwarnings=\"high\"\n").contains("warnings"));
    }

    #[test]
    fn lib_takes_kind_with_no_suffix_and_nothing_else_does() {
        m("[lib.a]\nkind = \"shared\"\n").unwrap();
        m("[lib.a]\nkind = \"${option.k}\"\n").unwrap();
        let rejects = |src: &str, what: &str| assert!(err(src).contains(what), "{src}");
        rejects(
            "[lib.a]\nkind.windows = \"shared\"\n",
            "does not accept a condition",
        );
        rejects(
            "[lib.a]\nkind.public = \"shared\"\n",
            "does not accept visibility",
        );
        for table in ["bin.a", "workspace", "feature.f", "profile.p"] {
            rejects(
                &format!("[{table}]\nkind = \"shared\"\n"),
                "unknown key `kind`",
            );
        }
    }

    #[test]
    fn workspace_rejects_root() {
        assert!(err("[workspace]\nname=\"a\"\nversion=\"1\"\nroot=\"x\"\n").contains("root"));
    }

    #[test]
    fn requires_only_tool() {
        assert!(
            err("[workspace]\nname=\"a\"\nversion=\"1\"\nrequires={cmake=\">=3\"}\n")
                .contains("cmake")
        );
    }

    #[test]
    fn parses_typed_fields() {
        let x = m(include_str!("../../tests/fixtures/spec_example.toml")).unwrap();
        assert_eq!(x.workspace.name, "ft_vox");
        assert_eq!(x.workspace.cxx.as_deref(), Some("20"));
        assert_eq!(x.options["simd"].defaults.len(), 2);
        assert_eq!(x.options["simd"].values.len(), 5);
        assert!(matches!(
            x.features["opengl_deprecation"],
            FeatureDecl::Bundle(_)
        ));
        let glfw = &x.dependencies["glfw"];
        assert_eq!(glfw.kind, DepKind::Cmake);
        assert_eq!(glfw.expose, ["glfw"]);
        assert!(glfw.system_headers);
        assert_eq!(glfw.settings.scalar("options").count(), 2);
        assert!(matches!(&glfw.source, DepSource::Git { rev, .. } if rev == "3.4"));
        assert!(matches!(&x.dependencies["glad"].source, DepSource::Path(_)));
        assert!(x.dependencies["foo"].alias.is_some());
        assert_eq!(x.targets["engine"].kind, TargetKind::Lib);
        assert_eq!(x.targets["ft_vox"].kind, TargetKind::Bin);
        assert_eq!(x.targets["engine"].settings.origin, "lib.engine");
        assert_eq!(x.profiles["release"].origin, "profile.release");
    }

    #[test]
    fn when_matches_all_axes() {
        use crate::config::vocab::Compiler;
        let x = m("[feature.f]\nwhen={os=\"linux\", compiler=\"gcc_like\"}\n").unwrap();
        let FeatureDecl::Bundle(b) = &x.features["f"] else {
            panic!("bundle")
        };
        let p = |os, compiler| Platform {
            os,
            arch: Arch::X86_64,
            compiler,
        };
        assert!(b.when.matches(&p(Os::Linux, Compiler::Clang)));
        assert!(!b.when.matches(&p(Os::Linux, Compiler::Msvc)));
        assert!(!b.when.matches(&p(Os::Windows, Compiler::Gcc)));
    }

    #[test]
    fn bool_option_variants_are_true_and_false() {
        let base = "[option.b]\ntype=\"bool\"\ndefault=true\n";
        let x = m(&format!("{base}[feature.b.true]\n[feature.b.false]\n")).unwrap();
        assert!(matches!(&x.features["b"], FeatureDecl::Variants(v) if v.len() == 2));
        assert!(err(&format!("{base}[feature.b.yes]\n")).contains("`yes`"));
    }

    #[test]
    fn variant_feature_rejects_non_table_child_and_string_options() {
        let base = "[option.simd]\ntype=\"enum\"\nvalues=[\"a\"]\ndefault=\"a\"\n";
        assert!(err(&format!("{base}[feature.simd]\ndefines=[\"X\"]\n")).contains("sub-table"));
        let e = err("[option.s]\ntype=\"string\"\n[feature.s.x]\n");
        assert!(e.contains("feature.s.x"), "{e}");
    }

    #[test]
    fn bundle_keys_use_feature_rules() {
        let x = m("[feature.f]\ndefines.public.macos=[\"A\"]\nflags.gcc_like=[\"-x\"]\n").unwrap();
        let FeatureDecl::Bundle(b) = &x.features["f"] else {
            panic!("bundle")
        };
        assert_eq!(b.settings.entries.len(), 2);
        assert!(err("[feature.f]\nsources=[\"a\"]\n").contains("feature.f: unknown key `sources`"));
    }

    #[test]
    fn option_keys_are_checked() {
        assert!(err("[option.o]\ntype=\"bool\"\nvalues=[\"a\"]\n").contains("values"));
        assert!(err("[option.o]\ntype=\"float\"\n").contains("float"));
        assert!(err("[option.o]\ndefault=1\n").contains("type"));
        assert!(err("[option.o]\ntype=\"int\"\ndefault=[1]\n").contains("default"));
        assert!(err("[option.o]\ntype=\"int\"\ndefault.public=1\n").contains("visibility"));
        assert!(
            err("[option.o]\ntype=\"int\"\nbogus=1\n").contains("option.o: unknown key `bogus`")
        );
    }

    #[test]
    fn dependency_kind_rules() {
        assert!(err("[dependency.d]\npath=\"a\"\n").contains("kind"));
        let e = err("[dependency.d]\nkind=\"vendored\"\npath=\"a\"\n");
        assert!(e.contains("header-only") && e.contains("prebuilt"), "{e}");
        assert!(
            err("[dependency.d]\nkind=\"header-only\"\npath=\"a\"\nrev=\"x\"\n").contains("rev")
        );
        assert!(err("[dependency.d]\nkind=\"system\"\n").contains("find"));
        let x = m("[dependency.d]\nkind=\"system\"\nfind=\"X\"\n").unwrap();
        assert_eq!(x.dependencies["d"].source, DepSource::Host);
        let d = "[dependency.d]\nkind=\"sources\"\npath=\"a\"\n";
        assert!(err(&format!("{d}sources=[\"x\"]\n")).contains("unknown key `sources`"));
        assert!(err(&format!("{d}warnings=\"high\"\n")).contains("unknown key `warnings`"));
    }

    #[test]
    fn dependency_options_and_expose() {
        let d = "[dependency.d]\nkind=\"cmake\"\npath=\"a\"\n";
        assert!(err(&format!("{d}options=\"x\"\n")).contains("options"));
        assert!(err(&format!("{d}options.public={{A=1}}\n")).contains("visibility"));
        assert!(err(&format!("{d}expose={{lib=\"x\"}}\n")).contains("`lib`"));
        assert!(err(&format!("{d}alias=\"x\"\n")).contains("alias"));
        let x = m(&format!(
            "{d}expose={{target=[\"x\",\"y\"]}}\noptions.linux={{A=1}}\n"
        ))
        .unwrap();
        assert_eq!(x.dependencies["d"].expose, ["x", "y"]);
        let x = m(&format!("{d}system_headers=false\n")).unwrap();
        assert!(!x.dependencies["d"].system_headers);
    }

    #[test]
    fn target_keys_per_kind() {
        assert!(m("[bin.b]\nsources=[\"a\"]\nsubsystem=\"windows\"\n").is_ok());
        assert!(err("[lib.l]\nsources=[\"a\"]\nsubsystem=\"windows\"\n").contains("subsystem"));
        assert!(err("[lib.l]\nroot.windows=\"a\"\n").contains("condition"));
        assert!(err("[lib.l]\nsources.public=[\"a\"]\n").contains("visibility"));
        assert!(err("[lib.l]\ndefines.windows.arm64=[]\n").contains("one condition"));
        assert!(err("[lib.l.defines]\n").contains("defines"));
    }

    #[test]
    fn profile_keys() {
        assert!(m("[profile.release]\nopt=\"max\"\nlto=true\ndefines=[\"NDEBUG\"]\n").is_ok());
        assert!(
            err("[profile.release]\ndeps=[\"a\"]\n")
                .contains("profile.release: unknown key `deps`")
        );
        assert!(err("[profile.release]\ninherits=\"debug\"\n").contains("inherits"));
    }

    #[test]
    fn workspace_keys() {
        assert!(err("[workspace]\noutput=\"x\"\n").contains("output"));
        assert!(err("[workspace]\nsubsystem=\"x\"\n").contains("subsystem"));
        let x = m(
            "[workspace]\nname=\"a\"\nversion=\"1\"\nrequires={tool=\">=0.1\"}\nwarnings=\"high\"\n",
        )
        .unwrap();
        assert_eq!(x.workspace.requires["tool"], ">=0.1");
        assert_eq!(x.workspace.settings.scalar("warnings").count(), 1);
    }

    #[test]
    fn names_are_validated_and_unique() {
        assert!(err("[lib.\"1a\"]\nsources=[]\n").contains("not a valid name"));
        assert!(
            err("[lib.a]\nsources=[]\n[bin.a]\nsources=[]\n").contains("declared more than once")
        );
        assert!(
            err("[lib.a]\nsources=[]\n[dependency.a]\nkind=\"header-only\"\npath=\"p\"\n")
                .contains("declared more than once")
        );
        assert!(err("[lib]\nx=1\n").contains("lib.x"));
    }

    // ------------------------------------------------------------ tests

    use std::time::Duration;

    const TEST_MANIFEST: &str = r#"
[lib.engine]
root           = "engine"
sources        = ["src/**/*.cpp"]
include.public = ["include"]
defines        = ["ENGINE_INTERNAL_CHECKS"]

[lib.engine.test.unit]
programs = ["engine/tests/*.cpp"]
sources  = ["engine/tests/support/*.cpp"]
labels   = ["unit"]
deps     = ["engine2"]

[lib.engine2]
sources = ["b.cpp"]

[test.scenes]
sources         = ["tests/scenes/*.cpp"]
deps            = ["engine"]
labels          = ["integration", "slow"]
args            = ["--data", "tests/data"]
timeout         = "2m"
timeout.windows = "4m"

[test.smoke]
sources = ["tests/smoke.cpp"]
"#;

    #[test]
    fn top_level_and_scoped_tests_are_parsed() {
        let x = m(TEST_MANIFEST).unwrap();
        assert_eq!(
            x.tests.keys().map(String::as_str).collect::<Vec<_>>(),
            ["engine/unit", "scenes", "smoke"]
        );
        let unit = &x.tests["engine/unit"];
        assert_eq!(unit.name, "engine/unit");
        assert_eq!(unit.scope, TestScope::Lib("engine".into()));
        assert_eq!(unit.settings.origin, "lib.engine.test.unit");
        assert_eq!(unit.settings.scalar("programs").count(), 1);
        assert!(unit.timeouts.is_empty());
        let scenes = &x.tests["scenes"];
        assert_eq!(scenes.name, "scenes");
        assert_eq!(scenes.scope, TestScope::TopLevel);
        assert_eq!(scenes.settings.origin, "test.scenes");
        assert_eq!(scenes.settings.scalar("labels").count(), 1);
        assert_eq!(scenes.settings.scalar("args").count(), 1);
        assert_eq!(
            scenes.timeouts,
            [
                (None, Duration::from_secs(120)),
                (Some(Condition::Os(Os::Windows)), Duration::from_secs(240)),
            ]
        );
    }

    #[test]
    fn tests_are_not_targets() {
        let x = m(TEST_MANIFEST).unwrap();
        let mut names: Vec<_> = x.targets.keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["engine", "engine2"]);
        // The lib's own settings carry nothing of its tests.
        assert!(
            x.targets["engine"]
                .settings
                .entries
                .iter()
                .all(|e| e.key.name != "test")
        );
    }

    #[test]
    fn two_libs_can_each_have_a_unit_test() {
        let x = m(
            "[lib.a]\nsources=[\"a.c\"]\n[lib.a.test.unit]\nsources=[\"ta.c\"]\n\
             [lib.b]\nsources=[\"b.c\"]\n[lib.b.test.unit]\nsources=[\"tb.c\"]\n",
        )
        .unwrap();
        assert!(x.tests.contains_key("a/unit") && x.tests.contains_key("b/unit"));
    }

    #[test]
    fn a_manifest_without_tests_has_none() {
        let x = m(include_str!("../../tests/fixtures/spec_example.toml")).unwrap();
        assert!(x.tests.is_empty());
        let x = m("[lib.a]\nsources=[\"a.c\"]\n[bin.b]\nsources=[\"b.c\"]\n").unwrap();
        assert!(x.tests.is_empty() && x.targets.len() == 2);
        // An empty `[lib.a.test]` table declares nothing.
        assert!(
            m("[lib.a]\nsources=[\"a.c\"]\n[lib.a.test]\n")
                .unwrap()
                .tests
                .is_empty()
        );
    }

    #[test]
    fn a_sequence_is_taken_only_by_removals_of_raw_flags() {
        for table in [
            "workspace",
            "profile.debug",
            "feature.f",
            "lib.l",
            "bin.b",
            "test.t",
        ] {
            for key in [
                "remove.flags",
                "remove.flags.public",
                "remove.flags.windows",
                "remove.link_flags",
                "remove.link_flags.public.linux",
            ] {
                m(&format!("[{table}]\n{key} = [\"-a\", [\"-b\", \"c\"]]\n")).unwrap();
            }
        }
        for (table, key) in [
            ("workspace", "remove.defines"),
            ("profile.debug", "remove.include.public"),
            ("feature.f", "remove.system.linux"),
            ("lib.l", "remove.sources"),
            ("bin.b", "remove.deps"),
            ("test.t", "remove.args"),
            ("test.t", "remove.labels"),
            ("test.t", "remove.programs"),
        ] {
            let e = err(&format!("[{table}]\n{key} = [\"a\", [\"-b\", \"c\"]]\n"));
            assert!(
                e.starts_with(&format!("{table}: "))
                    && e.contains(&format!("`{key}`"))
                    && e.contains(r#"`["-b", "c"]`"#)
                    && e.contains("only `remove.flags` and `remove.link_flags`"),
                "{e}"
            );
        }
        for key in ["remove.flags", "remove.link_flags.windows"] {
            let e = err(&format!("[lib.l]\n{key} = [[]]\n"));
            assert!(
                e.starts_with("lib.l: ")
                    && e.contains(&format!("`{key}`"))
                    && e.contains("`[]`")
                    && e.contains("empty"),
                "{e}"
            );
            for bad in [r#"["-a", 3]"#, r#"["-a", ["b"]]"#, "[true]"] {
                let e = err(&format!("[lib.l]\n{key} = [{bad}]\n"));
                assert!(
                    e.starts_with("lib.l: ")
                        && e.contains(&format!("`{key}`"))
                        && e.contains(&format!("`{bad}`"))
                        && e.contains("must be a string"),
                    "{e}"
                );
            }
        }
    }

    #[test]
    fn test_tables_take_every_bin_key_and_conditions() {
        let x = m(concat!(
            "[test.t]\n",
            "sources = [\"a.c\"]\n",
            "sources.windows = [\"w.c\"]\n",
            "defines.public.linux = [\"A\"]\n",
            "defines.macos = [\"B\"]\n",
            "include = [\"i\"]\n",
            "deps = []\n",
            "flags.gcc_like = [\"-x\"]\n",
            "link_flags = []\n",
            "system = []\n",
            "features = []\n",
            "remove.flags = [\"-y\"]\n",
            "root = \"r\"\n",
            "opt.windows = \"none\"\n",
            "warnings = \"high\"\n",
            "warnings_as_errors = true\n",
            "subsystem = \"console\"\n",
            "programs.linux = [\"p.c\"]\n",
            "labels.windows = [\"l\"]\n",
            "args.macos = [\"-v\"]\n",
            "timeout.linux = \"5s\"\n",
        ))
        .unwrap();
        assert_eq!(x.tests["t"].settings.entries.len(), 20);
        // Same suffix rules as a bin: a plain-only key takes no condition.
        assert!(err("[test.t]\nroot.windows = \"a\"\n").contains("condition"));
        assert!(err("[test.t]\ntimeout.public = \"1s\"\n").contains("visibility"));
        assert!(err("[test.t]\nlabels.public = [\"a\"]\n").contains("visibility"));
        assert!(err("[test.t]\ndefines.windows.arm64 = []\n").contains("one condition"));
        assert!(err("[test.t]\nkind = \"shared\"\n").contains("unknown key `kind`"));
        // `output` is a `bin` key that tests do not take.
        for key in ["output", "output.windows", "remove.output"] {
            let e = err(&format!("[test.t]\n{key} = \"o\"\n"));
            assert!(
                e.contains("test.t")
                    && e.contains(&format!("`{key}` is not allowed on a test table")),
                "{key}: {e}"
            );
        }
        let e = err("[lib.l]\nsources = [\"a\"]\n[lib.l.test.u]\noutput = \"o\"\n");
        assert!(e.contains("is not allowed on a test table"), "{e}");
        assert!(err("[test.t]\nbogus = 1\n").contains("test.t: unknown key `bogus`"));
        // `programs`, `labels`, `args` and `timeout` belong to tests only.
        for key in [
            "programs = []",
            "labels = []",
            "args = []",
            "timeout = \"1s\"",
        ] {
            assert!(
                err(&format!("[bin.b]\n{key}\n")).contains("unknown key"),
                "{key}"
            );
            assert!(
                err(&format!("[lib.l]\n{key}\n")).contains("unknown key"),
                "{key}"
            );
        }
    }

    #[test]
    fn scoped_table_inherits_nothing() {
        let x = m(TEST_MANIFEST).unwrap();
        let names: Vec<_> = x.tests["engine/unit"]
            .settings
            .entries
            .iter()
            .map(|e| e.raw_key.as_str())
            .collect();
        assert_eq!(names, ["deps", "labels", "programs", "sources"]);
    }

    #[test]
    fn test_in_a_lib_table_is_reserved() {
        for key in [
            "test = 1",
            "test = \"x\"",
            "test.public = [\"a\"]",
            "test.windows = []",
        ] {
            let e = err(&format!("[lib.engine]\nsources=[\"a.c\"]\n{key}\n"));
            let name = key.split(' ').next().unwrap();
            assert!(
                e.contains("lib.engine")
                    && e.contains(&format!("`{name}`"))
                    && e.contains("reserved"),
                "{key}: {e}"
            );
            assert!(e.contains("[lib.engine.test.<name>]"), "{e}");
        }
        // Keys of a scoped table do not hide a reserved key beside the tables.
        let e = err(
            "[lib.a]\nsources=[\"a.c\"]\ntest.windows = []\n[lib.a.test.u]\nsources=[\"t.c\"]\n",
        );
        assert!(
            e.contains("`test.windows`") && e.contains("reserved"),
            "{e}"
        );
    }

    #[test]
    fn a_non_table_under_lib_test_is_an_error() {
        let e = err("[lib.a]\nsources=[\"a.c\"]\n[lib.a.test]\nsources=[\"t.c\"]\n");
        assert!(
            e.contains("lib.a.test")
                && e.contains("`sources`")
                && e.contains("[lib.a.test.<name>]"),
            "{e}"
        );
    }

    #[test]
    fn test_in_a_bin_table_points_to_top_level_tests() {
        for src in [
            "[bin.b]\nsources=[\"b.c\"]\n[bin.b.test.t]\nsources=[\"t.c\"]\n",
            "[bin.b]\nsources=[\"b.c\"]\ntest = 1\n",
            "[bin.b]\nsources=[\"b.c\"]\ntest.windows = []\n",
        ] {
            let e = err(src);
            assert!(
                e.contains("bin.b") && e.contains("no tests") && e.contains("[test.<name>]"),
                "{src}: {e}"
            );
        }
    }

    #[test]
    fn test_in_other_tables_is_just_an_unknown_key() {
        for table in ["workspace", "feature.f", "profile.p"] {
            assert!(
                err(&format!("[{table}]\ntest = 1\n")).contains("unknown key `test`"),
                "{table}"
            );
        }
    }

    #[test]
    fn top_level_test_names_are_restricted() {
        let e = err("[test.\"a/b\"]\nsources=[\"a.c\"]\n");
        assert!(e.contains("test.a/b") && e.contains("`/`"), "{e}");
        let e = err("[test.\"a:b\"]\nsources=[\"a.c\"]\n");
        assert!(e.contains("test.a:b") && e.contains("`:`"), "{e}");
        let e = err("[test.\"1a\"]\nsources=[\"a.c\"]\n");
        assert!(e.contains("not a valid name"), "{e}");
        m("[test.a-b_1]\nsources=[\"a.c\"]\n").unwrap();
    }

    #[test]
    fn scoped_test_names_are_restricted_too() {
        let base = "[lib.l]\nsources=[\"a.c\"]\n";
        let e = err(&format!("{base}[lib.l.test.\"a/b\"]\nsources=[\"t.c\"]\n"));
        assert!(e.contains("lib.l.test.a/b") && e.contains("`/`"), "{e}");
        let e = err(&format!("{base}[lib.l.test.\"a:b\"]\nsources=[\"t.c\"]\n"));
        assert!(e.contains("`:`"), "{e}");
    }

    #[test]
    fn labels_cannot_contain_a_colon() {
        let e = err("[test.t]\nlabels = [\"ok\", \"a:b\"]\n");
        assert!(
            e.contains("test.t") && e.contains("`a:b`") && e.contains("`:`"),
            "{e}"
        );
        // Under any condition, and in a scoped table.
        assert!(err("[test.t]\nlabels.windows = [\"a:b\"]\n").contains("`a:b`"));
        let e = err("[lib.l]\nsources=[\"a.c\"]\n[lib.l.test.u]\nlabels = [\"x:y\"]\n");
        assert!(e.contains("lib.l.test.u") && e.contains("`x:y`"), "{e}");
        m("[test.t]\nlabels = [\"unit\", \"slow\"]\n").unwrap();
    }

    #[test]
    fn test_list_keys_must_be_string_arrays() {
        for key in ["programs", "labels", "args"] {
            let e = err(&format!("[test.t]\n{key} = \"x\"\n"));
            assert!(
                e.contains(&format!("`{key}` must be an array of strings")),
                "{e}"
            );
            let e = err(&format!("[test.t]\n{key}.linux = [1]\n"));
            assert!(
                e.contains(&format!("`{key}.linux` must be an array of strings")),
                "{e}"
            );
        }
    }

    #[test]
    fn timeouts_are_durations() {
        let timeout = |v: &str| m(&format!("[test.t]\ntimeout = {v}\n"));
        let x = timeout("\"500ms\"").unwrap();
        assert_eq!(x.tests["t"].timeouts[0].1, Duration::from_millis(500));
        assert_eq!(
            timeout("\"1h\"").unwrap().tests["t"].timeouts[0].1,
            Duration::from_secs(3600)
        );
        for (value, why) in [
            ("\"0s\"", "greater than zero"),
            ("\"-5s\"", "negative"),
            ("\"30\"", "no unit"),
            ("\"2d\"", "unknown unit `d`"),
            ("\"\"", "empty"),
            ("30", "must be a string"),
            ("[\"1s\"]", "must be a string"),
            ("\"${option.t}\"", "literal"),
        ] {
            let e = timeout(value).unwrap_err().to_string();
            assert!(
                e.contains("test.t") && e.contains("`timeout`") && e.contains(why),
                "{value}: {e}"
            );
        }
        let e = err("[test.t]\ntimeout.windows = \"soon\"\n");
        assert!(e.contains("`timeout.windows`"), "{e}");
    }

    #[test]
    fn nothing_may_list_a_test_in_deps() {
        let base = "[lib.engine]\nsources=[\"a.c\"]\n[lib.engine.test.unit]\nsources=[\"t.c\"]\n[test.scenes]\nsources=[\"s.c\"]\n";
        for (table, dep) in [
            ("[bin.b]\nsources=[\"b.c\"]\n", "scenes"),
            ("[bin.b]\nsources=[\"b.c\"]\n", "engine/unit"),
            ("[lib.other]\nsources=[\"o.c\"]\n", "scenes"),
            ("[test.more]\nsources=[\"m.c\"]\n", "scenes"),
            ("[test.more]\nsources=[\"m.c\"]\n", "engine/unit"),
        ] {
            let (header, rest) = table.split_once('\n').unwrap();
            let e = err(&format!(
                "{base}{header}\n{rest}deps.windows = [\"{dep}\"]\n"
            ));
            assert!(
                e.contains(&format!("`{dep}` is a test"))
                    && e.contains("nothing can depend on a test"),
                "{dep}: {e}"
            );
        }
        let e = err(&format!(
            "{base}[lib.x.test.t2]\ndeps.public = [\"scenes\"]\n[lib.x]\nsources=[\"x.c\"]\n"
        ));
        assert!(
            e.contains("lib.x.test.t2") && e.contains("`scenes` is a test"),
            "{e}"
        );
        let e = err(&format!("{base}[feature.f]\ndeps = [\"scenes\"]\n"));
        assert!(
            e.contains("feature.f") && e.contains("`scenes` is a test"),
            "{e}"
        );
    }

    #[test]
    fn a_test_may_not_be_named_like_a_target_or_dependency() {
        for (decl, other) in [
            ("[lib.engine]\nsources=[\"a.c\"]\n", "lib"),
            ("[bin.engine]\nsources=[\"a.c\"]\n", "bin"),
            (
                "[dependency.engine]\npath=\"d\"\nkind=\"header-only\"\n",
                "dependency",
            ),
        ] {
            let e = err(&format!("{decl}[test.engine]\nsources=[\"t.c\"]\n"));
            assert!(
                e.starts_with("test.engine: ")
                    && e.contains(&format!(
                        "test `engine` has the same name as {other} `engine`"
                    ))
                    && e.contains("`forge build engine` would be ambiguous"),
                "{other}: {e}"
            );
        }
        // A scoped test is `<lib>/<name>` and never clashes.
        m("[lib.engine]\nsources=[\"a.c\"]\n[lib.engine.test.engine]\nsources=[\"t.c\"]\n")
            .unwrap();
    }

    #[test]
    fn an_unknown_dep_is_left_to_configure() {
        // The schema only knows tests; unknown names are reported when configuring.
        m("[test.t]\nsources=[\"t.c\"]\ndeps=[\"nonexistent\"]\n").unwrap();
    }

    #[test]
    fn test_errors_are_located_at_the_key_and_the_table() {
        use crate::config::flat::parse_located;
        let located = |src: &str| {
            let (t, l) = parse_located(src).unwrap();
            l.with_file("project.toml".into())
                .locate(parse_manifest(t).unwrap_err())
                .to_string()
        };
        let e = located("[lib.a]\nsources = [\"a.c\"]\ntest.public = []\n");
        assert!(e.starts_with("project.toml:3:"), "{e}");
        let e = located("[test.t]\nsources = [\"t.c\"]\ntimeout = \"0s\"\n");
        assert!(e.starts_with("project.toml:3:"), "{e}");
        let e = located(
            "[lib.a]\nsources = [\"a.c\"]\n[lib.a.test.u]\nsources = [\"t.c\"]\nlabels = [\"a:b\"]\n",
        );
        assert!(e.starts_with("project.toml:5:"), "{e}");
        let e = located("[bin.b]\nsources = [\"b.c\"]\n\n[bin.b.test.x]\nsources = [\"x.c\"]\n");
        assert!(e.starts_with("project.toml:4:"), "{e}");
        let e = located("[bin.b]\nsources = [\"b.c\"]\ntest.windows = []\n");
        assert!(e.starts_with("project.toml:3:"), "{e}");
        let e = located("[test.\"a/b\"]\nsources = [\"x.c\"]\n");
        assert!(e.starts_with("project.toml:1:"), "{e}");
        let e = located("[lib.a]\nsources = [\"a.c\"]\n[lib.a.test]\nsources = [\"x.c\"]\n");
        assert!(e.starts_with("project.toml:3:"), "{e}");
        let e = located("[lib.a]\nsources = [\"a.c\"]\n[test.t]\ndeps = [\"t\"]\n");
        assert!(
            e.starts_with("project.toml:4:") && e.contains("`t` is a test"),
            "{e}"
        );
    }
}
