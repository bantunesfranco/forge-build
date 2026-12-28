pub mod flat;
pub mod key;
pub mod schema;
pub mod types;
pub mod vocab;

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use flat::Locations;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid {}:\n{source}", path.display())]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("{}{}{message}", prefix(.at), label(.field))]
    Invalid {
        /// The table (`lib.engine`) or option (`--target`) the message is about.
        field: String,
        /// The table and key of the manifest that `field` and the message are
        /// about, when that is not just the table `field` (see [`ConfigError::at_key`]).
        place: Option<Box<Place>>,
        message: String,
        /// Where in the manifest the place is; filled in by [`Locations::locate`].
        at: Option<Location>,
    },
    #[error("could not find project.toml in {} or any parent directory", start.display())]
    NotFound { start: PathBuf },
    /// Ctrl-C stopped the dependency steps.
    #[error("{}", crate::build::interrupted_line(0, 0))]
    Interrupted,
    /// Every mistake of a manifest that has more than one.
    #[error("{}", lines(.0))]
    Several(Vec<ConfigError>),
}

fn lines(errors: &[ConfigError]) -> String {
    let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// The value of a check, or `None` with its error added to `errors`.
pub(crate) fn keep<T>(errors: &mut Vec<ConfigError>, check: Result<T, ConfigError>) -> Option<T> {
    check.map_err(|error| errors.push(error)).ok()
}

/// A table of the manifest, or one of its keys as written (`defines.public.windows`).
/// The table is `""` for a key above the first header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub table: String,
    pub key: Option<String>,
}

/// A line of a manifest file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub line: usize,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.path.display(), self.line)
    }
}

fn prefix(at: &Option<Location>) -> String {
    at.as_ref().map_or_else(String::new, |l| format!("{l}: "))
}

fn label(field: &str) -> String {
    if field.is_empty() {
        String::new()
    } else {
        format!("{field}: ")
    }
}

impl ConfigError {
    /// A message about `field`: a table of the manifest such as `lib.engine`
    /// (it then gets the line of its header), or something else, such as `--target`.
    pub fn invalid(field: impl Into<String>, message: impl Into<String>) -> Self {
        ConfigError::Invalid {
            field: field.into(),
            place: None,
            message: message.into(),
            at: None,
        }
    }

    /// A message labelled `field` that is about `table` (and its key `raw_key`, if
    /// given) rather than about the table named `field`. The table is `""` for a
    /// key above the first header.
    pub fn at(
        field: impl Into<String>,
        table: impl Into<String>,
        raw_key: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        ConfigError::Invalid {
            field: field.into(),
            place: Some(Box::new(Place {
                table: table.into(),
                key: raw_key.map(str::to_owned),
            })),
            message: message.into(),
            at: None,
        }
    }

    /// The errors in this one: itself, or the several it holds.
    pub fn each(&self) -> Vec<&ConfigError> {
        match self {
            ConfigError::Several(errors) => errors.iter().collect(),
            other => vec![other],
        }
    }

    /// The message without the `path:line: ` in front of it, and the place in
    /// the manifest it is about, if it is about one.
    pub fn split(&self) -> (String, Option<&Location>) {
        match self {
            ConfigError::Invalid {
                field, message, at, ..
            } => (format!("{}{message}", label(field)), at.as_ref()),
            other => (other.to_string(), None),
        }
    }

    /// Says that this error is about the key `raw_key` of `table`, unless it
    /// already says what it is about.
    pub fn in_key(self, table: &str, raw_key: &str) -> Self {
        match self {
            ConfigError::Invalid {
                field,
                place: None,
                message,
                at,
            } => ConfigError::Invalid {
                field,
                place: Some(Box::new(Place {
                    table: table.to_owned(),
                    key: Some(raw_key.to_owned()),
                })),
                message,
                at,
            },
            other => other,
        }
    }

    /// A message about the key `raw_key` of the table `table`, as the key is
    /// written in the manifest (`defines.public.windows`). It gets the line of
    /// the key, or of the table when the key is not found.
    pub fn at_key(
        table: impl Into<String>,
        raw_key: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let table = table.into();
        let raw_key = raw_key.into();
        ConfigError::at(table.clone(), table, Some(&raw_key), message)
    }
}

