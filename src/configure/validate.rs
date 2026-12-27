//! Platform-independent validation (spec 12: typos fail loudly).
//!
//! The merge only looks at the entries whose condition matches the platform
//! being configured, so a typo under `.linux` would pass on Windows and fail
//! on a colleague's machine. This pass walks every entry of every table, under
//! every condition, in every feature and in every profile, and applies the
//! same checks (and the same messages) as the platform path.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::{
    ConfigError, keep,
    key::Key,
    schema::{
        DepSource, DependencyDecl, FeatureDecl, Manifest, Table, TargetKind, TestScope, Unread,
    },
    types::{Define, LibKind, Opt, Subsystem, Warnings},
    vocab::{Arch, Compiler, Os, Platform},
};
use crate::configure::lookup::{LookupCtx, expand};
use crate::configure::merge::Sourced;
use crate::configure::system_libs::LOGICAL;

use super::test_units::own_lib_message;
use super::{
    LIST_KEYS, check_output, exe_dependency_message, invalid, logical_dependency_message,
    unknown_dependency_message, unknown_feature_message, unknown_system_message, want_bool,
    want_str, wrong_type,
};

/// What the names in `deps` and `features` may be.
struct Names<'a> {
    m: &'a Manifest,
    unread: &'a Unread,
    /// Every declared option, with a placeholder value, for `${option.x}`.
    options: BTreeMap<String, String>,
}

/// The first mistake, if there is one.
pub fn validate(m: &Manifest) -> Result<(), ConfigError> {
    let mut errors = Vec::new();
    check_all(m, &Unread::default(), &mut errors);
    match errors.into_iter().next() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Adds every mistake to `errors`. What is `unread` counts as declared.
pub(crate) fn check_all(m: &Manifest, unread: &Unread, errors: &mut Vec<ConfigError>) {
    let names = Names {
        m,
        unread,
        options: m
            .options
            .keys()
            .chain(&unread.options)
            .chain(&unread.misplaced)
            .map(|name| (name.clone(), String::new()))
            .collect(),
    };
    let mut tables: Vec<&Table> = vec![&m.workspace.settings];
    tables.extend(m.profiles.values());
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
        for entry in &table.entries {
            names.entry(table, entry, errors);
        }
    }
    for dep in m.dependencies.values() {
        names.dependency_source(dep, errors);
    }
    for test in m.tests.values() {
        if let TestScope::Lib(lib) = &test.scope {
            check_own_lib(&test.settings, lib, errors);
        }
    }
}

/// A scoped test has full access to its library; listing it in `deps`, under
/// any condition, is an error.
fn check_own_lib(table: &Table, lib: &str, errors: &mut Vec<ConfigError>) {
    for e in &table.entries {
        if e.key.name == "deps"
            && !e.key.remove
            && e.value
                .as_array()
                .is_some_and(|items| items.iter().any(|i| i.as_str() == Some(lib)))
        {
            errors.push(ConfigError::at_key(
                &table.origin,
                &e.raw_key,
                own_lib_message(lib),
            ));
        }
    }
}

/// True when `s` is still a template; its final text is only known per platform.
fn is_template(s: &str) -> bool {
    s.contains("${")
}

