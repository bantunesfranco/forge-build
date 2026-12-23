//! Which test programs `forge test` runs (design, "Selection"): words that
//! name tables, labels, libraries, programs or paths, then the `-l` and
//! `--skip` filters. Pure: it reads the configured test tables and builds
//! nothing.

use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

use crate::configure::model::{TestProgram, TestUnit};

/// A program picked by the selection.
#[derive(Debug, Clone, Copy)]
pub struct Selected<'a> {
    /// The program's name (`scenes`, `engine/unit/pool`).
    pub name: &'a str,
    pub table: &'a TestUnit,
    pub program: &'a TestProgram,
}

impl Selected<'_> {
    /// The files the program is built from, relative to the manifest
    /// directory: its own file (if the table lists `programs`), then the
    /// table's shared sources.
    pub fn files(&self) -> Vec<&Path> {
        self.program
            .entry
            .iter()
            .chain(&self.table.unit.sources)
            .map(PathBuf::as_path)
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    #[error(
        "`{0}`: `:` is reserved in a test word (a `library:label` shorthand may come later); \
         name a table, label, library or program, and filter with `-l LABEL`"
    )]
    Reserved(String),
    #[error("no test matches `{word}`\n{known}")]
    NoMatch { word: String, known: String },
    #[error("`--skip {word}` matches no test\n{known}")]
    SkipNoMatch { word: String, known: String },
    #[error("unknown label `{label}`; {known}")]
    UnknownLabel { label: String, known: String },
    #[error("{0}")]
    Empty(String),
}

type Key = (usize, usize);

/// The programs the command line selects, in manifest order (tables as
/// written, programs in file order), each once.
///
/// `root` is the manifest directory (absolute); path words are resolved
/// against it, not against the working directory.
pub fn select<'a>(
    tests: &'a [TestUnit],
    root: &Path,
    words: &[String],
    labels: &[String],
    skip: &[String],
) -> Result<Vec<Selected<'a>>, SelectError> {
    let mut picked: BTreeSet<Key> = if words.is_empty() {
        all(tests)
    } else {
        let mut picked = BTreeSet::new();
        for word in words {
            let found = resolve(tests, root, word).map_err(|e| match e {
                Miss::Reserved => SelectError::Reserved(word.clone()),
                Miss::Nothing => SelectError::NoMatch {
                    word: word.clone(),
                    known: known(tests),
                },
            })?;
            picked.extend(found);
        }
        picked
    };

    for label in labels {
        if !tests.iter().any(|t| t.labels.contains(label)) {
            return Err(SelectError::UnknownLabel {
                label: label.clone(),
                known: known_labels(tests),
            });
        }
    }
    if !labels.is_empty() {
        picked.retain(|&(t, _)| labels.iter().any(|l| tests[t].labels.contains(l)));
    }

    for word in skip {
        let found = resolve(tests, root, word).map_err(|e| match e {
            Miss::Reserved => SelectError::Reserved(word.clone()),
            Miss::Nothing => SelectError::SkipNoMatch {
                word: word.clone(),
                known: known(tests),
            },
        })?;
        for key in found {
            picked.remove(&key);
        }
    }

    if picked.is_empty() {
        return Err(SelectError::Empty(empty_reason(tests, words, labels, skip)));
    }
    Ok(picked
        .into_iter()
        .map(|(t, p)| Selected {
            name: &tests[t].programs[p].name,
            table: &tests[t],
            program: &tests[t].programs[p],
        })
        .collect())
}

/// One line per program for `forge test --list`: the name, then the table, the
/// library of a scoped test, the labels (when there are any) and the files.
pub fn format_list(selected: &[Selected]) -> String {
    let mut out = String::new();
    for s in selected {
        out.push_str(s.name);
        out.push_str(&format!("  table={}", s.table.name));
        if let Some(lib) = &s.table.lib {
            out.push_str(&format!("  lib={lib}"));
        }
        if !s.table.labels.is_empty() {
            out.push_str(&format!("  labels={}", s.table.labels.join(",")));
        }
        let files: Vec<String> = s
            .files()
            .iter()
            .map(|f| f.to_string_lossy().replace('\\', "/"))
            .collect();
        out.push_str(&format!("  files={}\n", files.join(",")));
    }
    out
}

enum Miss {
    Reserved,
    Nothing,
}

fn all(tests: &[TestUnit]) -> BTreeSet<Key> {
    (0..tests.len())
        .flat_map(|t| (0..tests[t].programs.len()).map(move |p| (t, p)))
        .collect()
}

