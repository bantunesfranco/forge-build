//! The dependency cache: what each `system` probe found and what each `cmake`
//! build left, with everything they depend on, in `<build dir>/deps.db`
//! (design, "Dependency cache").
//!
//! Only successes are recorded. A recorded result is reused only when every
//! input is identical and every file it names is as it was; a missing, corrupt
//! or older file, an input that cannot be compared, or any other doubt means
//! the probe or the build runs again. A cache can only cost time, never
//! correctness.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    build::Stream,
    database::{FileState, file_state, write_atomic},
    deps::system::Found,
    executor::path_arg,
    project::Project,
};

/// Bump when the on-disk layout changes, or when what a result holds for the
/// same inputs does. An older file is ignored.
pub const DEPS_DB_VERSION: u32 = 2;

/// The cache file, in the build directory.
pub const DEPS_DB_FILE: &str = "deps.db";

/// One thing a result depends on: its name (what `--verbose` says changed) and
/// its value, `None` for a variable that is not set or a program that is not
/// found.
pub type Input = (String, Option<String>);

/// An [`Input`] from its name and value.
pub fn input(name: &str, value: Option<String>) -> Input {
    (name.to_string(), value)
}

/// The name of the first input of `new` that is not as it was in `old`.
fn first_change(old: &[Input], new: &[Input]) -> Option<String> {
    (0..old.len().max(new.len())).find_map(|i| match (old.get(i), new.get(i)) {
        (Some(a), Some(b)) if a == b => None,
        (a, b) => b.or(a).map(|(name, _)| name.clone()),
    })
}

/// What a path was like when it was recorded: absent, or its size and
/// modification time (nanoseconds since the epoch, negative before 1970),
/// `None` when the time could not be read. System files are outside the project
/// and large, so they are not hashed; a changed file still shows.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub path: PathBuf,
    pub seen: Option<(u64, Option<i128>)>,
}

/// `time` as nanoseconds from the epoch, before it negative.
pub(crate) fn nanos_since_epoch(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    }
}

impl Stamp {
    /// What `path` is like now.
    pub fn of(path: &Path) -> Stamp {
        let seen = fs::metadata(path)
            .ok()
            .map(|meta| (meta.len(), meta.modified().ok().map(nanos_since_epoch)));
        Stamp {
            path: path.to_path_buf(),
            seen,
        }
    }

    /// Whether the path is still as it was. A file whose time could not be read
    /// is never known to be: that is a change that cannot be seen.
    pub fn holds(&self) -> bool {
        !matches!(self.seen, Some((_, None))) && Stamp::of(&self.path) == *self
    }
}

/// A recorded `system` probe.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SystemEntry {
    /// What the probe depended on (see `system::inputs`).
    pub inputs: Vec<Input>,
    /// What it found, including the mode that found it.
    pub found: Found,
    /// The library files (and the places a library could also be), the `.pc`
    /// file and the include directories it reported.
    pub stamps: Vec<Stamp>,
}

impl SystemEntry {
    /// How many files and directories the entry checks, or the first thing
    /// that is not as it was (`<what> changed`).
    fn check(&self, inputs: &[Input]) -> Result<usize, String> {
        if let Some(name) = first_change(&self.inputs, inputs) {
            return Err(format!("{name} changed"));
        }
        if let Some(stamp) = self.stamps.iter().find(|s| !s.holds()) {
            return Err(format!("{} changed", path_arg(&stamp.path)));
        }
        Ok(self.stamps.iter().filter(|s| s.seen.is_some()).count())
    }
}

/// A recorded `cmake` build of a git dependency.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CmakeEntry {
    /// The configure stamp, the compiler identity and the File API reply the
    /// build left (see `cmake::inputs`).
    pub inputs: Vec<Input>,
    /// The files forge read after the build, relative to the project root,
    /// with their content: the reply index and the exposed libraries.
    pub files: Vec<(PathBuf, FileState)>,
}

