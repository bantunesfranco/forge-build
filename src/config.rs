pub mod flat;
pub mod key;
pub mod schema;
pub mod types;
pub mod vocab;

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
    let file = display_path(path);
    let (table, locations) = flat::parse_located(&text).map_err(|e| ConfigError::Invalid {
        field: String::new(),
        place: None,
        message: e.message,
        at: Some(Location {
            path: file.clone(),
            line: e.line,
        }),
    })?;
    let locations = locations.with_file(file);
    let mut manifest = schema::parse_manifest(table).map_err(|e| locations.locate(e))?;
    manifest.locations = locations;
    Ok(manifest)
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
