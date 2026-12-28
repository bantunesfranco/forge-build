use std::collections::BTreeSet;
use std::path::Path;

use super::*;
use crate::config;

/// The items at the `|` of `marked`, and the document without it. What every
/// item must hold is checked on the way.
fn items(marked: &str) -> (Document, Vec<Item>) {
    let cursor = marked.find('|').expect("a cursor");
    let doc = Document::new(marked.replacen('|', "", 1));
    let at = doc.range(cursor..cursor).start;
    let items = complete(&doc, at);
    for item in &items {
        holds(at, item);
    }
    (doc, items)
}

/// LSP: on the line of the cursor, and around it.
fn holds(at: Position, item: &Item) {
    let Range { start, end } = item.replace;
    assert_eq!((start.line, end.line), (at.line, at.line), "{item:?}");
    assert!(
        start.character <= at.character && at.character <= end.character,
        "{at:?} is not in {item:?}"
    );
    assert!(!item.insert.contains('\n'), "{item:?}");
}

fn labels(marked: &str) -> Vec<String> {
    items(marked).1.into_iter().map(|i| i.label).collect()
}

/// `marked` with `item` put in, and the cursor after what it inserted.
fn put(doc: &Document, text: &str, item: &Item) -> String {
    let start = doc.offset(item.replace.start);
    let end = doc.offset(item.replace.end);
    format!("{}{}|{}", &text[..start], item.insert, &text[end..])
}

/// The text after the item `label` is chosen at the `|` of `marked`.
#[track_caller]
fn choose(marked: &str, label: &str) -> String {
    let (doc, items) = items(marked);
    let found: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    let item = items
        .iter()
        .find(|i| i.label == label)
        .unwrap_or_else(|| panic!("no {label:?} in {found:?} at {marked:?}"));
    put(&doc, &marked.replacen('|', "", 1), item)
}