impl CmakeEntry {
    /// How many files the entry checks, or the first thing that changed.
    fn check(&self, inputs: &[Input], root: &Path) -> Result<usize, String> {
        if let Some(name) = first_change(&self.inputs, inputs) {
            return Err(format!("{name} changed"));
        }
        for (path, state) in &self.files {
            let now = file_state(&root.join(path)).unwrap_or(FileState::Missing);
            if now != *state {
                return Err(format!("{} changed", path.display()));
            }
        }
        Ok(self.files.len())
    }
}

/// The contents of `deps.db`, one entry per dependency name.
#[derive(Serialize, Deserialize, Debug)]
pub struct DepsDb {
    pub version: u32,
    pub system: BTreeMap<String, SystemEntry>,
    pub cmake: BTreeMap<String, CmakeEntry>,
}

impl Default for DepsDb {
    fn default() -> Self {
        DepsDb::new()
    }
}

impl DepsDb {
    pub fn new() -> DepsDb {
        DepsDb {
            version: DEPS_DB_VERSION,
            system: BTreeMap::new(),
            cmake: BTreeMap::new(),
        }
    }

    /// Loads the file. Anything wrong with it (missing, corrupt, another
    /// version) yields an empty cache, which probes and builds everything.
    pub fn load_or_empty(path: &Path) -> DepsDb {
        match fs::read(path) {
            Ok(bytes) => match postcard::from_bytes::<DepsDb>(&bytes) {
                Ok(db) if db.version == DEPS_DB_VERSION => db,
                Ok(db) => {
                    eprintln!(
                        "warning: ignoring dependency cache {} (version {}, expected {})",
                        path.display(),
                        db.version,
                        DEPS_DB_VERSION
                    );
                    DepsDb::new()
                }
                Err(e) => {
                    eprintln!(
                        "warning: ignoring unreadable dependency cache {}: {e}",
                        path.display()
                    );
                    DepsDb::new()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => DepsDb::new(),
            Err(e) => {
                eprintln!(
                    "warning: cannot read dependency cache {}: {e}",
                    path.display()
                );
                DepsDb::new()
            }
        }
    }

    /// Writes the file atomically.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = postcard::to_allocvec(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        write_atomic(path, &bytes)
    }
}

/// The dependency cache of one command: `deps.db` as it was loaded, what this
/// run changed in it, and what `--verbose` says about it.
pub struct DepCache {
    db: DepsDb,
    /// Where it is saved; `None` for a cache that is not used.
    path: Option<PathBuf>,
    identity: String,
    refresh: bool,
    verbose: Option<Stream>,
    changed: bool,
    said: Vec<String>,
}

impl DepCache {
    /// The cache in `project`'s build directory, for a command whose compilers
    /// have this `identity` (see `fingerprint::compiler_identity`).
    pub fn open(project: &Project, identity: String) -> DepCache {
        let path = project.root.join(project.build_dir()).join(DEPS_DB_FILE);
        DepCache {
            db: DepsDb::load_or_empty(&path),
            path: Some(path),
            identity,
            refresh: project.refresh_deps,
            verbose: project.verbose,
            changed: false,
            said: Vec::new(),
        }
    }

    /// A cache with nothing in it that is never saved, for a run that has no
    /// dependency to look up.
    pub fn unused() -> DepCache {
        DepCache {
            db: DepsDb::new(),
            path: None,
            identity: String::new(),
            refresh: false,
            verbose: None,
            changed: false,
            said: Vec::new(),
        }
    }

    /// The compilers' identity, which every entry depends on.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// The `--verbose` lines of this run, printed or not.
    pub fn said(&self) -> &[String] {
        &self.said
    }

    fn say(&mut self, line: String) {
        if let Some(stream) = self.verbose {
            stream.line(format_args!("{line}"));
        }
        self.said.push(line);
    }

    /// The recorded probe of `name` when it can be used for a probe with these
    /// `inputs`. With an entry, `--verbose` says why it is or is not.
    pub fn reuse_system(&mut self, name: &str, inputs: &[Input]) -> Option<Found> {
        let entry = self.db.system.get(name)?;
        let verdict = if self.refresh {
            Err("--refresh-deps given".to_string())
        } else {
            entry.check(inputs)
        };
        let found = entry.found.clone();
        match verdict {
            Ok(files) => {
                self.say(format!(
                    "Using cached {name} (inputs and {} unchanged)",
                    count_files(files)
                ));
                Some(found)
            }
            Err(why) => {
                self.say(format!("Probing {name}: {why}"));
                None
            }
        }
    }