/// What one word selects (rules 1 to 3); nothing is `Miss::Nothing`.
fn resolve(tests: &[TestUnit], root: &Path, word: &str) -> Result<BTreeSet<Key>, Miss> {
    let found = if is_path(word) {
        by_path(tests, root, word)
    } else {
        if word.contains(':') {
            return Err(Miss::Reserved);
        }
        let named = by_manifest_name(tests, word);
        if !named.is_empty() {
            named
        } else {
            let programs = by_program_name(tests, word);
            if programs.is_empty() {
                by_path(tests, root, word)
            } else {
                programs
            }
        }
    };
    if found.is_empty() {
        Err(Miss::Nothing)
    } else {
        Ok(found)
    }
}

/// Step 1: `./x`, `../x` and absolute paths.
fn is_path(word: &str) -> bool {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let starts = |prefix: &str| {
        word.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(separators))
    };
    word.starts_with(separators) || starts(".") || starts("..") || Path::new(word).is_absolute()
}

/// Step 2: table names, labels and library names, all at once.
fn by_manifest_name(tests: &[TestUnit], word: &str) -> BTreeSet<Key> {
    let mut found = BTreeSet::new();
    for (t, table) in tests.iter().enumerate() {
        let hit = table.name == word
            || table.labels.iter().any(|l| l == word)
            || table.lib.as_deref() == Some(word);
        if hit {
            found.extend((0..table.programs.len()).map(|p| (t, p)));
        }
    }
    found
}

/// Step 3, first part: a program's full name.
fn by_program_name(tests: &[TestUnit], word: &str) -> BTreeSet<Key> {
    let mut found = BTreeSet::new();
    for (t, table) in tests.iter().enumerate() {
        for (p, program) in table.programs.iter().enumerate() {
            if program.name == word {
                found.insert((t, p));
            }
        }
    }
    found
}

/// Programs with a file at or under the path (relative to `root` unless
/// absolute). Compared lexically, without looking at the file system.
fn by_path(tests: &[TestUnit], root: &Path, word: &str) -> BTreeSet<Key> {
    let wanted = normalize(&root.join(word));
    let mut found = BTreeSet::new();
    for (t, table) in tests.iter().enumerate() {
        for (p, program) in table.programs.iter().enumerate() {
            let hit = program
                .entry
                .iter()
                .chain(&table.unit.sources)
                .any(|f| normalize(&root.join(f)).starts_with(&wanted));
            if hit {
                found.insert((t, p));
            }
        }
    }
    found
}

/// Drops `.` and resolves `..` against what precedes it. A `..` at an absolute
/// root stays at the root, and a relative path keeps the ones it cannot resolve.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::ParentDir) | None => out.push(".."),
                // The root, or a drive prefix: nothing above it.
                Some(_) => {}
            },
            other => out.push(other),
        }
    }
    out
}

fn join_or_none(items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<String> = items.into_iter().collect();
    if items.is_empty() {
        "(none)".to_string()
    } else {
        items.join(", ")
    }
}

fn label_set(tests: &[TestUnit]) -> BTreeSet<String> {
    tests.iter().flat_map(|t| t.labels.clone()).collect()
}

fn known_labels(tests: &[TestUnit]) -> String {
    format!("labels: {}", join_or_none(label_set(tests)))
}

/// The names a word could have meant, for the errors of a word that matched
/// nothing.
fn known(tests: &[TestUnit]) -> String {
    let libs: BTreeSet<String> = tests.iter().filter_map(|t| t.lib.clone()).collect();
    format!(
        "  tables: {}\n  labels: {}\n  libraries with tests: {}",
        join_or_none(tests.iter().map(|t| t.name.clone())),
        join_or_none(label_set(tests)),
        join_or_none(libs),
    )
}

fn empty_reason(
    tests: &[TestUnit],
    words: &[String],
    labels: &[String],
    skip: &[String],
) -> String {
    if tests.is_empty() {
        return "the manifest defines no tests".to_string();
    }
    let mut filters = Vec::new();
    if !words.is_empty() {
        filters.push(format!("words {}", quoted(words)));
    }
    if !labels.is_empty() {
        filters.push(format!("-l {}", labels.join(", ")));
    }
    if !skip.is_empty() {
        filters.push(format!("--skip {}", quoted(skip)));
    }
    format!("no test left to run after {}", filters.join(" and "))
}