impl Locations {
    /// Adds the file and line to an error about a table or key of this manifest.
    pub fn locate(&self, error: ConfigError) -> ConfigError {
        match error {
            ConfigError::Invalid {
                field,
                place,
                message,
                at: None,
            } => {
                let line = match place.as_deref() {
                    Some(p) if p.table.is_empty() => p.key.as_deref().and_then(|k| self.key("", k)),
                    Some(p) => self.line(&p.table, p.key.as_deref()),
                    None => self.table(&field),
                };
                let at = line.map(|line| Location {
                    path: self.file().to_path_buf(),
                    line,
                });
                ConfigError::Invalid {
                    field,
                    place,
                    message,
                    at,
                }
            }
            other => other,
        }
    }
}

/// `path` as the user would type it: relative to the working directory when it
/// is inside it, else as given.
fn display_path(path: &Path) -> PathBuf {
    if path.is_absolute()
        && let Ok(cwd) = std::env::current_dir()
        && let Ok(rel) = path.strip_prefix(&cwd)
        && !rel.as_os_str().is_empty()
    {
        return rel.to_path_buf();
    }
    path.to_path_buf()
}

const MANIFEST_NAME: &str = "project.toml";

pub fn find_manifest(explicit: Option<&Path>) -> Result<PathBuf, ConfigError> {
    if let Some(p) = explicit {
        let path = if p.is_dir() {
            p.join(MANIFEST_NAME)
        } else {
            p.to_path_buf()
        };
        return if path.is_file() {
            Ok(path)
        } else {
            Err(ConfigError::Io {
                path,
                source: std::io::Error::new(std::io::ErrorKind::NotFound, "manifest not found"),
            })
        };
    }

    let cwd = std::env::current_dir().map_err(|source| ConfigError::Io {
        path: ".".into(),
        source,
    })?;
    find_from(&cwd).ok_or(ConfigError::NotFound { start: cwd })
}

/// Walks upward from `start`; the nearest manifest wins, and a `.git` directory ends the search.
fn find_from(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let candidate = dir.join(MANIFEST_NAME);
        if candidate.is_file() {
            return Some(candidate);
        }
        if dir.join(".git").exists() {
            break;
        }
    }
    None
}

/// Reads and validates a spec 0.3 manifest.
pub fn load(path: &Path) -> Result<schema::Manifest, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.into(),
        source,
    })?;
    let mut checked = check(&text, &display_path(path));
    match checked.errors.len() {
        0 => Ok(checked
            .manifest
            .expect("a text without errors was read into a manifest")),
        1 => Err(checked.errors.remove(0)),
        _ => Err(ConfigError::Several(checked.errors)),
    }
}

/// A manifest and everything that is wrong with it.
pub struct Checked {
    /// What could be read; `None` when the text is not valid TOML.
    pub manifest: Option<schema::Manifest>,
    /// Each with its line, in the order of the file.
    pub errors: Vec<ConfigError>,
}

/// Checks the manifest `text`, which messages say is in `file`, for everything
/// that is wrong on every platform.
pub fn check(text: &str, file: &Path) -> Checked {
    let (table, locations) = match flat::parse_all(text) {
        Ok(read) => read,
        Err(errors) => {
            let errors = errors.into_iter().map(|e| ConfigError::Invalid {
                field: String::new(),
                place: None,
                message: e.message,
                at: Some(Location {
                    path: file.to_path_buf(),
                    line: e.line,
                }),
            });
            return Checked {
                manifest: None,
                errors: in_file_order(errors.collect()),
            };
        }
    };
    let locations = locations.with_file(file.to_path_buf());
    let mut errors = Vec::new();
    let (mut manifest, unread) = schema::read_manifest(table, &mut errors);
    crate::configure::check_workspace(&manifest, &mut errors);
    crate::configure::validate::check_all(&manifest, &unread, &mut errors);
    let errors = errors.into_iter().map(|e| locations.locate(e)).collect();
    manifest.locations = locations;
    Checked {
        manifest: Some(manifest),
        errors: in_file_order(errors),
    }
}

/// The errors by line, each one once.
fn in_file_order(mut errors: Vec<ConfigError>) -> Vec<ConfigError> {
    errors.sort_by_key(|e| e.split().1.map(|at| at.line));
    let mut seen = HashSet::new();
    errors.retain(|e| seen.insert(e.to_string()));
    errors
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Warning,
    Info,
}

/// Non-fatal messages collected while configuring; printed as `warning: ...`
/// and `info: ...`.
#[derive(Debug, Default)]
pub struct Diagnostics {
    pub items: Vec<(Level, String)>,
    /// For items about a table or key of the manifest: the item's index, the
    /// table and the key. `located` turns them into `path:line:` prefixes.
    at: Vec<(usize, String, Option<String>)>,
}