impl Names<'_> {
    fn entry(
        &self,
        table: &Table,
        e: &crate::config::schema::Entry,
        errors: &mut Vec<ConfigError>,
    ) {
        self.lookups(table, e, errors);
        let key = e.key.name.as_str();
        let sourced = |value: &toml::Value| Sourced {
            value: value.clone(),
            origin: table.origin.clone(),
            raw_key: e.raw_key.clone(),
            template: None,
        };

        if !LIST_KEYS.contains(&key) {
            if e.value.is_array() {
                errors.push(ConfigError::at_key(
                    &table.origin,
                    &e.raw_key,
                    format!("`{}` is not a list and cannot be an array", e.raw_key),
                ));
            } else {
                keep(errors, scalar(&sourced(&e.value), key));
            }
            return;
        }
        let Some(items) = e.value.as_array() else {
            errors.push(ConfigError::at_key(
                &table.origin,
                &e.raw_key,
                format!("`{}` must be an array", e.raw_key),
            ));
            return;
        };
        // A removal of raw flags may write a sequence, whose shape the schema
        // checked: each entry of it is checked like an entry written alone.
        let items = items.iter().flat_map(|item| match item {
            toml::Value::Array(sequence) if e.key.remove => sequence.as_slice(),
            _ => std::slice::from_ref(item),
        });
        for item in items {
            keep(errors, self.item(&sourced(item), &e.key));
        }
    }

    /// One entry of the list `key`.
    fn item(&self, s: &Sourced, key: &Key) -> Result<(), ConfigError> {
        let text = want_str(s)?;
        if is_template(text) {
            return Ok(());
        }
        match key.name.as_str() {
            "defines" => {
                text.parse::<Define>()
                    .map_err(|message: String| invalid(s, message))?;
            }
            "flags" | "link_flags" => {
                crate::config::types::check_flag(&format!("{}.{}", s.origin, s.raw_key), text)
                    .map_err(|e| e.in_key(&s.origin, &s.raw_key))?;
            }
            "deps" => self.dependency(s, text, key.remove)?,
            "features" => {
                if !self.m.features.contains_key(text)
                    && !self.unread.features.contains(text)
                    && !self.unread.misplaced.contains(text)
                {
                    let declared: BTreeSet<&str> = self
                        .m
                        .features
                        .keys()
                        .chain(&self.unread.features)
                        .map(String::as_str)
                        .collect();
                    let declared: Vec<&str> = declared.into_iter().collect();
                    return Err(ConfigError::at_key(
                        &s.origin,
                        &s.raw_key,
                        unknown_feature_message(text, &declared),
                    ));
                }
            }
            // Without a condition the name is a logical one (spec 9).
            "system" if key.condition.is_none() && !key.remove && !LOGICAL.contains(&text) => {
                return Err(invalid(s, unknown_system_message(text)));
            }
            _ => {}
        }
        Ok(())
    }

    /// Platform lookups always succeed, so any platform will do here.
    fn dummy_ctx(&self) -> LookupCtx<'_> {
        LookupCtx {
            options: &self.options,
            platform: Platform {
                os: Os::Linux,
                arch: Arch::X86_64,
                compiler: Compiler::Gcc,
            },
            profile: "debug",
            alias: None,
        }
    }

    /// Every string in the value must expand, so unknown lookups and unknown
    /// `${option.x}` names are found whatever the condition.
    fn lookups(
        &self,
        table: &Table,
        e: &crate::config::schema::Entry,
        errors: &mut Vec<ConfigError>,
    ) {
        let mut messages = Vec::new();
        check_strings(&e.value, &self.dummy_ctx(), &mut messages);
        errors.extend(messages.into_iter().map(|message| {
            ConfigError::at_key(
                &table.origin,
                &e.raw_key,
                format!("`{}`: {message}", e.raw_key),
            )
        }));
    }

    /// The lookups in `path` and `find`.
    fn dependency_source(&self, dep: &DependencyDecl, errors: &mut Vec<ConfigError>) {
        let origin = &dep.settings.origin;
        let path;
        let fields: Vec<(&str, &str)> = match &dep.source {
            DepSource::Path(p) => {
                path = p.to_string_lossy().into_owned();
                vec![("path", path.as_str())]
            }
            DepSource::Git { .. } | DepSource::Host => Vec::new(),
        };
        let ctx = self.dummy_ctx();
        for (field, text) in fields
            .into_iter()
            .chain(dep.find.as_deref().map(|f| ("find", f)))
        {
            let expanded = expand(text, &ctx).map_err(|message| {
                ConfigError::at_key(origin, field, format!("`{field}`: {message}"))
            });
            keep(errors, expanded);
        }
    }

    /// Whether `deps` may list `dep`, or take it out with `remove.deps`.
    fn dependency(&self, s: &Sourced, dep: &str, remove: bool) -> Result<(), ConfigError> {
        let unread = self.unread;
        let dependency = self.m.dependencies.contains_key(dep) || unread.dependencies.contains(dep);
        let executable = || ConfigError::at_key(&s.origin, &s.raw_key, exe_dependency_message(dep));
        if let Some(target) = self.m.targets.get(dep) {
            // A name declared twice is reported where it is declared.
            return match target.kind {
                TargetKind::Bin if !dependency => Err(executable()),
                _ => Ok(()),
            };
        }
        if unread.bins.contains(dep) {
            return Err(executable());
        }
        // The schema says why a test cannot be listed.
        let test = !remove && (self.m.tests.contains_key(dep) || unread.tests.contains(dep));
        if dependency || test || unread.libs.contains(dep) || unread.misplaced.contains(dep) {
            return Ok(());
        }
        let message = if LOGICAL.contains(&dep) {
            logical_dependency_message(dep)
        } else {
            unknown_dependency_message(dep)
        };
        Err(ConfigError::at_key(&s.origin, &s.raw_key, message))
    }
}