/// Each case: a text with a cursor, and the labels there, separated by spaces.
#[track_caller]
fn check(cases: &[(&str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|&(marked, expected)| {
            let got = labels(marked).join(" ");
            (got != expected).then(|| format!("{marked:?}\n   got {got}\n  want {expected}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Each case: a text with a cursor, the label chosen, and the text after it.
#[track_caller]
fn chosen(cases: &[(&str, &str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|&(marked, label, expected)| {
            let got = choose(marked, label);
            (got != expected)
                .then(|| format!("{marked:?} {label}\n   got {got:?}\n  want {expected:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

const TABLES: &str = "workspace option. feature. profile. dependency. lib. bin. test.";
const VISIBLE: &str = "include defines flags link_flags system deps";
const CONDITIONS: &str = "windows linux macos bsd msvc gcc clang apple_clang clang_cl \
                          gcc_like msvc_like x86_64 x86 arm64 arm";

/// Two libraries, a bin, two dependencies, options and features.
const DECLARED: &str = r#"
[option.simd]
type = "enum"
values = ["sse", "avx", "sse4.2"]
[option.werror]
type = "bool"
[option.name]
type = "string"
[feature.simd.avx]
[feature.extra]
[dependency.glm]
kind = "header-only"
path = "glm"
[dependency.zlib]
[lib.engine]
[lib.net]
[bin.app]
[test.scenes]
"#;

/// `DECLARED` and then `rest`.
fn after_declared(rest: &str) -> String {
    format!("{DECLARED}{rest}")
}

#[test]
fn headers_at_a_bracket() {
    check(&[
        ("[|", TABLES),
        ("[|]", TABLES),
        ("[li|]", TABLES),
        (
            "[workspace]\n[|",
            "option. feature. profile. dependency. lib. bin. test.",
        ),
        ("[work|space]\n", TABLES),
        (
            "[|\n[lib.engine]\n",
            "workspace option. feature. profile. dependency. lib. bin. test. lib.engine.test.",
        ),
        (
            "[lib.engine.test.a]\n[lib.net]\n[|",
            "workspace option. feature. profile. dependency. lib. bin. test. \
             lib.engine.test. lib.net.test.",
        ),
        ("[lib.engine]\n[lib.|", "engine.test."),
        ("[lib.engine]\n[lib.engine.|", "test."),
        ("[lib.engine.|", "test."),
        ("[lib.|", ""),
        ("[lib.engine.test.|", ""),
        ("[bin.|", ""),
        ("[test.|", ""),
        ("[dependency.|", ""),
        ("[option.|", ""),
        ("[workspace.|", ""),
        ("[lib]|", ""),
        ("[[|", ""),
    ]);
}

#[test]
fn headers_of_features_and_profiles() {
    check(&[
        (&after_declared("[feature.|"), "simd. werror."),
        (&after_declared("[feature.simd.|"), "sse sse4.2"),
        (&after_declared("[feature.simd.av|]"), "sse sse4.2"),
        (&after_declared("[feature.werror.|"), "true false"),
        (&after_declared("[feature.name.|"), ""),
        (&after_declared("[feature.nope.|"), ""),
        // No option is left to start one with once each value has its table.
        (
            "[option.w]\ntype = \"bool\"\n[feature.w.true]\n[feature.|",
            "w.",
        ),
        (
            "[option.w]\ntype = \"bool\"\n[feature.w.true]\n[feature.w.false]\n[feature.|",
            "",
        ),
        (
            "[feature.simd.|\n[option.simd]\ntype = \"bool\"\n",
            "true false",
        ),
        ("[profile.|", "debug release relwithdebinfo"),
        ("[profile.debug]\n[profile.|]", "release relwithdebinfo"),
        ("[profile.de|bug]\n", "debug release relwithdebinfo"),
        ("[profile.debug.|", ""),
    ]);
    chosen(&[
        (
            &after_declared("[feature.simd.|]"),
            "sse4.2",
            &after_declared("[feature.simd.\"sse4.2\"|]"),
        ),
        (
            &after_declared("[feature.simd.\"ss|\"]"),
            "sse4.2",
            &after_declared("[feature.simd.\"sse4.2|\"]"),
        ),
    ]);
}

#[test]
fn headers_above_the_first_table() {
    let all = "[workspace] [option. [feature. [profile. [dependency. [lib. [bin. [test.";
    check(&[
        ("|", all),
        ("# top\n  |\n", all),
        ("| # top\n", all),
        (
            "|\n[workspace]\n",
            "[option. [feature. [profile. [dependency. [lib. [bin. [test.",
        ),
        (
            "|\n[lib.engine]\n",
            "[workspace] [option. [feature. [profile. [dependency. [lib. [bin. [test. \
             [lib.engine.test.",
        ),
        // Typed without its bracket: the labels begin like what is replaced.
        ("li|", TABLES),
        // A key has no table to go in.
        ("| = 1", ""),
        ("name| = 1", ""),
        ("a.|", ""),
        ("\"a|\"", ""),
    ]);
    chosen(&[
        ("|", "[lib.", "[lib.|"),
        ("|\n", "[workspace]", "[workspace]|\n"),
        ("li|\n", "lib.", "[lib.|\n"),
    ]);
}

#[test]
fn keys_of_each_table() {
    let lib = format!(
        "{VISIBLE} sources features warnings warnings_as_errors opt output root kind remove."
    );
    let bin = format!(
        "{VISIBLE} sources features warnings warnings_as_errors opt output subsystem root remove."
    );
    let test = format!(
        "{VISIBLE} sources features programs labels args warnings warnings_as_errors opt \
         subsystem timeout root remove."
    );
    let workspace = format!(
        "{VISIBLE} sources features warnings warnings_as_errors name version c cxx requires \
         remove."
    );
    let profile = "include defines flags link_flags system warnings warnings_as_errors opt \
                   debug_info asserts lto remove.";
    let dependency = format!(
        "{VISIBLE} features files libs lib_dir options kind git rev path root alias find \
         system_headers expose remove."
    );
    let option = "default type values doc";
    let feature = format!("{VISIBLE} when remove.");
    check(&[
        ("[lib.a]\n|", &lib),
        ("[lib.a]\ndef|", &lib),
        ("[bin.a]\n|", &bin),
        ("[test.t]\n|", &test),
        ("[lib.a.test.t]\n|", &test),
        ("[workspace]\n|", &workspace),
        ("[profile.debug]\n|", profile),
        ("[dependency.d]\n|", &dependency),
        ("[option.o]\n|", option),
        ("[feature.f]\n|", &feature),
        ("[feature.o.v]\n[option.o]\n|", option),
        ("[option.o]\n[feature.o.v]\n|", &feature),
        // A feature that is an option's takes one table per value, and no keys.
        ("[option.o]\n[feature.o]\n|", ""),
        ("[other]\n|", ""),
        ("[lib]\n|", ""),
    ]);
}

#[test]
fn a_key_is_not_offered_twice() {
    check(&[
        (
            "[lib.a]\nsources = []\ndefines.public = []\n|\nkind = \"static\"\n",
            &format!(
                "{VISIBLE} sources. features warnings warnings_as_errors opt output root remove."
            ),
        ),
        // The key at the cursor is not one of those written.
        (
            "[profile.p]\nopt| = \"max\"\nlto = true\n",
            "include defines flags link_flags system warnings warnings_as_errors opt debug_info \
             asserts lto. remove.",
        ),
        (
            "[option.o]\nty|pe = \"enum\"\nvalues = []\n",
            "default type doc",
        ),
        // A table of its own writes the key too.
        (
            "[feature.f]\n|\n[feature.f.when]\nos = \"linux\"\n",
            &format!("{VISIBLE} remove."),
        ),
    ]);
}

#[test]
fn a_written_key_leads_on_to_its_suffixes() {
    let has = |marked: &str, label: &str| labels(marked).iter().any(|found| found == label);
    for (marked, label) in [
        ("[lib.a]\ndefines = []\ndef|", "defines."),
        ("[lib.a]\ndefines = []\ndefines.public = []\n|", "defines."),
        ("[lib.a]\nopt = \"max\"\n|", "opt."),
        ("[lib.a]\ndefines.public = []\ndefines.|", "public."),
        ("[lib.a]\nremove.sources = []\nremove.|", "sources."),
        (
            "[lib.a]\nremove.defines.public = []\nremove.defines.|",
            "public.",
        ),
        ("[dependency.d]\noptions = {}\n|", "options."),
        ("[option.o]\ndefault = 1\n|", "default."),
    ] {
        assert!(has(marked, label), "{label} at {marked:?}");
        let plain = label.trim_end_matches('.');
        assert!(!has(marked, plain), "{plain} at {marked:?}");
    }
    // No suffix is left, none is taken, or there is no room for one.
    let full: String = CONDITIONS
        .split_whitespace()
        .map(|c| format!("sources.{c} = []\n"))
        .collect();
    for (marked, name) in [
        (&*format!("[lib.a]\nsources = []\n{full}|"), "sources"),
        ("[lib.a]\nkind = \"static\"\n|", "kind"),
        ("[lib.a]\ndefines = []\n\"def|\"", "defines"),
        ("[lib.a]\ndefines.public = []\ndefines.\"|\"", "public"),
    ] {
        let found = labels(marked);
        let offered = |label: &String| label.trim_end_matches('.') == name;
        assert!(!found.iter().any(offered), "{found:?} at {marked:?}");
    }
    // With every condition written the visibility still leads on.
    let marked = format!(
        "[lib.a]\ndefines = []\n{}|",
        full.replace("sources", "defines")
    );
    assert!(has(&marked, "defines."));
    chosen(&[
        (
            "[lib.a]\ndefines = []\ndef|",
            "defines.",
            "[lib.a]\ndefines = []\ndefines.|",
        ),
        (
            "[lib.a]\ndefines = []\ndef|.windows = []",
            "defines.",
            "[lib.a]\ndefines = []\ndefines|.windows = []",
        ),
        (
            "[lib.a]\ndefines.public = []\ndefines.|",
            "public.",
            "[lib.a]\ndefines.public = []\ndefines.public.|",
        ),
    ]);
}

#[test]
fn keys_that_the_others_rule_out() {
    let keys = |text: &str| -> BTreeSet<String> { labels(text).into_iter().collect() };
    let has = |text: &str, key: &str| keys(text).contains(key);
    for (text, without, with) in [
        ("[dependency.d]\ngit = \"u\"\n|", "path", "rev"),
        ("[dependency.d]\nrev = \"1\"\n|", "path", "git"),
        ("[dependency.d]\npath = \"p\"\n|", "git", "kind"),
        ("[dependency.d]\npath = \"p\"\n|", "rev", "find"),
        ("[dependency.d]\nkind = \"system\"\n|", "path", "find"),
        ("[dependency.d]\nkind = \"system\"\n|", "git", "find"),
        ("[option.o]\ntype = \"bool\"\n|", "values", "default"),
    ] {
        assert!(!has(text, without), "{without} at {text:?}");
        assert!(has(text, with), "{with} at {text:?}");
    }
    check(&[
        (
            "[dependency.d]\npath = \"p\"\nkind = \"|\"",
            "header-only sources cmake prebuilt",
        ),
        ("[option.o]\nvalues = [\"a\"]\ntype = |", "enum"),
    ]);
}

#[test]
fn suffixes_after_a_key() {
    let visible = format!("public private {CONDITIONS}");
    check(&[
        ("[lib.a]\ndefines.|", &visible),
        ("[lib.a]\ndefines.pu| = []", &visible),
        ("[lib.a]\ndefines.|public = []", &visible),
        ("[lib.a]\ndefines.public.|", CONDITIONS),
        ("[lib.a]\ndefines.private.win|", CONDITIONS),
        ("[lib.a]\ndefines.windows.|", ""),
        ("[lib.a]\nsources.|", CONDITIONS),
        ("[lib.a]\nopt.|", CONDITIONS),
        ("[lib.a]\nkind.|", ""),
        ("[lib.a]\nnope.|", ""),
        ("[lib.a]\nsubsystem.|", ""),
        ("[dependency.d]\noptions.|", CONDITIONS),
        ("[option.o]\ndefault.|", CONDITIONS),
        ("[workspace]\nrequires.|", ""),
        ("[lib.a]\nremove.|", &format!("{VISIBLE} sources features")),
        ("[lib.a]\nremove.defines.|", &visible),
        ("[lib.a]\nremove.defines.public.|", CONDITIONS),
        ("[lib.a]\nremove.sources.|", CONDITIONS),
        ("[lib.a]\nremove.opt.|", ""),
        (
            "[lib.a]\nremove.defines = []\nremove.|",
            "include defines. flags link_flags system deps sources features",
        ),
        // What is written with a suffix is not offered again.
        (
            "[lib.a]\ndefines.public = []\ndefines.windows = []\ndefines.|",
            "public. private linux macos bsd msvc gcc clang apple_clang clang_cl gcc_like \
             msvc_like x86_64 x86 arm64 arm",
        ),
    ]);
}

#[test]
fn what_a_key_inserts() {
    chosen(&[
        ("[lib.a]\ndef|", "defines", "[lib.a]\ndefines = |"),
        ("[lib.a]\ndef| = []", "defines", "[lib.a]\ndefines| = []"),
        ("[lib.a]\ndef|=[]", "defines", "[lib.a]\ndefines|=[]"),
        (
            "[lib.a]\ndef|.public = []",
            "defines",
            "[lib.a]\ndefines|.public = []",
        ),
        (
            "[lib.a]\ndefines.|",
            "public",
            "[lib.a]\ndefines.public = |",
        ),
        (
            "[lib.a]\ndefines.wi| = []",
            "windows",
            "[lib.a]\ndefines.windows| = []",
        ),
        ("[lib.a]\nrem|", "remove.", "[lib.a]\nremove.|"),
        (
            "[lib.a]\nrem|.defines = []",
            "remove.",
            "[lib.a]\nremove|.defines = []",
        ),
        ("[lib.a]\n\"def|\"", "defines", "[lib.a]\n\"defines|\""),
        (
            "[lib.a]\n|\r\n[lib.b]\r\n",
            "kind",
            "[lib.a]\nkind = |\r\n[lib.b]\r\n",
        ),
    ]);
}

#[test]
fn values_from_a_fixed_set() {
    let logical = "opengl threads dl sockets math window";
    check(&[
        ("[lib.a]\nopt = |", "none size speed max"),
        ("[lib.a]\nopt = \"sp|\"", "none size speed max"),
        ("[lib.a]\nopt.windows = |", "none size speed max"),
        ("[lib.a]\nwarnings = |", "off default high all"),
        ("[lib.a]\nkind = |", "static shared"),
        ("[bin.a]\nsubsystem = |", "console windows"),
        (
            "[dependency.d]\nkind = |",
            "header-only sources cmake prebuilt system",
        ),
        ("[workspace]\nc = |", "89 99 11 17 23"),
        ("[workspace]\ncxx = \"|\"", "11 14 17 20 23"),
        ("[workspace]\nwarnings_as_errors = |", "true false"),
        ("[profile.p]\ndebug_info = |", "true false"),
        ("[profile.p]\nasserts = |", "true false"),
        ("[profile.p]\nlto = tr|", "true false"),
        ("[dependency.d]\nsystem_headers = |", "true false"),
        ("[option.o]\ntype = |", "bool enum string int"),
        ("[option.o]\ntype = \"bool\"\ndefault = |", "true false"),
        (
            "[option.o]\ntype = \"enum\"\nvalues = [\"a\", \"b\"]\ndefault.arm64 = |",
            "a b",
        ),
        ("[option.o]\ntype = \"int\"\ndefault = |", ""),
        ("[option.o]\ndefault = |", ""),
        ("[lib.a]\nsystem = [|]", logical),
        ("[lib.a]\nsystem.public = [\"|\"]", logical),
        ("[profile.p]\nremove.system = [|", logical),
        ("[lib.a]\nremove.system.linux = [|", logical),
        // A name in `system.<condition>` is a library of that system.
        ("[lib.a]\nsystem.windows = [|", ""),
        // Nothing is free text, or what forge would refuse here.
        ("[lib.a]\noutput = |", ""),
        ("[lib.a]\nsources = [|", ""),
        ("[lib.a]\nlto = |", ""),
        ("[lib.a]\nopt = [|", ""),
        ("[lib.a]\nwarnings_as_errors = \"|\"", ""),
        ("[lib.a]\nsystem = \"|\"", ""),
        ("[lib.a]\nkind.windows = |", ""),
        ("[lib.a]\nnope = |", ""),
        ("[lib.a]\nrequires = |", ""),
        ("[feature.f]\nwhen = |", ""),
        ("opt = |", ""),
        ("[option.o]\n[feature.o]\ndeps = [|", ""),
    ]);
}

#[test]
fn what_a_value_inserts() {
    chosen(&[
        ("[lib.a]\nopt = |", "max", "[lib.a]\nopt = \"max\"|"),
        ("[lib.a]\nopt = ma|", "max", "[lib.a]\nopt = \"max\"|"),
        ("[lib.a]\nopt = \"ma|\"", "max", "[lib.a]\nopt = \"max|\""),
        ("[lib.a]\nopt = \"ma|", "max", "[lib.a]\nopt = \"max|"),
        (
            "[lib.a]\nopt = 'ma|d' # x",
            "max",
            "[lib.a]\nopt = 'max|' # x",
        ),
        ("[profile.p]\nlto = fa|", "true", "[profile.p]\nlto = true|"),
        ("[workspace]\nc = |", "17", "[workspace]\nc = \"17\"|"),
        (
            "[lib.a]\nsystem = [|]",
            "math",
            "[lib.a]\nsystem = [\"math\"|]",
        ),
        // A list without its brackets gets them.
        (
            "[lib.a]\nsystem = |",
            "math",
            "[lib.a]\nsystem = [\"math\"]|",
        ),
    ]);
}

#[test]
fn names_in_deps() {
    let all = "glm zlib engine net";
    check(&[
        (&after_declared("[bin.b]\ndeps = [|"), all),
        (&after_declared("[bin.b]\ndeps.public.linux = [\"|\"]"), all),
        (&after_declared("[bin.b]\nremove.deps = [|"), all),
        (&after_declared("[workspace]\ndeps = [|"), all),
        (&after_declared("[feature.f]\ndeps = [|"), all),
        (&after_declared("[feature.simd.sse]\ndeps = [|"), all),
        (&after_declared("[test.t]\ndeps = [|"), all),
        // Not the target itself.
        (&after_declared("[lib.new]\ndeps = [|"), all),
        ("[lib.a]\ndeps = [|\n[lib.b]\n", "b"),
        ("[dependency.d]\ndeps = [|\n[dependency.e]\n", "e"),
        // A scoped test has its library already.
        ("[lib.a]\n[lib.b]\n[lib.a.test.t]\ndeps = [|", "b"),
        // What is below counts too.
        (
            "[bin.b]\ndeps = [\n  |\n]\n[lib.a.test.t]\n[dependency.d.alias]\n",
            "a d",
        ),
        // A profile takes no `deps`.
        (&after_declared("[profile.p]\ndeps = [|"), ""),
    ]);
    chosen(&[
        (
            "[lib.a]\n[bin.b]\ndeps = [|]",
            "a",
            "[lib.a]\n[bin.b]\ndeps = [\"a\"|]",
        ),
        (
            "[lib.a]\n[bin.b]\ndeps = [\"x\",|",
            "a",
            "[lib.a]\n[bin.b]\ndeps = [\"x\",\"a\"|",
        ),
        (
            "[lib.a]\n[bin.b]\ndeps = |",
            "a",
            "[lib.a]\n[bin.b]\ndeps = [\"a\"]|",
        ),
    ]);
}

#[test]
fn what_is_in_the_list_is_not_offered_again() {
    let libs = |rest: &str| format!("[lib.a]\n[lib.b]\n[bin.c]\n{rest}");
    check(&[
        (&libs("deps = [\"a\", |]"), "b"),
        (&libs("deps = [\"a\", \"|\"]"), "b"),
        (&libs("deps = [|, \"a\"]"), "b"),
        (&libs("deps = ['a', |, \"b\"]"), ""),
        (&libs("deps.public = [\"a\", |]"), "b"),
        (&libs("remove.deps = [\"a\", |]"), "b"),
        // The entry at the cursor can still be completed.
        (&libs("deps = [\"a|\"]"), "a b"),
        (&libs("deps = [a|, \"b\"]"), "a"),
        (&libs("deps = [\"a\", \"a|\"]"), "b"),
        // A list that is not finished, also above another table.
        (&libs("deps = [\"a\", |"), "b"),
        (&libs("deps = [\"a\", \"|"), "b"),
        (&libs("deps = [\n  \"a\",\n  \"|"), "b"),
        (&libs("deps = [\"a\", \"|\n[lib.d]\n"), "b d"),
        (&libs("deps = [\"|, \"a\"]"), "b"),
        (&libs("deps = [\n  \"|,\n  \"a\",\n]\n"), "b"),
        // Comments are not in the list, and other keys have lists of their own.
        (&libs("deps = [\n  # \"a\",\n  |\n]\n"), "a b"),
        (&libs("deps = [\"a\"]\ndeps.public = [|]"), "a b"),
        (&libs("deps = [\"a\"]\ndeps.public = [|"), "a b"),
        (
            "[feature.f]\n[feature.g]\n[lib.a]\nfeatures = [\"f\", |]",
            "g",
        ),
        (
            "[lib.a]\nsystem = [\"dl\", \"math\", |]",
            "opengl threads sockets window",
        ),
        (
            "[profile.p]\nremove.system = [\"opengl\", \"|",
            "threads dl sockets math window",
        ),
    ]);
}

#[test]
fn names_in_features() {
    check(&[
        (&after_declared("[bin.b]\nfeatures = [|"), "simd extra"),
        (
            &after_declared("[workspace]\nfeatures.windows = [|"),
            "simd extra",
        ),
        (
            &after_declared("[dependency.d]\nfeatures = [\"|\"]"),
            "simd extra",
        ),
        (
            &after_declared("[test.t]\nremove.features = [|"),
            "simd extra",
        ),
        // An option alone is no feature, and forge takes none here.
        ("[option.o]\ntype = \"bool\"\n[lib.a]\nfeatures = [|", ""),
        (&after_declared("[feature.f]\nfeatures = [|"), ""),
    ]);
}

#[test]
fn inline_tables() {
    check(&[
        ("[feature.f]\nwhen = { |", "os compiler arch"),
        ("[feature.f]\nwhen = { os = \"linux\", | }", "compiler arch"),
        ("[feature.f]\nwhen = { |, arch = \"x86\" }", "os compiler"),
        (
            "[feature.f]\nwhen = { o|s = \"linux\" }",
            "os compiler arch",
        ),
        ("[feature.f]\nwhen = { os = |", "windows linux macos bsd"),
        (
            "[feature.f]\nwhen = { os = \"x\", compiler = \"|\" }",
            "msvc gcc clang apple_clang clang_cl gcc_like msvc_like",
        ),
        ("[feature.f]\nwhen = { arch = |}", "x86_64 x86 arm64 arm"),
        ("[feature.f]\nwhen = { os = [|", ""),
        ("[feature.f]\nwhen = { nope = |", ""),
        ("[lib.a]\nwhen = { |", ""),
        ("[dependency.d]\nalias = { |", "os compiler arch"),
        (
            "[dependency.d]\nalias = { arch.x86 = \"a\", |",
            "os compiler",
        ),
        (
            "[dependency.d]\nalias = { os = { |",
            "windows linux macos bsd",
        ),
        (
            "[dependency.d]\nalias = { compiler = { gcc = \"g\", |",
            "msvc clang apple_clang clang_cl",
        ),
        (
            "[dependency.d]\nalias = { arch.x8| }",
            "x86_64 x86 arm64 arm",
        ),
        (
            "[dependency.d]\nalias = { arch.x86 = \"a\", arch.| }",
            "x86_64 arm64 arm",
        ),
        ("[dependency.d]\nalias = { arch = { x86 = \"|\" } }", ""),
        ("[dependency.d]\nalias = { arch = |", ""),
        ("[dependency.d]\nexpose = { |", "target"),
        ("[dependency.d]\noptions = { |", ""),
        ("[dependency.d]\noptions.linux = { A = |", ""),
        ("[workspace]\nrequires = { |", "tool"),
        ("[lib.a]\ndefines = { |", ""),
    ]);
    chosen(&[
        (
            "[feature.f]\nwhen = { |}",
            "os",
            "[feature.f]\nwhen = { os = |}",
        ),
        (
            "[feature.f]\nwhen = { os = |}",
            "linux",
            "[feature.f]\nwhen = { os = \"linux\"|}",
        ),
    ]);
}

/// The same tables, written with a header of their own.
#[test]
fn inline_tables_as_tables() {
    check(&[
        ("[feature.f.when]\n|", "os compiler arch"),
        ("[feature.f.when]\nos = \"linux\"\n|", "compiler arch"),
        ("[feature.o.v.when]\nos = |", "windows linux macos bsd"),
        ("[dependency.d.alias]\n|", "os compiler arch"),
        ("[dependency.d.alias]\nos = { |", "windows linux macos bsd"),
        ("[dependency.d.alias.arch]\n|", "x86_64 x86 arm64 arm"),
        ("[dependency.d.alias]\narch.|", "x86_64 x86 arm64 arm"),
        ("[dependency.d.alias.arch]\nx86 = |", ""),
        ("[dependency.d.expose]\n|", "target"),
        ("[dependency.d.options]\n|", ""),
        ("[workspace.requires]\n|", "tool"),
    ]);
}

#[test]
fn replace_is_what_is_typed() {
    let marked = "[lib.a]\r\n# é😀\r\ndeps = [\"😀é|x\"]\r\n[lib.b]\r\n";
    let (_, found) = items(marked);
    assert_eq!(found.len(), 1, "{found:?}");
    let at = |character| Position { line: 2, character };
    assert_eq!(
        found[0].replace,
        Range {
            start: at(9),
            end: at(13)
        }
    );
    assert_eq!(found[0].kind, ItemKind::Name);
    assert_eq!(found[0].detail, "library");
    assert_eq!(
        choose(marked, "b"),
        "[lib.a]\r\n# é😀\r\ndeps = [\"b|\"]\r\n[lib.b]\r\n"
    );
    // A byte order mark is not replaced, unless the cursor is before it.
    let doc = Document::new("\u{feff}".to_owned());
    for character in [0, 1] {
        let at = Position { line: 0, character };
        for item in complete(&doc, at) {
            holds(at, &item);
        }
    }
}

/// LSP also ends a line at a `\r` alone, which a word here can have in it.
#[test]
fn what_follows_the_word_stays_and_fits() {
    let declared = |rest: &str| format!("[lib.engine]\n[lib.other]\n{rest}");
    // The rest of a header is not written twice.
    for (rest, label, expected) in [
        (
            "[lib.eng|ine.test.unit]",
            "engine.test.",
            "[lib.engine|.test.unit]",
        ),
        (
            "[li|b.engine.test.unit]",
            "lib.engine.test.",
            "[lib|.engine.test.unit]",
        ),
        ("[lib.eng|.unit]", "engine.test.", "[lib.engine.test|.unit]"),
    ] {
        assert_eq!(choose(&declared(rest), label), declared(expected), "{rest}");
    }
    let found = labels(&declared("[li|b.engine.test.unit]"));
    assert!(!found.contains(&"lib.other.test.".to_owned()), "{found:?}");

    // The rest of a key has to go with what is put before it.
    let found = labels("[lib.a]\ndefines.|public.windows = []");
    assert_eq!(found, ["public", "private"]);
    let found = labels("[lib.a]\n|defines.public = []");
    assert!(found.contains(&"flags".to_owned()), "{found:?}");
    assert!(!found.contains(&"sources".to_owned()), "{found:?}");
    assert!(!found.contains(&"remove.".to_owned()), "{found:?}");
    // One that fits nothing rules nothing out.
    let found = labels("[lib.a]\n|defines.windws = []");
    assert!(found.contains(&"sources".to_owned()), "{found:?}");
}

#[test]
fn a_quote_that_cannot_hold_the_value_is_not_opened() {
    let option = |values: &str, rest: &str| {
        format!("[option.o]\ntype = \"enum\"\nvalues = [{values}]\ndefault = {rest}")
    };
    assert!(labels(&option("\"can't\"", "ca|'")).is_empty());
    assert!(labels(&option("'a\"b'", "a|\"")).is_empty());
    let text = option("\"cant\"", "ca|'");
    assert_eq!(choose(&text, "cant"), option("\"cant\"", "'cant|'"));
}

#[test]
fn an_option_value_may_have_the_name_of_a_key() {
    let option = "[option.mode]\ntype = \"enum\"\nvalues = [\"when\"]\n";
    let found = labels(&format!("{option}[feature.mode.when]\n|"));
    assert!(found.contains(&"defines".to_owned()), "{found:?}");
    // Of a feature that is no option's it is the guard.
    assert_eq!(labels("[feature.f.when]\n|"), ["os", "compiler", "arch"]);
}

#[test]
fn a_word_over_two_lines_is_not_replaced() {
    check(&[("[\"a\rb|", ""), ("[\"a\r|b\"]", "")]);
}

/// The kind of each item and what it is called.
#[test]
fn kinds_and_details() {
    #[track_caller]
    fn check(marked: &str, label: &str, kind: ItemKind, detail: &str) {
        let items = items(marked).1;
        let item = (items.iter().find(|i| i.label == label))
            .unwrap_or_else(|| panic!("no {label:?} at {marked:?}"));
        assert_eq!((item.kind, item.detail.as_str()), (kind, detail), "{label}");
    }
    use ItemKind::{Key, Name, Suffix, Table, Value};
    check("[|", "lib.", Table, "A library, static or shared.");
    check("|", "[workspace]", Table, "Settings for the whole project.");
    check(
        "[lib.a]\n[lib.|",
        "a.test.",
        Table,
        "Test programs, built and run by forge test.",
    );
    check(
        "[lib.a]\n|",
        "kind",
        Key,
        "Whether the library is static or shared.",
    );
    check(
        "[dependency.d]\n|",
        "kind",
        Key,
        "How the dependency is built.",
    );
    check(
        "[lib.a]\n|",
        "remove.",
        Key,
        "Takes entries out of a list after everything is merged: remove.defines = [\"NOMINMAX\"] \
         drops what workspace or a profile added.",
    );
    check(
        "[lib.a]\ndefines.|",
        "public",
        Suffix,
        "Applies to this target and to everything that depends on it.",
    );
    check(
        "[lib.a]\nsources.|",
        "windows",
        Suffix,
        "Only in builds for Windows.",
    );
    check(
        "[lib.a]\nopt = |",
        "max",
        Value,
        "Optimizes the most: /O2 /Ob3 with MSVC, -O3 with gcc and clang.",
    );
    check(
        "[profile.p]\nlto = |",
        "false",
        Value,
        "No link-time optimization.",
    );
    check(
        "[feature.f]\nwhen = { |",
        "os",
        Key,
        "The operating system the build has to be for.",
    );
    check(
        "[feature.f]\nwhen = { os = |",
        "linux",
        Value,
        "Only in builds for Linux.",
    );
    check(
        "[dependency.d]\nalias = { compiler = { |",
        "gcc",
        Key,
        "Only with gcc.",
    );
    // Values that the manifest makes up.
    check(
        "[option.o]\ntype = \"bool\"\ndefault = |",
        "true",
        Value,
        "value",
    );
    check(
        "[dependency.d]\n[lib.a]\ndeps = [|",
        "d",
        Name,
        "dependency",
    );
    check("[feature.f]\n[lib.a]\nfeatures = [|", "f", Name, "feature");
}

/// Tables with enough in them that forge says nothing about them, and then some
/// that are not finished.
const MANIFEST: &str = r#"[workspace]
[option.simd]
type = "enum"
values = ["sse", "sse4.2"]
[option.werror]
type = "bool"
[feature.simd.sse]
[feature.extra]
[profile.release]
[dependency.glm]
kind = "header-only"
path = "glm"
[dependency.cloned]
kind = "sources"
git = "u"
rev = "1"
[dependency.found]
kind = "system"
find = "X"
[lib.engine]
sources = ["e.c"]
[lib.net]
sources = ["n.c"]
[bin.app]
sources = ["a.c"]
[lib.engine.test.unit]
sources = ["u.c"]
[test.scenes]
sources = ["s.c"]
"#;

/// Tables with one key written, which rules out some of the others.
const PARTLY: &[&str] = &[
    "[dependency.partly]\npath = \"p\"",
    "[dependency.partly]\ngit = \"u\"",
    "[dependency.partly]\nrev = \"1\"",
    "[dependency.partly]\nkind = \"sources\"",
    "[dependency.partly]\nkind = \"system\"",
    "[option.partly]\ntype = \"bool\"",
    "[option.partly]\ntype = \"enum\"",
    "[option.partly]\nvalues = [\"a\"]",
];

/// Tables with keys written that can still take a suffix.
const WRITTEN: &[&str] = &[
    "[lib.written]\nsources = [\"w.c\"]\ndefines = [\"A\"]\ndefines.public = [\"B\"]\n\
     opt = \"max\"\nremove.flags = []",
    "[dependency.written]\nkind = \"sources\"\npath = \"p\"\noptions = {}",
    "[option.written]\ntype = \"bool\"\ndefault = true",
];

/// A list that has an entry, the cursor, and that entry.
const LISTS: &[(&str, &str)] = &[
    ("deps = [\"engine\", |]", "engine"),
    ("deps.public = [\"glm\", \"|\"]", "glm"),
    ("features = [|, \"extra\"]", "extra"),
    ("system.public = [\"math\", |]", "math"),
];

/// Tables written for keys that take a table.
const INLINE: &[&str] = &[
    "[feature.extra.when]",
    "[feature.simd.sse.when]",
    "[dependency.glm.alias]",
    "[dependency.glm.alias.compiler]",
    "[dependency.glm.expose]",
    "[workspace.requires]",
];

/// What forge says about `text`, without the lines.
fn errors(text: &str) -> BTreeSet<String> {
    config::check(text, Path::new("project.toml"))
        .errors
        .iter()
        .map(|e| e.split().0)
        .collect()
}

/// A value for a key that has no fixed one, or what closes the table of one.
fn sample(key: &str) -> &'static str {
    let name = key.strip_prefix("remove.").unwrap_or(key);
    match name.split('.').next().unwrap_or(name) {
        "sources" | "include" => "[\"x\"]",
        "defines" => "[\"X\"]",
        "flags" | "link_flags" => "[\"-x\"]",
        "programs" | "labels" | "args" | "files" | "libs" | "system" => "[\"x\"]",
        "values" => "[\"a\"]",
        "requires" => "{ tool = \">=0.1\" }",
        "expose" => "{ target = \"x\" }",
        "options" => "{ A = true }",
        "when" => "{ os = \"linux\" }",
        "alias" => "{ os = { macos = \"osx\" } }",
        "tool" => "\">=0.1\"",
        "timeout" => "\"1s\"",
        "version" => "\"1\"",
        "rev" => "\"1\"",
        // In `alias` the axes take a table.
        "os" | "compiler" | "arch" => "{}",
        _ => "\"x\"",
    }
}

/// Puts items into the manifest and asks forge about each.
struct Accepts {
    /// The errors of the text without what is put in.
    before: BTreeSet<String>,
    /// Whether the table is empty, so that forge may miss another key in it.
    incomplete: bool,
    /// Whether to try the suffixes of the keys too.
    suffixes: bool,
    asked: usize,
    refused: Vec<String>,
}

impl Accepts {
    fn ask(&mut self, text: &str) {
        self.asked += 1;
        let text = text.replacen('|', "", 1);
        for error in errors(&text).difference(&self.before) {
            let missing = self.incomplete
                && [
                    "missing `",
                    "requires `rev`",
                    "needs exactly one",
                    "needs a non-empty",
                    "needs `find`",
                ]
                .iter()
                .any(|m| error.contains(m));
            if !missing {
                self.refused.push(format!("{error}\n{text}"));
            }
        }
    }

    /// The values that fit after `key` and its `=`, each put in.
    fn values(&mut self, marked: &str, key: &str) {
        let (doc, found) = items(marked);
        let text = marked.replacen('|', "", 1);
        if key == "when" || key == "alias" || key == "requires" || key == "expose" {
            self.inline(&marked.replacen('|', "{ |}", 1), 0);
        }
        if found.is_empty() {
            self.ask(&marked.replacen('|', sample(key), 1));
        }
        for item in &found {
            self.ask(&put(&doc, &text, item));
        }
    }

    /// Each key of the inline table at the cursor, and its values.
    fn inline(&mut self, marked: &str, depth: usize) {
        let (doc, found) = items(marked);
        let text = marked.replacen('|', "", 1);
        for item in &found {
            let next = put(&doc, &text, item);
            let (doc, values) = items(&next);
            for value in &values {
                self.ask(&put(&doc, &next.replacen('|', "", 1), value));
            }
            if values.is_empty() && depth == 0 && marked.contains("alias") {
                self.inline(&next.replacen('|', "{ |}", 1), 1);
            }
            if values.is_empty() {
                self.ask(&next.replacen('|', sample(&item.label), 1));
            }
        }
    }

    /// Each key at the `|` of `marked`, with each value, and with each suffix.
    fn keys(&mut self, marked: &str, typed: &str) {
        let (doc, found) = items(marked);
        let text = marked.replacen('|', "", 1);
        for item in &found {
            let next = put(&doc, &text, item);
            let key = format!("{typed}{}", item.label);
            if item.insert.ends_with('.') {
                self.keys(&next, &key);
                continue;
            }
            assert!(item.insert.ends_with("= "), "{item:?} at {marked:?}");
            self.values(&next, &key);
            if !self.suffixes {
                continue;
            }
            // The suffixes of this key, after the last one.
            let dotted = marked.replacen('|', &format!("{}.|", item.label), 1);
            self.keys(&dotted, &format!("{key}."));
        }
    }
}

#[test]
fn forge_accepts_what_is_offered() {
    assert_eq!(errors(MANIFEST), BTreeSet::new());
    let mut accepts = Accepts {
        before: BTreeSet::new(),
        incomplete: false,
        suffixes: false,
        asked: 0,
        refused: Vec::new(),
    };
    // The suffixes are the same in every table of a kind: once is enough.
    let mut suffixed = Vec::new();
    let mut ask_table = |text: String, incomplete: bool| {
        let doc = Document::new(text[..text.find('|').expect("a cursor")].to_owned());
        let kind = TableKind::of(&doc.tables().last().expect("a table").path);
        accepts.suffixes = !incomplete && !suffixed.contains(&kind);
        suffixed.push(kind);
        accepts.before = errors(&text.replacen('|', "", 1));
        accepts.incomplete = incomplete;
        accepts.keys(&text, "");
    };

    // Below every header of the manifest.
    let lines: Vec<&str> = MANIFEST.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with('[') {
            let end = lines[i + 1..]
                .iter()
                .position(|l| l.starts_with('['))
                .map_or(lines.len(), |n| i + 1 + n);
            let above = lines[..end].join("\n");
            let below = lines[end..].join("\n");
            ask_table(format!("{above}\n|\n{below}\n"), false);
        }
    }
    for table in PARTLY {
        ask_table(format!("{MANIFEST}{table}\n|\n"), true);
    }
    for table in ["[dependency.new]", "[option.new]"] {
        ask_table(format!("{MANIFEST}{table}\n|\n"), true);
    }
    for table in WRITTEN {
        let text = format!("{MANIFEST}{table}\n|\n");
        let dotted = |label: &String| label != "remove." && label.ends_with('.');
        assert!(labels(&text).iter().any(dotted), "{table}");
        // Every suffix of these too, with what is written ruling some out.
        accepts.before = errors(&text.replacen('|', "", 1));
        accepts.incomplete = false;
        accepts.suffixes = true;
        accepts.keys(&text, "");
    }
    for (list, listed) in LISTS {
        let text = format!("{MANIFEST}[lib.listed]\nsources = [\"l.c\"]\n{list}\n");
        let (doc, found) = items(&text);
        assert!(!found.is_empty(), "{list}");
        accepts.before = BTreeSet::new();
        accepts.incomplete = false;
        for item in &found {
            assert_ne!(item.label, *listed, "{list}");
            accepts.ask(&put(&doc, &text.replacen('|', "", 1), item));
        }
    }
    for table in INLINE {
        accepts.before = errors(&format!("{MANIFEST}{table}\n"));
        accepts.incomplete = false;
        accepts.inline(&format!("{MANIFEST}{table}\n|"), 1);
    }

    // Every header, with what a table of its kind needs.
    accepts.incomplete = false;
    accepts.before = errors(MANIFEST);
    accepts.headers(&format!("{MANIFEST}[|"), 0);
    accepts.headers(&format!("|\n{MANIFEST}"), 0);

    assert!(accepts.asked > 1000, "{}", accepts.asked);
    accepts.refused.truncate(20);
    assert!(
        accepts.refused.is_empty(),
        "\n{}",
        accepts.refused.join("\n")
    );
}

impl Accepts {
    fn headers(&mut self, marked: &str, depth: usize) {
        let (doc, found) = items(marked);
        let text = marked.replacen('|', "", 1);
        for item in &found {
            let next = put(&doc, &text, item);
            if item.insert.ends_with('.') {
                assert!(depth < 4, "{next}");
                self.headers(&next, depth + 1);
                // A name of one's own, unless only the offered ones are right.
                if labels(&next).iter().all(|label| label.ends_with('.')) {
                    self.header(&next.replacen('|', "own|", 1));
                }
            } else {
                self.header(&next);
            }
        }
    }

    /// Closes the header at the cursor and gives the table what it needs.
    fn header(&mut self, marked: &str) {
        let cursor = marked.find('|').expect("a cursor");
        let text = marked.replacen('|', "", 1);
        let start = text[..cursor].rfind('\n').map_or(0, |n| n + 1);
        let close = if text[start..cursor].ends_with(']') {
            ""
        } else {
            "]"
        };
        let header = format!("{}{close}", &text[start..cursor]);
        let kind = header[1..].split(['.', ']']).next().unwrap_or_default();
        let body = match kind {
            "lib" | "bin" | "test" => "sources = [\"own.c\"]",
            "dependency" => "kind = \"header-only\"\npath = \"own\"",
            "option" => "type = \"bool\"",
            _ => "",
        };
        // Its own name may be taken by another section.
        let header = header.replace(".own]", &format!(".own_{kind}]"));
        let below = &text[cursor..];
        self.ask(&format!("{}{header}\n{body}\n{below}", &text[..start]));
    }
}