impl Diagnostics {
    pub fn warn(&mut self, message: impl Into<String>) {
        self.items.push((Level::Warning, message.into()));
    }

    /// A warning about `table` (`dependency.glm`), or about its key `raw_key`
    /// as written in the manifest. The text reads `table: message`.
    pub fn warn_at(&mut self, table: &str, raw_key: Option<&str>, message: impl fmt::Display) {
        self.warn_in(table, raw_key, format!("{table}: {message}"));
    }

    /// A warning with the whole `text` that is about `table`, or its key `raw_key`.
    pub fn warn_in(&mut self, table: &str, raw_key: Option<&str>, text: impl Into<String>) {
        self.at.push((
            self.items.len(),
            table.to_owned(),
            raw_key.map(str::to_owned),
        ));
        self.warn(text);
    }

    /// The items, each with the line of the table or key it is about, where
    /// that is in `locations`.
    pub fn with_lines(&self, locations: &Locations) -> Vec<(Level, &str, Option<usize>)> {
        let mut items: Vec<_> = self
            .items
            .iter()
            .map(|(level, text)| (*level, text.as_str(), None))
            .collect();
        for (index, table, key) in &self.at {
            if let Some(item) = items.get_mut(*index) {
                item.2 = locations.line(table, key.as_deref());
            }
        }
        items
    }

    /// The items with `path:line: ` in front of those whose table or key is in `locations`.
    pub fn located(&self, locations: &Locations) -> Vec<(Level, String)> {
        let file = locations.file().display();
        self.with_lines(locations)
            .into_iter()
            .map(|(level, text, line)| match line {
                Some(line) => (level, format!("{file}:{line}: {text}")),
                None => (level, text.to_owned()),
            })
            .collect()
    }