fn check_strings(v: &toml::Value, ctx: &LookupCtx, messages: &mut Vec<String>) {
    match v {
        toml::Value::String(s) => messages.extend(expand(s, ctx).err()),
        toml::Value::Array(items) => {
            items.iter().for_each(|i| check_strings(i, ctx, messages));
        }
        toml::Value::Table(t) => t.values().for_each(|i| check_strings(i, ctx, messages)),
        _ => {}
    }
}

/// The type of a scalar key, checked when the value is not a template.
fn scalar(s: &Sourced, key: &str) -> Result<(), ConfigError> {
    let literal = |s: &Sourced| s.value.as_str().is_none_or(|t| !is_template(t));
    match key {
        "warnings_as_errors" | "debug_info" | "asserts" | "lto" => {
            if literal(s) {
                want_bool(s)?;
            }
        }
        "warnings" => parse_enum::<Warnings>(s, literal(s))?,
        "opt" => parse_enum::<Opt>(s, literal(s))?,
        "subsystem" => parse_enum::<Subsystem>(s, literal(s))?,
        // Only a lib table has a `kind` entry: a dependency's is structural.
        "kind" => parse_enum::<LibKind>(s, literal(s))?,
        "output" | "root" | "lib_dir" => {
            let text = want_str(s)?;
            if key == "output" && !is_template(text) {
                check_output(s, text.to_string())?;
            }
        }
        "options" if !s.value.is_table() => return Err(wrong_type(s, "a table")),
        _ => {}
    }
    Ok(())
}