    /// Whether the recorded build of `name` can stand in for running
    /// `cmake --build` again: the entry's inputs are these `inputs`, its files
    /// have the content they had, and the configure step did not run this time
    /// (`configured` says it did). With an entry, `--verbose` says why it can
    /// or cannot.
    pub fn reuse_cmake(
        &mut self,
        name: &str,
        inputs: &[Input],
        root: &Path,
        configured: bool,
    ) -> bool {
        let Some(entry) = self.db.cmake.get(name) else {
            return false;
        };
        let verdict = if self.refresh {
            Err("--refresh-deps given".to_string())
        } else if configured {
            Err("configured again".to_string())
        } else {
            entry.check(inputs, root)
        };
        match verdict {
            Ok(files) => {
                self.say(format!(
                    "Using cached {name} (configuration, compiler and {} unchanged)",
                    count_files(files)
                ));
                true
            }
            Err(why) => {
                self.say(format!("Building {name}: {why}"));
                false
            }
        }
    }

    /// Says why the build of `name` runs when its recorded build could not be
    /// looked at (`--verbose`, and only if there is an entry).
    pub fn cannot_reuse_cmake(&mut self, name: &str, why: &str) {
        if self.db.cmake.contains_key(name) {
            self.say(format!("Building {name}: {why}"));
        }
    }

    pub fn record_system(&mut self, name: &str, entry: SystemEntry) {
        self.db.system.insert(name.to_string(), entry);
        self.changed = true;
    }

    pub fn forget_system(&mut self, name: &str) {
        self.changed |= self.db.system.remove(name).is_some();
    }

    pub fn record_cmake(&mut self, name: &str, entry: CmakeEntry) {
        self.db.cmake.insert(name.to_string(), entry);
        self.changed = true;
    }

    pub fn forget_cmake(&mut self, name: &str) {
        self.changed |= self.db.cmake.remove(name).is_some();
    }

    /// Writes `deps.db` if this run changed it. A cache that cannot be written
    /// is a warning: the next run finds less in it, nothing more.
    pub fn save(&mut self) {
        let Some(path) = &self.path else { return };
        if !self.changed {
            return;
        }
        match self.db.save(path) {
            Ok(()) => self.changed = false,
            Err(e) => eprintln!(
                "warning: cannot write dependency cache {}: {e}",
                path.display()
            ),
        }
    }
}

/// `1 file`, `3 files`.
fn count_files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn inputs(pairs: &[(&str, Option<&str>)]) -> Vec<Input> {
        pairs
            .iter()
            .map(|(k, v)| input(k, v.map(String::from)))
            .collect()
    }

    #[test]
    fn the_first_input_that_differs_is_named() {
        let old = inputs(&[("find", Some("z")), ("PATH", Some("/a")), ("HOME", None)]);
        assert_eq!(first_change(&old, &old), None);

        let changed = inputs(&[
            ("find", Some("z")),
            ("PATH", Some("/b")),
            ("HOME", Some("x")),
        ]);
        assert_eq!(first_change(&old, &changed).as_deref(), Some("PATH"));

        // Unset is not the empty string.
        let empty = inputs(&[
            ("find", Some("z")),
            ("PATH", Some("/a")),
            ("HOME", Some("")),
        ]);
        assert_eq!(first_change(&old, &empty).as_deref(), Some("HOME"));

        // An input added or dropped is a change too.
        let more = inputs(&[
            ("find", Some("z")),
            ("PATH", Some("/a")),
            ("HOME", None),
            ("CC", None),
        ]);
        assert_eq!(first_change(&old, &more).as_deref(), Some("CC"));
        assert_eq!(first_change(&more, &old).as_deref(), Some("CC"));
    }

    #[test]
    fn a_stamp_sees_size_and_modification_time_or_absence() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("libz.so");
        assert_eq!(Stamp::of(&file).seen, None);
        assert!(Stamp::of(&file).holds());