    pub fn info(&mut self, message: impl Into<String>) {
        self.items.push((Level::Info, message.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_reports_path_and_line_for_syntax_errors() {
        let (_t, r) = tree();
        std::fs::write(r.join("project.toml"), "[workspace]\nname = \n").unwrap();
        let e = load(&r.join("project.toml")).unwrap_err().to_string();
        assert!(e.contains("project.toml:2"), "{e}");
    }

    #[test]
    fn load_parses_a_valid_file() {
        let (_t, r) = tree();
        std::fs::write(
            r.join("project.toml"),
            "[workspace]\nname = \"a\"\nversion = \"1\"\n[bin.a]\nsources = [\"a.c\"]\n",
        )
        .unwrap();
        let m = load(&r.join("project.toml")).unwrap();
        assert_eq!(m.workspace.name, "a");
        assert!(m.targets.contains_key("a"));
    }

    #[test]
    fn diagnostics_collect_in_order() {
        let mut d = Diagnostics::default();
        d.warn("w");
        d.info("i");
        assert_eq!(
            d.items,
            [
                (Level::Warning, "w".to_string()),
                (Level::Info, "i".to_string())
            ]
        );
    }

    fn locations(src: &str) -> Locations {
        flat::parse_located(src)
            .unwrap()
            .1
            .with_file(PathBuf::from("project.toml"))
    }

    #[test]
    fn locate_prefers_the_key_then_the_table() {
        let l = locations("[lib.a]\nsources = []\n");
        let key = l.locate(ConfigError::at_key("lib.a", "sources", "bad"));
        assert_eq!(key.to_string(), "project.toml:2: lib.a: bad");
        let missing = l.locate(ConfigError::at_key("lib.a", "nope", "bad"));
        assert_eq!(missing.to_string(), "project.toml:1: lib.a: bad");
        let table = l.locate(ConfigError::invalid("lib.a", "bad"));
        assert_eq!(table.to_string(), "project.toml:1: lib.a: bad");
    }

    #[test]
    fn locate_leaves_other_fields_alone() {
        let l = locations("[lib.a]\n");
        let e = l.locate(ConfigError::invalid("--target", "bad"));
        assert_eq!(e.to_string(), "--target: bad");
        let implicit = l.locate(ConfigError::invalid("profile.release (built-in)", "bad"));
        assert_eq!(implicit.to_string(), "profile.release (built-in): bad");
    }

    #[test]
    fn locate_finds_keys_above_the_first_header() {
        let l = locations("name = 1\n[lib.a]\n");
        let e = l.locate(ConfigError::at("manifest", "", Some("name"), "stray"));
        assert_eq!(e.to_string(), "project.toml:1: manifest: stray");
    }

    #[test]
    fn located_diagnostics_get_a_prefix_only_where_known() {
        let l = locations("[dependency.d]\npath = \"x\"\nlibs = []\n");
        let mut d = Diagnostics::default();
        d.warn_at("dependency.d", Some("libs"), "no effect");
        d.warn_at("dependency.other", None, "unknown table");
        d.warn("plain");
        let texts: Vec<String> = d.located(&l).into_iter().map(|(_, t)| t).collect();
        assert_eq!(
            texts,
            [
                "project.toml:3: dependency.d: no effect",
                "dependency.other: unknown table",
                "plain"
            ]
        );
        // The stored items stay as they were.
        assert_eq!(d.items[0].1, "dependency.d: no effect");
    }

    #[test]
    fn display_path_is_relative_inside_the_working_directory() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            display_path(&cwd.join("sub").join("project.toml")),
            Path::new("sub").join("project.toml")
        );
        assert_eq!(
            display_path(Path::new("rel/project.toml")),
            Path::new("rel/project.toml")
        );
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("project.toml");
        assert_eq!(display_path(&file), file);
    }

    /// The line and message of every error of `check`.
    fn errors(src: &str) -> Vec<(usize, String)> {
        check(src, Path::new("project.toml"))
            .errors
            .iter()
            .map(|e| {
                let (message, at) = e.split();
                (at.map_or(0, |at| at.line), message)
            })
            .collect()
    }

    fn assert_errors(src: &str, expected: &[(usize, &str)]) {
        let found = errors(src);
        let found: Vec<(usize, &str)> = found.iter().map(|(l, m)| (*l, m.as_str())).collect();
        assert_eq!(found, expected, "{src}");
    }

    #[test]
    fn two_mistakes_in_one_table_are_both_reported() {
        assert_errors(
            "[lib.a]\nsources = [\"a.c\"]\ndefnes = []\nopt = \"fast\"\n",
            &[
                (3, "lib.a: unknown key `defnes`"),
                (
                    4,
                    "lib.a: `opt`: invalid opt `fast`; expected one of: none, size, speed, max",
                ),
            ],
        );
    }

    /// The checks run in another order than the tables are written in here.
    #[test]
    fn mistakes_in_several_tables_come_in_file_order() {
        assert_errors(
            concat!(
                "[bin.a]\n",
                "deps = [\"zz\"]\n",
                "[lib.b]\n",
                "bogus = 1\n",
                "[option.o]\n",
                "type = \"float\"\n",
                "[workspace]\n",
                "c = \"18\"\n",
                "requires = { tool = \"9\" }\n",
            ),
            &[
                (
                    2,
                    "bin.a: unknown dependency `zz` (not a lib or dependency in this manifest)",
                ),
                (4, "lib.b: unknown key `bogus`"),
                (
                    6,
                    "option.o: unknown option type `float` (expected bool, enum, string or int)",
                ),
                (
                    8,
                    "workspace.c: `18` is not a valid standard (expected one of: 89, 99, 11, 17, 23)",
                ),
                (
                    9,
                    "workspace.requires.tool: `9` is not supported; use `>=<version>`, e.g. `>=0.1`",
                ),
            ],
        );
    }

    #[test]
    fn a_broken_library_still_counts_as_declared() {
        assert_errors(
            "[lib.engine]\nsources = [\"a.c\"]\nbogus = 1\n[bin.game]\ndeps = [\"engine\"]\n",
            &[(3, "lib.engine: unknown key `bogus`")],
        );
        // A name that is not a table at all.
        assert_errors(
            "[lib]\nengine = 1\n[bin.game]\ndeps = [\"engine\"]\n",
            &[(2, "lib.engine: expected a table")],
        );
    }

    #[test]
    fn a_dependency_without_kind_still_counts_as_declared() {
        assert_errors(
            "[dependency.d]\npath = \"d\"\n[bin.game]\ndeps = [\"d\"]\n",
            &[(
                1,
                "dependency.d: missing `kind` (one of: header-only, sources, cmake, prebuilt, system)",
            )],
        );
        // Its other keys are still checked.
        assert_errors(
            "[dependency.d]\nkind = \"vendored\"\npath = \"d\"\ndeps = [\"zz\"]\n",
            &[
                (
                    2,
                    "dependency.d: invalid dependency kind `vendored`; expected one of: header-only, sources, cmake, prebuilt, system",
                ),
                (
                    4,
                    "dependency.d: unknown dependency `zz` (not a lib or dependency in this manifest)",
                ),
            ],
        );
    }

    #[test]
    fn a_dependency_that_cannot_be_read_still_has_its_lookups_checked() {
        let src = "[dependency.d]\nkind = 3\npath = \"${bogus}\"\nfind = \"${nope}\"\n";
        let found = errors(src);
        let lines: Vec<usize> = found.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, [2, 3, 4], "{found:?}");
        assert!(found[1].1.contains("bogus"), "{found:?}");
        // As for one that can be read.
        let readable = errors("[dependency.d]\nkind = \"sources\"\npath = \"${bogus}\"\n");
        assert_eq!(readable, found[1..2]);
    }