fn parse_enum<T: std::str::FromStr<Err = String>>(
    s: &Sourced,
    literal: bool,
) -> Result<(), ConfigError> {
    let text = want_str(s)?;
    if literal {
        text.parse::<T>().map_err(|e| invalid(s, e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{flat::parse_flat, schema::parse_manifest};

    fn check(src: &str) -> Result<(), ConfigError> {
        validate(&parse_manifest(parse_flat(src).unwrap()).unwrap())
    }

    fn rejected(src: &str) -> String {
        check(src)
            .expect_err("expected a validation error")
            .to_string()
    }

    const LIB: &str = "[lib.a]\nsources = [\"a.c\"]\n";

    #[test]
    fn unknown_lookups_fail_under_any_condition() {
        let e = rejected(&format!("{LIB}defines.macos = [\"${{bogus}}\"]\n"));
        assert!(
            e.starts_with("lib.a: ") && e.contains("defines.macos") && e.contains("bogus"),
            "{e}"
        );
        let e = rejected(&format!("{LIB}flags.windows = [\"-D${{option.nope}}\"]\n"));
        assert!(e.contains("unknown option `nope`"), "{e}");
        // Declared options and platform lookups are fine under any condition.
        check(&format!(
            "[option.x]\ntype = \"string\"\ndefault = \"v\"\n{LIB}defines.macos = [\"A_${{option.x}}_${{triplet}}\"]\n"
        ))
        .unwrap();
    }

    #[test]
    fn list_and_scalar_shapes_are_checked() {
        let e = rejected(&format!("{LIB}defines.macos = \"A\"\n"));
        assert!(e.contains("lib.a") && e.contains("must be an array"), "{e}");
        let e = rejected(&format!("{LIB}warnings.macos = [\"high\"]\n"));
        assert!(e.contains("not a list"), "{e}");
        let e = rejected(&format!("{LIB}defines.macos = [3]\n"));
        assert!(e.contains("expected a string"), "{e}");
        let e = rejected(&format!("{LIB}opt.windows = \"fast\"\n"));
        assert!(e.contains("opt.windows"), "{e}");
        let e = rejected(&format!("{LIB}warnings_as_errors.macos = \"maybe\"\n"));
        assert!(e.contains("true or false"), "{e}");
        let e = rejected(&format!("{LIB}defines.linux = [\"1BAD\"]\n"));
        assert!(e.contains("defines.linux"), "{e}");
        let e = rejected(&format!("{LIB}flags.linux = [\"-O2 -g\"]\n"));
        assert!(e.contains("whitespace"), "{e}");
    }

    #[test]
    fn deps_names_are_checked_under_any_condition() {
        let e = rejected(&format!("{LIB}deps.macos = [\"nosuchdep\"]\n"));
        assert!(e.starts_with("lib.a: ") && e.contains("`nosuchdep`"), "{e}");
        let e = rejected(&format!("{LIB}deps.macos = [\"threads\"]\n"));
        assert!(e.contains("is a system library"), "{e}");
        let e = rejected(&format!(
            "{LIB}deps.public.macos = [\"m\"]\n[bin.m]\nsources = [\"m.c\"]\n"
        ));
        assert!(e.contains("cannot depend on an executable `m`"), "{e}");
        check(&format!(
            "{LIB}[lib.b]\nsources = [\"b.c\"]\ndeps.macos = [\"a\", \"d\"]\n[dependency.d]\npath = \"d\"\nkind = \"header-only\"\n"
        ))
        .unwrap();
    }

    #[test]
    fn feature_names_name_the_table_that_lists_them() {
        let e = rejected(&format!("[workspace]\nfeatures.macos = [\"nope\"]\n{LIB}"));
        assert!(
            e.starts_with("workspace: ") && e.contains("unknown feature `nope`"),
            "{e}"
        );
        let e = rejected(&format!(
            "[feature.f]\ndefines = [\"A\"]\n{LIB}features.windows = [\"g\"]\n"
        ));
        assert!(
            e.starts_with("lib.a: ") && e.contains("declared features: f"),
            "{e}"
        );
    }

    #[test]
    fn unconditional_system_names_must_be_logical() {
        let e = rejected(&format!("{LIB}system.public = [\"openGL\"]\n"));
        assert!(e.contains("unknown system library `openGL`"), "{e}");
        // Under a condition the name is a literal library.
        check(&format!("{LIB}system.windows = [\"winmm\"]\n")).unwrap();
    }

    #[test]
    fn unlisted_features_and_inactive_profiles_are_checked() {
        let e = rejected(&format!("[feature.f]\nsystem = [\"opengll\"]\n{LIB}"));
        assert!(e.contains("feature.f"), "{e}");
        let e = rejected(&format!(
            "[profile.release]\ndefines = [\"${{bogus}}\"]\n{LIB}"
        ));
        assert!(e.contains("profile.release") && e.contains("bogus"), "{e}");
        let e = rejected(&format!(
            "[option.o]\ntype = \"bool\"\ndefault = true\n[feature.o.true]\ndefines.macos = [\"${{nope}}\"]\n{LIB}"
        ));
        assert!(e.contains("feature.o.true"), "{e}");
    }

    #[test]
    fn dependency_tables_are_checked() {
        let e = rejected(
            "[dependency.d]\npath = \"d\"\nkind = \"header-only\"\ndeps.macos = [\"zz\"]\n",
        );
        assert!(e.starts_with("dependency.d: ") && e.contains("`zz`"), "{e}");
    }

    #[test]
    fn dependency_source_lookups_are_checked() {
        let e = rejected("[dependency.d]\npath = \"v/${bogus}\"\nkind = \"header-only\"\n");
        assert!(
            e.starts_with("dependency.d: ") && e.contains("`path`") && e.contains("bogus"),
            "{e}"
        );
        let e = rejected("[dependency.d]\nkind = \"system\"\nfind = \"x${nope}\"\n");
        assert!(e.contains("`find`"), "{e}");
        check("[dependency.d]\npath = \"v/${os}\"\nkind = \"header-only\"\n").unwrap();
    }

    #[test]
    fn lib_kind_is_checked_when_literal() {
        let e = rejected("[lib.a]\nsources = [\"a.c\"]\nkind = \"dynamic\"\n");
        assert!(
            e.starts_with("lib.a: ") && e.contains("`kind`") && e.contains("static, shared"),
            "{e}"
        );
        let e = rejected("[lib.a]\nsources = [\"a.c\"]\nkind = 3\n");
        assert!(e.contains("lib.a") && e.contains("a string"), "{e}");
        check("[lib.a]\nsources = [\"a.c\"]\nkind = \"shared\"\n").unwrap();
        // A template is only known once the options are.
        check(
            "[option.k]\ntype = \"string\"\ndefault = \"x\"\n[lib.a]\nsources = [\"a.c\"]\nkind = \"${option.k}\"\n",
        )
        .unwrap();
    }

    #[test]
    fn output_is_checked_under_any_condition() {
        let e = rejected("[bin.a]\nsources = [\"a.c\"]\noutput.macos = \"../x\"\n");
        assert!(e.contains("bin.a") && e.contains("`output`"), "{e}");
    }
}