fn quoted(words: &[String]) -> String {
    words
        .iter()
        .map(|w| format!("`{w}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configure::model::{Unit, UnitKind};

    fn table(
        name: &str,
        lib: Option<&str>,
        labels: &[&str],
        programs: &[(&str, Option<&str>)],
        sources: &[&str],
    ) -> TestUnit {
        TestUnit {
            name: name.to_string(),
            origin: String::new(),
            lib: lib.map(str::to_string),
            lib_unit: None,
            unit: Unit {
                name: name.to_string(),
                kind: UnitKind::Bin,
                private: Default::default(),
                public: Default::default(),
                deps: Vec::new(),
                base_dir: PathBuf::new(),
                sources: sources.iter().map(PathBuf::from).collect(),
                warnings: None,
                warnings_as_errors: false,
                opt: None,
                output: name.to_string(),
                subsystem: None,
                dep: None,
                merged: Default::default(),
            },
            labels: labels.iter().map(|s| s.to_string()).collect(),
            args: Vec::new(),
            timeout: None,
            programs: programs
                .iter()
                .map(|(n, e)| TestProgram {
                    name: n.to_string(),
                    entry: e.map(PathBuf::from),
                })
                .collect(),
        }
    }

    /// engine/unit (unit, fast): pool, vec; engine/solo (slow): one program;
    /// renderer/unit (unit): one program; scenes (slow): scenes/loader,
    /// scenes/draw; smoke (no labels); vector (label vector) next to a
    /// program of table `ops` named `vector`.
    fn tests() -> Vec<TestUnit> {
        vec![
            table(
                "engine/unit",
                Some("engine"),
                &["unit", "fast"],
                &[
                    ("engine/unit/pool", Some("engine/tests/pool.cpp")),
                    ("engine/unit/vec", Some("engine/tests/vec.cpp")),
                ],
                &["engine/tests/support/helper.cpp"],
            ),
            table(
                "engine/solo",
                Some("engine"),
                &["slow"],
                &[("engine/solo", None)],
                &["engine/tests/solo/solo.cpp"],
            ),
            table(
                "renderer/unit",
                Some("renderer"),
                &["unit"],
                &[("renderer/unit", None)],
                &["renderer/tests/r.cpp"],
            ),
            table(
                "scenes",
                None,
                &["slow"],
                &[
                    ("scenes/loader", Some("tests/scenes/loader.cpp")),
                    ("scenes/draw", Some("tests/scenes/draw.cpp")),
                ],
                &["tests/scenes/common.cpp"],
            ),
            table("smoke", None, &[], &[("smoke", None)], &["tests/smoke.cpp"]),
            table(
                "ops",
                None,
                &["vector"],
                &[("ops", None)],
                &["tests/ops.cpp"],
            ),
            table(
                "math",
                None,
                &[],
                &[("vector", None)],
                &["tests/vector.cpp"],
            ),
        ]
    }

    fn pick(words: &[&str], labels: &[&str], skip: &[&str]) -> Result<Vec<String>, SelectError> {
        let t = tests();
        let to = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let root = Path::new(if cfg!(windows) { "C:/proj" } else { "/proj" });
        select(&t, root, &to(words), &to(labels), &to(skip))
            .map(|s| s.iter().map(|s| s.name.to_string()).collect())
    }

    const ALL: [&str; 9] = [
        "engine/unit/pool",
        "engine/unit/vec",
        "engine/solo",
        "renderer/unit",
        "scenes/loader",
        "scenes/draw",
        "smoke",
        "ops",
        "vector",
    ];

    #[test]
    fn no_words_selects_everything_in_manifest_order() {
        assert_eq!(pick(&[], &[], &[]).unwrap(), ALL);
    }

    #[test]
    fn a_table_name_selects_its_programs() {
        assert_eq!(
            pick(&["engine/unit"], &[], &[]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec"]
        );
        assert_eq!(pick(&["smoke"], &[], &[]).unwrap(), ["smoke"]);
    }

    #[test]
    fn a_library_name_selects_every_test_scoped_under_it() {
        assert_eq!(
            pick(&["engine"], &[], &[]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec", "engine/solo"]
        );
    }

    #[test]
    fn a_label_selects_across_tables() {
        assert_eq!(
            pick(&["unit"], &[], &[]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec", "renderer/unit"]
        );
    }

    #[test]
    fn words_add_up_in_manifest_order_without_duplicates() {
        assert_eq!(
            pick(&["scenes", "engine/unit/vec", "engine"], &[], &[]).unwrap(),
            [
                "engine/unit/pool",
                "engine/unit/vec",
                "engine/solo",
                "scenes/loader",
                "scenes/draw"
            ]
        );
        assert_eq!(pick(&["smoke", "smoke"], &[], &[]).unwrap(), ["smoke"]);
    }

    #[test]
    fn a_program_name_is_found_when_no_manifest_name_matches() {
        assert_eq!(
            pick(&["engine/unit/pool"], &[], &[]).unwrap(),
            ["engine/unit/pool"]
        );
        assert_eq!(
            pick(&["scenes/loader"], &[], &[]).unwrap(),
            ["scenes/loader"]
        );
    }

    #[test]
    fn a_manifest_name_beats_a_program_name() {
        // `vector` is a label (table `ops`) and the program of table `math`
        assert_eq!(pick(&["vector"], &[], &[]).unwrap(), ["ops"]);
    }

    #[test]
    fn a_dot_path_selects_programs_with_a_file_under_it() {
        assert_eq!(
            pick(&["./engine"], &[], &[]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec", "engine/solo"]
        );
        // a program's own file
        assert_eq!(
            pick(&["./engine/tests/pool.cpp"], &[], &[]).unwrap(),
            ["engine/unit/pool"]
        );
        // a shared source belongs to every program of the table
        assert_eq!(
            pick(&["./tests/scenes/common.cpp"], &[], &[]).unwrap(),
            ["scenes/loader", "scenes/draw"]
        );
        // `..` and `.` are resolved; a trailing slash is fine
        assert_eq!(
            pick(&["./tests/../tests/scenes/"], &[], &[]).unwrap(),
            ["scenes/loader", "scenes/draw"]
        );
        // a directory prefix is not a component prefix
        assert!(pick(&["./engine/tests/po"], &[], &[]).is_err());
    }

    #[test]
    fn an_absolute_path_is_compared_with_the_manifest_directory() {
        let root = if cfg!(windows) { "C:/proj" } else { "/proj" };
        let word = format!("{root}/tests/smoke.cpp");
        assert_eq!(pick(&[&word], &[], &[]).unwrap(), ["smoke"]);
        let outside = if cfg!(windows) {
            "C:/other/x"
        } else {
            "/other/x"
        };
        assert!(pick(&[outside], &[], &[]).is_err());
    }

    #[test]
    fn dot_dot_above_an_absolute_root_stays_at_the_root() {
        let root = if cfg!(windows) { "C:/proj" } else { "/proj" };
        let word = format!("{root}/../../proj/tests/smoke.cpp");
        assert_eq!(pick(&[&word], &[], &[]).unwrap(), ["smoke"]);
        // `--skip` takes the same paths
        let got = pick(&[], &[], &[&word]).unwrap();
        assert!(!got.contains(&"smoke".to_string()), "{got:?}");
        assert_eq!(got.len(), ALL.len() - 1);
        // a relative path resolves what it can and keeps the leading `..`
        assert_eq!(
            normalize(Path::new("a/../../b/./c")),
            Path::new("..").join("b").join("c")
        );
        assert_eq!(
            normalize(Path::new("../../a")),
            Path::new("..").join("..").join("a")
        );
        let abs = Path::new(root).join("..").join("..").join("x");
        let flat = normalize(&abs);
        assert!(flat.is_absolute() && flat.ends_with("x"));
        assert!(!flat.components().any(|c| c == Component::ParentDir));
    }

    #[test]
    fn a_dot_path_beats_names() {
        // `./smoke` is a path, never the table `smoke`
        assert!(matches!(
            pick(&["./smoke"], &[], &[]),
            Err(SelectError::NoMatch { .. })
        ));
    }

    #[test]
    fn a_relative_path_is_tried_last() {
        assert_eq!(pick(&["tests/smoke.cpp"], &[], &[]).unwrap(), ["smoke"]);
        assert_eq!(
            pick(&["tests/scenes"], &[], &[]).unwrap(),
            ["scenes/loader", "scenes/draw"]
        );
        // a program name is tried before the path: `vector` is also the
        // stem of tests/vector.cpp
        assert_eq!(pick(&["tests/vector.cpp"], &[], &[]).unwrap(), ["vector"]);
    }

    #[test]
    fn a_colon_is_reserved_unless_the_word_is_a_path() {
        let e = pick(&["engine:unit"], &[], &[]).unwrap_err();
        assert_eq!(e, SelectError::Reserved("engine:unit".into()));
        assert!(e.to_string().contains("`:` is reserved"), "{e}");
        assert!(matches!(
            pick(&[], &[], &["a:b"]),
            Err(SelectError::Reserved(_))
        ));
        // in a path word it is just a character
        assert!(matches!(
            pick(&["./a:b"], &[], &[]),
            Err(SelectError::NoMatch { .. })
        ));
    }

    #[test]
    fn an_unknown_word_lists_what_exists() {
        let e = pick(&["scens"], &[], &[]).unwrap_err().to_string();
        assert!(e.starts_with("no test matches `scens`"), "{e}");
        assert!(e.contains("tables: engine/unit, engine/solo"), "{e}");
        assert!(e.contains("labels: fast, slow, unit, vector"), "{e}");
        assert!(e.contains("libraries with tests: engine, renderer"), "{e}");
    }

    #[test]
    fn a_label_filter_keeps_programs_with_any_of_the_labels() {
        assert_eq!(
            pick(&["engine"], &["unit"], &[]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec"]
        );
        assert_eq!(
            pick(&["engine"], &["unit", "slow"], &[]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec", "engine/solo"]
        );
        // without words the filter applies to everything
        assert_eq!(
            pick(&[], &["slow"], &[]).unwrap(),
            ["engine/solo", "scenes/loader", "scenes/draw"]
        );
        assert_eq!(pick(&[], &["fast"], &[]).unwrap().len(), 2);
    }

    #[test]
    fn an_unknown_label_is_an_error() {
        let e = pick(&[], &["nope"], &[]).unwrap_err().to_string();
        assert!(e.starts_with("unknown label `nope`"), "{e}");
        assert!(e.contains("labels: fast, slow, unit, vector"), "{e}");
    }

    #[test]
    fn skip_removes_by_label_name_program_and_path() {
        let got = pick(&[], &[], &["slow"]).unwrap();
        assert_eq!(
            got,
            [
                "engine/unit/pool",
                "engine/unit/vec",
                "renderer/unit",
                "smoke",
                "ops",
                "vector"
            ]
        );
        assert_eq!(
            pick(&["engine"], &[], &["engine/unit/pool"]).unwrap(),
            ["engine/unit/vec", "engine/solo"]
        );
        assert_eq!(
            pick(&["engine"], &[], &["engine/solo"]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec"]
        );
        assert_eq!(
            pick(&["scenes", "smoke"], &[], &["./tests/scenes"]).unwrap(),
            ["smoke"]
        );
        // a library removes all its tests
        assert_eq!(
            pick(&["unit"], &[], &["engine"]).unwrap(),
            ["renderer/unit"]
        );
    }

    #[test]
    fn skip_applies_after_the_label_filter() {
        assert_eq!(
            pick(&[], &["unit"], &["renderer"]).unwrap(),
            ["engine/unit/pool", "engine/unit/vec"]
        );
    }

    #[test]
    fn a_skip_word_that_matches_nothing_is_an_error() {
        let e = pick(&[], &[], &["slwo"]).unwrap_err();
        assert!(matches!(e, SelectError::SkipNoMatch { .. }));
        let e = e.to_string();
        assert!(e.starts_with("`--skip slwo` matches no test"), "{e}");
        assert!(e.contains("labels:"), "{e}");
        // also when the selection would not have contained it anyway
        assert!(pick(&["smoke"], &[], &["./nowhere"]).is_err());
    }

    #[test]
    fn an_empty_result_is_an_error() {
        let e = pick(&["smoke"], &["slow"], &[]).unwrap_err();
        assert!(matches!(e, SelectError::Empty(_)), "{e}");
        assert!(e.to_string().contains("no test left to run"), "{e}");
        assert!(e.to_string().contains("-l slow"), "{e}");
        let e = pick(&["smoke"], &[], &["smoke"]).unwrap_err();
        assert!(e.to_string().contains("--skip `smoke`"), "{e}");
        assert!(matches!(
            select(&[], Path::new("/p"), &[], &[], &[]),
            Err(SelectError::Empty(m)) if m == "the manifest defines no tests"
        ));
    }

    #[test]
    fn the_list_has_one_line_per_program() {
        let t = tests();
        let root = Path::new(if cfg!(windows) { "C:/proj" } else { "/proj" });
        let s = select(&t, root, &["engine/unit".into(), "smoke".into()], &[], &[]).unwrap();
        assert_eq!(
            format_list(&s),
            concat!(
                "engine/unit/pool  table=engine/unit  lib=engine  labels=unit,fast  files=engine/tests/pool.cpp,engine/tests/support/helper.cpp\n",
                "engine/unit/vec  table=engine/unit  lib=engine  labels=unit,fast  files=engine/tests/vec.cpp,engine/tests/support/helper.cpp\n",
                "smoke  table=smoke  files=tests/smoke.cpp\n",
            )
        );
    }
}