    #[test]
    fn a_broken_test_of_a_library_still_counts_as_declared() {
        let found = errors("[lib.a.test]\nu = 1\n[bin.b]\ndeps = [\"a/u\"]\n");
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[1].1.contains("test"), "{found:?}");
        assert!(!found[1].1.contains("unknown dependency"), "{found:?}");
    }

    #[test]
    fn a_broken_feature_still_counts_as_declared() {
        assert_errors(
            "[feature.f]\nbogus = 1\n[bin.game]\nfeatures = [\"f\"]\n",
            &[(2, "feature.f: unknown key `bogus`")],
        );
        assert_errors(
            "[feature]\nf = 1\n[bin.game]\nfeatures = [\"f\"]\n",
            &[(2, "feature.f: expected a table")],
        );
    }

    #[test]
    fn a_broken_option_still_counts_as_declared() {
        // Neither its lookup nor its feature variants are called wrong.
        assert_errors(
            concat!(
                "[option.o]\n",
                "default = true\n",
                "[feature.o.true]\n",
                "defines = [\"A\"]\n",
                "[feature.o.other]\n",
                "bogus = 1\n",
                "[bin.game]\n",
                "defines = [\"B=${option.o}\"]\n",
                "features = [\"o\"]\n",
            ),
            &[
                (1, "option.o: missing `type` (bool, enum, string or int)"),
                (6, "feature.o.other: unknown key `bogus`"),
            ],
        );
    }

    #[test]
    fn tables_under_a_misspelled_header_count_as_declared() {
        assert_errors(
            concat!(
                "[libs.engine]\n",
                "sources = []\n",
                "[tool]\n",
                "[bin.game]\n",
                "deps = [\"engine\", \"tool\"]\n",
                "features = [\"engine\"]\n",
            ),
            &[
                (
                    1,
                    "manifest: unknown table `libs` (expected one of: workspace, option, feature, profile, dependency, lib, bin, test)",
                ),
                (
                    3,
                    "manifest: unknown table `tool` (expected one of: workspace, option, feature, profile, dependency, lib, bin, test)",
                ),
            ],
        );
    }

    #[test]
    fn opt_in_the_workspace_is_refused() {
        assert_errors(
            concat!(
                "[workspace]\n",
                "warnings = \"high\"\n",
                "opt = \"speed\"\n",
                "opt.windows = 3\n",
                "[profile.debug]\n",
                "opt = \"size\"\n",
                "[lib.a]\n",
                "sources = [\"a.c\"]\n",
                "opt.windows = \"max\"\n",
            ),
            &[
                (
                    3,
                    "workspace: `opt` has no effect here, because every profile sets its own; put it in `[profile.<name>]` or in a target",
                ),
                (
                    4,
                    "workspace: `opt.windows` has no effect here, because every profile sets its own; put it in `[profile.<name>]` or in a target",
                ),
            ],
        );
    }

    #[test]
    fn two_unknown_names_in_one_list_are_two_errors() {
        assert_errors(
            "[bin.a]\ndeps = [\"x\", \"y\", \"x\"]\n",
            &[
                (
                    2,
                    "bin.a: unknown dependency `x` (not a lib or dependency in this manifest)",
                ),
                (
                    2,
                    "bin.a: unknown dependency `y` (not a lib or dependency in this manifest)",
                ),
            ],
        );
    }

    #[test]
    fn a_wrong_type_is_not_also_a_missing_type() {
        assert_errors(
            "[option.o]\ntype = 3\n",
            &[(2, "option.o: `type` must be a string")],
        );
        assert_errors(
            "[option.o]\ntype = \"enum\"\nvalues = 1\n",
            &[(3, "option.o: `values` must be an array of strings")],
        );
        assert_errors(
            "[dependency.d]\nkind = 3\npath = \"d\"\n",
            &[(2, "dependency.d: `kind` must be a string")],
        );
        assert_errors(
            "[dependency.d]\nkind = \"sources\"\ngit = \"u\"\nrev = 3\n",
            &[(4, "dependency.d: `rev` must be a string")],
        );
        assert_errors(
            "[dependency.d]\nkind = \"sources\"\npath = 3\n",
            &[(3, "dependency.d: `path` must be a string")],
        );
        assert_errors(
            "[dependency.d]\nkind = \"system\"\nfind = 3\n",
            &[(3, "dependency.d: `find` must be a string")],
        );
    }

    /// The later checks do not see a value that the earlier ones refused.
    #[test]
    fn a_refused_value_is_reported_once() {
        assert_errors(
            "[dependency.d]\nkind = \"cmake\"\npath = \"d\"\noptions = \"x\"\n",
            &[(
                4,
                "dependency.d: `options` must be an inline table of cache variables",
            )],
        );
        assert_errors(
            "[test.t]\nlabels = \"x\"\nprograms = [1]\ntimeout = [\"1s\"]\n",
            &[
                (2, "test.t: `labels` must be an array of strings"),
                (3, "test.t: `programs` must be an array of strings"),
                (
                    4,
                    "test.t: `timeout`: must be a string such as \"30s\" or \"2m\"",
                ),
            ],
        );
        assert_errors(
            "[test.t]\nsources = [\"t.c\"]\n[bin.a]\ndeps = [\"t\"]\n",
            &[(
                4,
                "bin.a: `t` is a test, and nothing can depend on a test; list a library or dependency",
            )],
        );
        // A name that is both a bin and a dependency is one mistake.
        assert_errors(
            "[bin.a]\n[dependency.a]\nkind = \"header-only\"\npath = \"a\"\n[lib.l]\ndeps = [\"a\"]\n",
            &[(
                2,
                "dependency.a: `a` is declared more than once (also as `bin.a`)",
            )],
        );
    }

    #[test]
    fn each_bad_entry_of_a_table_is_reported() {
        assert_errors(
            concat!(
                "[workspace]\n",
                "name = 1\n",
                "requires = { cmake = \"3\", make = \"4\" }\n",
                "[dependency.d]\n",
                "kind = \"cmake\"\n",
                "path = \"d\"\n",
                "system_headers = 1\n",
                "alias = 2\n",
                "expose = { lib = \"x\" }\n",
                "[feature.f]\n",
                "when = { os = \"beos\", host = \"x\" }\n",
                "[lib.a]\n",
                "test.windows = []\n",
                "[lib.a.test.\"b:c\"]\n",
                "output = \"o\"\n",
                "[bin.b]\n",
                "test.windows = []\n",
            ),
            &[
                (2, "workspace: `name` must be a string"),
                (
                    3,
                    "workspace: unknown key `cmake` in `requires` (only `tool` is supported)",
                ),
                (
                    3,
                    "workspace: unknown key `make` in `requires` (only `tool` is supported)",
                ),
                (7, "dependency.d: `system_headers` must be true or false"),
                (
                    8,
                    "dependency.d: `alias` must be an inline table, e.g. { os = { macos = \"osx\" } }",
                ),
                (
                    9,
                    "dependency.d: unknown key `lib` in `expose` (only `target` is supported)",
                ),
                (
                    11,
                    "feature.f: unknown `when` axis `host` (expected os, compiler or arch)",
                ),
                (11, "feature.f: `when.os`: unknown os `beos`"),
                (
                    13,
                    "lib.a: `test.windows`: `test` is reserved in a lib table: it only holds test tables (`[lib.a.test.<name>]`); conditions go on the keys inside a test table, such as `timeout.windows`",
                ),
                (
                    14,
                    "lib.a.test.b:c: test name `b:c` cannot contain `:` (`:` is reserved for selecting tests)",
                ),
                (
                    15,
                    "lib.a.test.b:c: `output` is not allowed on a test table: its programs are named after the table and their files (`a/b:c`, or `a/b:c/<file name>` for `programs`)",
                ),
                (
                    17,
                    "bin.b: `test.windows`: a bin takes no tests: write a top-level `[test.<name>]` table (only `lib` tables take scoped tests)",
                ),
            ],
        );
    }

    #[test]
    fn all_syntax_errors_and_nothing_else() {
        assert_errors(
            concat!(
                "[lib.a]\n",
                "opt = speed\n",
                "bogus = 1\n",
                "x = 1\n",
                "x = 2\n",
                "defines }\n",
                "sources = [\"a.c\",,]\n",
            ),
            &[
                (2, "string values must be quoted, expected literal string"),
                (5, "duplicate key"),
                (6, "key with no value"),
                (7, "extra comma in array"),
            ],
        );
        // What follows an unclosed bracket is read as its content.
        assert_errors(
            "[lib.a]\nsources = [\"a.c\"\n[lib.b]\nbogus = 1\n",
            &[(3, "missing comma between array elements")],
        );
        assert_errors(
            "a = \"x\" b\nb = { c = 1\nd = 2\n",
            &[
                (1, "unexpected key or value"),
                (3, "missing comma between key-value pairs"),
            ],
        );
        assert_errors("[lib.a]\nx = [[[\n", &[(2, "unclosed array")]);
        assert_errors(
            "\"a.b\".c = 1\n\"d.e\".f = 2\n",
            &[
                (1, "key segment `a.b` must not contain `.`"),
                (2, "key segment `d.e` must not contain `.`"),
            ],
        );
        assert!(
            check("name = \n", Path::new("project.toml"))
                .manifest
                .is_none()
        );
    }

    #[test]
    fn what_could_be_read_is_returned() {
        let checked = check(
            "[lib.a]\nsources = [\"a.c\"]\nbogus = 1\n[option.o]\ntype = \"bool\"\n",
            Path::new("project.toml"),
        );
        assert_eq!(checked.errors.len(), 1);
        let manifest = checked.manifest.unwrap();
        assert_eq!(manifest.targets["a"].settings.entries.len(), 1);
        assert!(manifest.options.contains_key("o"));
        assert_eq!(manifest.locations.table("lib.a"), Some(1));
    }

    /// The fixture holds what forge said, when it still stopped at the first
    /// mistake, about every manifest that the tests of the checks refuse.
    #[test]
    fn one_mistake_is_the_error_that_load_gave() {
        let fixture: toml::Table =
            toml::from_str(include_str!("../tests/fixtures/one_mistake.toml")).unwrap();
        let cases = fixture["case"].as_array().unwrap();
        assert!(cases.len() > 100);
        let mut wrong = Vec::new();
        for case in cases {
            let manifest = case["manifest"].as_str().unwrap();
            let found: Vec<String> = check(manifest, Path::new("project.toml"))
                .errors
                .iter()
                .map(ToString::to_string)
                .collect();
            if found != [case["error"].as_str().unwrap()] {
                wrong.push(format!("{manifest:?}\n  {found:#?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_misspelled_key_is_not_also_a_missing_one() {
        for (src, line, message) in [
            (
                "[option.o]\ntyp = \"bool\"\n",
                2,
                "option.o: unknown key `typ`",
            ),
            (
                "[option.o]\ntype = \"enum\"\nvalue = [\"a\"]\n",
                3,
                "option.o: unknown key `value`",
            ),
            (
                "[dependency.d]\nkin = \"cmake\"\npath = \"d\"\n",
                2,
                "dependency.d: unknown key `kin`",
            ),
            (
                "[dependency.d]\nkind = \"cmake\"\npth = \"d\"\n",
                3,
                "dependency.d: unknown key `pth`",
            ),
            (
                "[dependency.d]\nkind = \"cmake\"\ngit = \"u\"\nrv = \"1\"\n",
                4,
                "dependency.d: unknown key `rv`",
            ),
            (
                "[dependency.d]\nkind = \"system\"\nfnd = \"X\"\n",
                3,
                "dependency.d: unknown key `fnd`",
            ),
        ] {
            assert_errors(src, &[(line, message)]);
        }
    }

    #[test]
    fn features_of_a_misread_option_are_not_called_bundles() {
        assert_errors(
            "[options.o]\ntype = \"bool\"\n[feature.o.true]\ndefines = [\"A\"]\n",
            &[(
                1,
                "manifest: unknown table `options` (expected one of: workspace, option, feature, profile, dependency, lib, bin, test)",
            )],
        );
        assert_errors(
            "[option.o]\n[feature.o]\nwhen = { os = \"linux\" }\n[feature.o.true]\n",
            &[(1, "option.o: missing `type` (bool, enum, string or int)")],
        );
    }

    /// A key that a broken line leaves open is not joined with the next one.
    #[test]
    fn a_syntax_error_does_not_move_the_lines_after_it() {
        let found = errors("defines\nx.y = 1\nz = oops\n");
        assert_eq!(found[0], (1, "key with no value".to_string()));
        assert!(found.iter().all(|(line, _)| *line != 2), "{found:?}");
        assert_errors(
            "[lib.a]\nsources = []\ndefines = []\n[lib.b\ndefines.public = []\nx = }\n",
            &[(4, "unclosed table"), (6, "missing inline table opening")],
        );
    }

    /// The language server checks files as they are typed.
    #[test]
    fn a_manifest_cut_off_or_with_a_character_missing_is_answered() {
        let text = concat!(
            "[workspace]\nname = \"é\"\nrequires = { tool = \">=0.1\" }\n",
            "[option.o]\ntype = \"enum\"\nvalues = [\"a\", \"b\"]\ndefault.linux = \"a\"\n",
            "[feature.o.a]\nwhen = { os = \"linux\" }\ndefines.public = ['A=${option.o}']\n",
            "[dependency.d]\nkind = \"cmake\"\ngit = \"u\"\nrev = \"1\"\nexpose = { target = [\"d\"] }\n",
            "[lib.l]\nsources = [\n  \"a.c\", # one\n]\nflags.gcc_like.x = \"\"\"\n-a\"\"\"\n",
            "[lib.l.test.u]\ntimeout = \"1s\"\n[[bin.b]]\ndeps = [\"l\", \"d\"]\n",
        );
        for (at, c) in text.char_indices() {
            let removed = format!("{}{}", &text[..at], &text[at + c.len_utf8()..]);
            for src in [&text[..at], removed.as_str()] {
                let checked = check(src, Path::new("project.toml"));
                assert!(
                    checked.manifest.is_some() || !checked.errors.is_empty(),
                    "{src}"
                );
                let lines = src.matches('\n').count() + 1;
                for error in &checked.errors {
                    let line = error.split().1.map_or(0, |at| at.line);
                    assert!(line <= lines, "{error}\n{src}");
                }
            }
        }
    }

    #[test]
    fn load_gives_one_error_or_several() {
        let (_t, r) = tree();
        let path = r.join("project.toml");
        std::fs::write(&path, "[lib.a]\nbogus = 1\n").unwrap();
        let e = load(&path).unwrap_err();
        assert!(matches!(e, ConfigError::Invalid { .. }), "{e:?}");
        assert_eq!(e.each().len(), 1);
        std::fs::write(&path, "[lib.a]\nbogus = 1\nwrong = 2\n").unwrap();
        let e = load(&path).unwrap_err();
        assert!(matches!(e, ConfigError::Several(_)), "{e:?}");
        let each: Vec<String> = e.each().iter().map(ToString::to_string).collect();
        assert_eq!(each.len(), 2);
        assert!(
            each[0].ends_with("project.toml:2: lib.a: unknown key `bogus`"),
            "{each:?}"
        );
        assert_eq!(e.to_string(), each.join("\n"));
    }

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let r = t.path().canonicalize().unwrap();
        std::fs::create_dir_all(r.join("a/b/c")).unwrap();
        (t, r)
    }

    #[test]
    fn finds_manifest_in_parent() {
        let (_t, r) = tree();
        std::fs::write(r.join("a/project.toml"), "").unwrap();
        assert_eq!(find_from(&r.join("a/b/c")), Some(r.join("a/project.toml")));
    }

    #[test]
    fn nearest_manifest_wins() {
        let (_t, r) = tree();
        std::fs::write(r.join("a/project.toml"), "").unwrap();
        std::fs::write(r.join("a/b/project.toml"), "").unwrap();
        assert_eq!(
            find_from(&r.join("a/b/c")),
            Some(r.join("a/b/project.toml"))
        );
    }

    #[test]
    fn git_directory_stops_the_search() {
        let (_t, r) = tree();
        std::fs::write(r.join("project.toml"), "").unwrap();
        std::fs::create_dir(r.join("a/.git")).unwrap();
        assert_eq!(find_from(&r.join("a/b/c")), None);
    }

    #[test]
    fn explicit_directory_resolves_to_its_manifest() {
        let (_t, r) = tree();
        std::fs::write(r.join("a/project.toml"), "").unwrap();
        assert_eq!(
            find_manifest(Some(&r.join("a"))).unwrap(),
            r.join("a/project.toml")
        );
    }

    #[test]
    fn explicit_directory_without_manifest_is_an_error() {
        let (_t, r) = tree();
        let e = find_manifest(Some(&r.join("a"))).unwrap_err().to_string();
        assert!(e.contains("project.toml"), "{e}");
    }
}