        fs::write(&file, "one").unwrap();
        let stamp = Stamp::of(&file);
        assert!(stamp.seen.is_some());
        assert!(stamp.holds());

        // A longer file is another file, whatever its time.
        let then = fs::metadata(&file).unwrap().modified().unwrap();
        fs::write(&file, "three").unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(then)
            .unwrap();
        assert!(!stamp.holds());

        // The same size at another time is too.
        let stamp = Stamp::of(&file);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(then + std::time::Duration::from_secs(5))
            .unwrap();
        assert!(!stamp.holds());

        // And a file that was absent and is there now.
        let later = Stamp::of(&dir.path().join("other"));
        fs::write(dir.path().join("other"), "").unwrap();
        assert!(!later.holds());
    }

    #[test]
    fn a_stamp_tells_apart_times_before_1970() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("old.pc");
        fs::write(&file, "one").unwrap();
        let set = |time: SystemTime| {
            fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(time)
                .unwrap();
        };
        set(UNIX_EPOCH - Duration::from_secs(60));
        let stamp = Stamp::of(&file);
        assert!(stamp.holds());

        set(UNIX_EPOCH - Duration::from_secs(30));
        assert!(!stamp.holds(), "another time before the epoch");
        assert_eq!(
            Stamp::of(&file).seen.unwrap().1,
            Some(-30_000_000_000),
            "before the epoch is negative"
        );
    }

    #[test]
    fn a_stamp_whose_time_could_not_be_read_never_holds() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.pc");
        fs::write(&file, "one").unwrap();
        let unread = Stamp {
            seen: Some((3, None)),
            ..Stamp::of(&file)
        };
        assert!(!unread.holds());
    }

    #[test]
    fn the_file_round_trips_and_is_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(DEPS_DB_FILE);
        let mut db = DepsDb::new();
        db.system.insert(
            "zlib".into(),
            SystemEntry {
                inputs: inputs(&[("find", Some("zlib"))]),
                found: Found {
                    libs: vec!["z".into()],
                    pkg_config: true,
                    defines: vec!["X=1".parse().unwrap(), "Y".parse().unwrap()],
                    ..Found::default()
                },
                stamps: vec![Stamp::of(dir.path())],
            },
        );
        db.cmake.insert(
            "glfw".into(),
            CmakeEntry {
                inputs: inputs(&[("compiler", Some("clang"))]),
                files: vec![(PathBuf::from("a.a"), FileState::Present([3; 32]))],
            },
        );
        db.save(&path).unwrap();
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        let back = DepsDb::load_or_empty(&path);
        assert_eq!(back.version, DEPS_DB_VERSION);
        let zlib = &back.system["zlib"];
        assert_eq!(zlib.found, db.system["zlib"].found);
        assert_eq!(zlib.stamps, db.system["zlib"].stamps);
        assert_eq!(back.cmake["glfw"].files, db.cmake["glfw"].files);
    }

    #[test]
    fn a_missing_corrupt_or_older_file_is_an_empty_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DEPS_DB_FILE);
        assert!(DepsDb::load_or_empty(&path).system.is_empty());

        fs::write(&path, b"this is not a cache").unwrap();
        assert!(DepsDb::load_or_empty(&path).system.is_empty());

        let mut old = DepsDb::new();
        old.version = DEPS_DB_VERSION - 1;
        old.cmake.insert(
            "m".into(),
            CmakeEntry {
                inputs: vec![],
                files: vec![],
            },
        );
        old.save(&path).unwrap();
        assert!(DepsDb::load_or_empty(&path).cmake.is_empty());
    }

    #[test]
    fn an_entry_that_is_a_failure_away_is_forgotten() {
        let mut cache = DepCache::unused();
        cache.forget_system("zlib");
        assert!(!cache.changed, "nothing to forget, nothing to save");
        cache.record_system(
            "zlib",
            SystemEntry {
                inputs: vec![],
                found: Found::default(),
                stamps: vec![],
            },
        );
        cache.changed = false;
        cache.forget_system("zlib");
        assert!(cache.changed);
        assert!(cache.db.system.is_empty());
    }
}
