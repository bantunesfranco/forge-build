use super::*;
use crate::config::key::Visibility;
use crate::config::schema::{EXPOSE_KEYS, REQUIRES_KEYS};
use crate::config::vocab::{Arch, Axis, CompilerCond, Os};
use crate::configure::system_libs::{LOGICAL, SystemLib, resolve_logical};
use crate::lsp::schema::{Values, values};

const KINDS: [TableKind; 8] = [
    TableKind::Workspace,
    TableKind::Option,
    TableKind::Feature,
    TableKind::Profile,
    TableKind::Dependency,
    TableKind::Lib,
    TableKind::Bin,
    TableKind::Test,
];

#[test]
fn every_key_value_and_condition_has_a_text() {
    let mut missing = Vec::new();
    let mut texts: Vec<&str> = vec![REMOVE];
    let mut has = |what: String, text: std::option::Option<&'static str>| match text {
        Some(text) => texts.push(text),
        None => missing.push(what),
    };
    for kind in KINDS {
        has(format!("{kind:?}"), Some(table(kind)));
        for name in kind.rules().names() {
            has(format!("{kind:?} {name}"), key(kind, name).map(|t| t.what));
            let fixed = match values(kind, name) {
                Values::Fixed(values) => values,
                Values::Bool => vec!["true", "false"],
                Values::Names(_) | Values::Free => Vec::new(),
            };
            for v in fixed {
                has(format!("{name} = {v}"), value(name, v));
            }
        }
    }
    let conditions = (Os::ALL.iter().map(|c| c.as_str()))
        .chain(CompilerCond::ALL.iter().map(|c| c.as_str()))
        .chain(Arch::ALL.iter().map(|c| c.as_str()));
    for name in conditions {
        has(name.to_owned(), condition(name));
    }
    for v in [Visibility::Public, Visibility::Private] {
        has(v.as_str().to_owned(), visibility(v.as_str()));
    }
    for axis in Axis::ALL {
        for outer in ["when", "alias"] {
            has(
                format!("{outer}.{}", axis.as_str()),
                inner(outer, axis.as_str()),
            );
        }
    }
    for (outer, keys) in [("requires", REQUIRES_KEYS), ("expose", EXPOSE_KEYS)] {
        for name in keys {
            has(format!("{outer}.{name}"), inner(outer, name));
        }
    }
    for name in LOOKUPS {
        has(format!("${{{name}}}"), lookup(name));
    }
    assert!(missing.is_empty(), "no text for {missing:?}");

    // What completion shows of them: one line of plain text.
    for text in texts {
        let short = summary(text);
        assert!(!short.is_empty() && !short.contains(['\n', '`']), "{text}");
    }
}

#[test]
fn only_the_keys_of_a_table_have_a_text() {
    assert!(key(TableKind::Lib, "programs").is_none());
    assert!(key(TableKind::Option, "defines").is_none());
    assert!(key(TableKind::Profile, "deps").is_none());
    assert!(key(TableKind::Lib, "nope").is_none());
    assert!(value("opt", "fast").is_none());
    assert!(condition("public").is_none());
    assert!(inner("options", "os").is_none());
}

#[test]
fn every_lookup_is_one_that_forge_expands() {
    let options = std::collections::BTreeMap::new();
    let ctx = crate::configure::lookup::LookupCtx {
        options: &options,
        platform: crate::config::vocab::Platform {
            os: Os::Linux,
            arch: Arch::X86_64,
            compiler: crate::config::vocab::Compiler::Gcc,
        },
        profile: "debug",
        alias: None,
    };
    for name in LOOKUPS {
        let written = format!("${{{name}}}");
        assert!(
            crate::configure::lookup::expand(&written, &ctx).is_ok(),
            "{name}"
        );
    }
}

#[test]
fn the_first_sentence_is_the_summary() {
    assert_eq!(summary("value"), "value");
    assert_eq!(summary("Such as `a.b`. More."), "Such as a.b.");
}

/// What the text of a system library names is what forge links for it.
#[test]
fn system_libraries_are_the_ones_that_are_linked() {
    for name in LOGICAL {
        let text = value("system", name).unwrap();
        for os in Os::ALL {
            for lib in resolve_logical(name, *os).unwrap() {
                let (SystemLib::Lib(lib) | SystemLib::Framework(lib)) = lib;
                assert!(text.contains(&lib), "{name}: {lib}");
            }
        }
    }
}
