//! Persistent build records: what each task looked like the last time it succeeded.
//!
//! Only successful tasks are recorded. A task with no record is always rebuilt,
//! so a missing, corrupt or outdated database can only cost time, never
//! correctness.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

/// Bump when the on-disk layout changes. Version 1 is converted on load; a file
/// of any other version is ignored (full rebuild).
pub const DB_VERSION: u32 = 2;

/// The state of one file: absent, or present with this content hash.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileState {
    Missing,
    Present([u8; 32]),
}

/// File states keyed by path (project-root-relative, or absolute for external files).
pub type Snapshot = BTreeMap<PathBuf, FileState>;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TaskRecord {
    /// Hash of the full command line plus compiler identity.
    pub command_hash: [u8; 32],
    /// The task's declared inputs when it ran. A change here (a source added
    /// or removed) invalidates the task even if every file is unchanged.
    pub declared_inputs: Vec<PathBuf>,
    /// Declared inputs plus discovered headers, as they were when the task launched.
    pub inputs: Snapshot,
    /// All outputs, as they were right after the task finished.
    pub outputs: Snapshot,
    /// The watched environment variables the task ran with; read it with
    /// [`Database::env_of`].
    pub env: RecordEnv,
}

/// Which watched environment variables a task ran with.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordEnv {
    /// No watched variable was set.
    None,
    /// Not recorded: converted from version 1 and not rebuilt since.
    Unknown,
    /// An index into the database's table of environments.
    Entry(u32),
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Database {
    pub version: u32,
    /// Keyed by the task's primary output (`outputs[0]`).
    pub tasks: BTreeMap<PathBuf, TaskRecord>,
    /// The environments records point to, so that the long values many tasks
    /// share are stored once. Each is a list of set variables sorted by name,
    /// and no two are equal.
    envs: Vec<Vec<(String, String)>>,
}

impl Default for Database {
    fn default() -> Self {
        Database::new()
    }
}

impl Database {
    pub fn new() -> Self {
        Database {
            version: DB_VERSION,
            tasks: BTreeMap::new(),
            envs: Vec::new(),
        }
    }

    /// What the record of a task that ran with `watched` (the set watched
    /// variables, sorted by name) holds. An entry is added if none is equal.
    pub fn env_entry(&mut self, watched: &[(String, String)]) -> RecordEnv {
        if watched.is_empty() {
            return RecordEnv::None;
        }
        let index = self
            .envs
            .iter()
            .position(|e| e == watched)
            .unwrap_or_else(|| {
                self.envs.push(watched.to_vec());
                self.envs.len() - 1
            });
        RecordEnv::Entry(u32::try_from(index).expect("fewer than 2^32 environments"))
    }

    /// The set watched variables `rec` ran with, or `None` if that is unknown.
    pub fn env_of(&self, rec: &TaskRecord) -> Option<&[(String, String)]> {
        match rec.env {
            RecordEnv::None => Some(&[]),
            RecordEnv::Unknown => None,
            RecordEnv::Entry(i) => self.envs.get(i as usize).map(Vec::as_slice),
        }
    }

    /// Drops the entries no record points to and renumbers the rest.
    fn drop_unused_envs(&mut self) {
        let mut used = vec![false; self.envs.len()];
        for rec in self.tasks.values() {
            if let RecordEnv::Entry(i) = rec.env
                && let Some(used) = used.get_mut(i as usize)
            {
                *used = true;
            }
        }

        // where each old index went, if its entry was kept
        let mut moved = Vec::with_capacity(used.len());
        let mut kept = Vec::new();
        for (env, used) in std::mem::take(&mut self.envs).into_iter().zip(used) {
            moved.push(used.then_some(RecordEnv::Entry(kept.len() as u32)));
            if used {
                kept.push(env);
            }
        }
        self.envs = kept;

        for rec in self.tasks.values_mut() {
            if let RecordEnv::Entry(i) = rec.env {
                // an index that pointed nowhere says nothing about the task
                rec.env = moved
                    .get(i as usize)
                    .copied()
                    .flatten()
                    .unwrap_or(RecordEnv::Unknown);
            }
        }
    }

    /// Loads the database, converting a version-1 file. Anything wrong with it
    /// (missing, corrupt, another version) yields an empty database, which
    /// rebuilds everything.
    pub fn load_or_empty(path: &Path) -> Database {
        match fs::read(path) {
            Ok(bytes) => match decode(&bytes) {
                Ok(db) if db.version == DB_VERSION => db,
                Ok(db) => {
                    eprintln!(
                        "warning: ignoring build database {} (version {}, expected {}); rebuilding",
                        path.display(),
                        db.version,
                        DB_VERSION
                    );
                    Database::new()
                }
                Err(e) => {
                    eprintln!(
                        "warning: ignoring unreadable build database {}: {e}; rebuilding",
                        path.display()
                    );
                    Database::new()
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Database::new(),
            Err(e) => {
                eprintln!(
                    "warning: cannot read build database {}: {e}; rebuilding",
                    path.display()
                );
                Database::new()
            }
        }
    }

    /// Writes to a temporary file, then renames it over the real one, so an
    /// interrupted write never leaves a half-written database behind.
    ///
    /// Environments no record points to are dropped first and the rest
    /// renumbered, so a [`RecordEnv`] copied out before a save is stale.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        self.drop_unused_envs();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = postcard::to_allocvec(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        write_atomic(path, &bytes)?;

        // FORGE_DEBUG_DB=1 also writes a readable copy next to the real file.
        if std::env::var_os("FORGE_DEBUG_DB").is_some() {
            let mut json = path.as_os_str().to_owned();
            json.push(".json");
            let text = serde_json::to_string_pretty(self)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            fs::write(PathBuf::from(json), text)?;
        }
        Ok(())
    }
}

/// Decodes a database file by the version it starts with. Only version 1 has a
/// layout of its own; anything else is read as the current one, and the caller
/// checks `version`.
fn decode(bytes: &[u8]) -> postcard::Result<Database> {
    match postcard::take_from_bytes::<u32>(bytes)?.0 {
        1 => postcard::from_bytes::<v1::Database>(bytes).map(Database::from),
        _ => postcard::from_bytes(bytes),
    }
}

/// The layout of a version-1 `forge.db`, which recorded no environment.
mod v1 {
    use std::{collections::BTreeMap, path::PathBuf};

    use serde::{Deserialize, Serialize};

    use super::{DB_VERSION, RecordEnv, Snapshot};

    #[derive(Serialize, Deserialize)]
    pub struct TaskRecord {
        pub command_hash: [u8; 32],
        pub declared_inputs: Vec<PathBuf>,
        pub inputs: Snapshot,
        pub outputs: Snapshot,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Database {
        pub version: u32,
        pub tasks: BTreeMap<PathBuf, TaskRecord>,
    }

    impl From<Database> for super::Database {
        fn from(old: Database) -> Self {
            let tasks = old.tasks.into_iter().map(|(out, rec)| {
                let rec = super::TaskRecord {
                    command_hash: rec.command_hash,
                    declared_inputs: rec.declared_inputs,
                    inputs: rec.inputs,
                    outputs: rec.outputs,
                    env: RecordEnv::Unknown,
                };
                (out, rec)
            });
            super::Database {
                version: DB_VERSION,
                tasks: tasks.collect(),
                envs: Vec::new(),
            }
        }
    }
}

/// Writes `bytes` to a temporary file next to `path`, then renames it over
/// `path`, so an interrupted write never leaves a half-written file behind.
/// The temporary file is named for this process and this write, so writes
/// that overlap (two `forge` runs, two threads) never share one.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        WRITES.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    let written = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Hashes the raw bytes of a file. Absent files are `Missing`, which is
/// different from an empty file.
pub fn file_state(path: &Path) -> io::Result<FileState> {
    match fs::File::open(path) {
        Ok(f) => {
            let mut hasher = blake3::Hasher::new();
            hasher.update_reader(f)?;
            Ok(FileState::Present(*hasher.finalize().as_bytes()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(FileState::Missing),
        Err(e) => Err(e),
    }
}

/// Snapshots `paths`, resolving relative ones against `root`.
///
/// A file that cannot be read for any reason other than absence counts as
/// `Missing`: it will not match any recorded state, so the task rebuilds.
pub fn states<'a>(root: &Path, paths: impl IntoIterator<Item = &'a PathBuf>) -> Snapshot {
    paths
        .into_iter()
        .map(|p| {
            let state = file_state(&root.join(p)).unwrap_or(FileState::Missing);
            (p.clone(), state)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> TaskRecord {
        TaskRecord {
            command_hash: [7; 32],
            declared_inputs: vec![PathBuf::from("a.cpp")],
            inputs: Snapshot::from([(PathBuf::from("a.cpp"), FileState::Present([1; 32]))]),
            outputs: Snapshot::from([(PathBuf::from("a.o"), FileState::Present([2; 32]))]),
            env: RecordEnv::None,
        }
    }

    fn vars(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    /// Adds a record for `out` that ran with `env`.
    fn put(db: &mut Database, out: &str, env: RecordEnv) {
        db.tasks
            .insert(PathBuf::from(out), TaskRecord { env, ..record() });
    }

    fn env_of<'a>(db: &'a Database, out: &str) -> Option<&'a [(String, String)]> {
        db.env_of(&db.tasks[Path::new(out)])
    }

    #[test]
    fn records_share_environment_entries() {
        let mut db = Database::new();
        let a = vars(&[("CPATH", "/a")]);
        let b = vars(&[("CPATH", "/a"), ("INCLUDE", "")]);
        assert_eq!(db.env_entry(&[]), RecordEnv::None);
        assert_eq!(db.env_entry(&a), RecordEnv::Entry(0));
        assert_eq!(db.env_entry(&b), RecordEnv::Entry(1));
        assert_eq!(db.env_entry(&a), RecordEnv::Entry(0));
        assert_eq!(db.env_entry(&b), RecordEnv::Entry(1));
        assert_eq!(db.envs, [a, b]);
    }

    #[test]
    fn env_of_tells_none_from_unknown() {
        let mut db = Database::new();
        let a = vars(&[("CPATH", "/a")]);
        let entry = db.env_entry(&a);
        put(&mut db, "set.o", entry);
        put(&mut db, "none.o", RecordEnv::None);
        put(&mut db, "unknown.o", RecordEnv::Unknown);
        put(&mut db, "dangling.o", RecordEnv::Entry(7));
        assert_eq!(env_of(&db, "set.o"), Some(a.as_slice()));
        assert_eq!(env_of(&db, "none.o"), Some(&[][..]));
        assert_eq!(env_of(&db, "unknown.o"), None);
        assert_eq!(env_of(&db, "dangling.o"), None);
    }

    #[test]
    fn shared_environments_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let mut db = Database::new();
        let a = vars(&[("CPATH", "/a"), ("INCLUDE", "C:/i")]);
        let entry = db.env_entry(&a);
        put(&mut db, "a.o", entry);
        put(&mut db, "b.o", entry);
        put(&mut db, "lib.a", RecordEnv::None);
        put(&mut db, "old.o", RecordEnv::Unknown);
        db.save(&path).unwrap();

        let loaded = Database::load_or_empty(&path);
        assert_eq!(loaded.version, DB_VERSION);
        assert_eq!(loaded.tasks, db.tasks);
        assert_eq!(loaded.envs, std::slice::from_ref(&a));
        assert_eq!(env_of(&loaded, "a.o"), Some(a.as_slice()));
        assert_eq!(env_of(&loaded, "b.o"), Some(a.as_slice()));
        assert_eq!(env_of(&loaded, "lib.a"), Some(&[][..]));
        assert_eq!(env_of(&loaded, "old.o"), None);
    }

    #[test]
    fn saving_drops_unused_entries_and_renumbers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let mut db = Database::new();
        let [a, b, c, d] = ["/a", "/b", "/c", "/d"].map(|v| vars(&[("CPATH", v)]));
        let entries = [&a, &b, &c, &d].map(|e| db.env_entry(e));
        put(&mut db, "c.o", entries[2]);
        put(&mut db, "a.o", entries[0]);
        put(&mut db, "c2.o", entries[2]);
        put(&mut db, "dangling.o", RecordEnv::Entry(9));
        db.save(&path).unwrap();

        for db in [&db, &Database::load_or_empty(&path)] {
            assert_eq!(db.envs, [a.clone(), c.clone()]);
            assert_eq!(env_of(db, "a.o"), Some(a.as_slice()));
            assert_eq!(env_of(db, "c.o"), Some(c.as_slice()));
            assert_eq!(env_of(db, "c2.o"), Some(c.as_slice()));
            // an index that pointed nowhere must not come to point somewhere
            assert_eq!(db.tasks[Path::new("dangling.o")].env, RecordEnv::Unknown);
        }
    }

    /// The version-1 `forge.db` forge 0.3.0 wrote for [`v1_record`] at `a.o`,
    /// taken from that code, so it does not depend on the structs in [`v1`].
    fn v1_file() -> Vec<u8> {
        let mut bytes = vec![1, 1, 3, b'a', b'.', b'o'];
        bytes.extend([7; 32]);
        bytes.extend([1, 3, b'a', b'.', b'c']);
        bytes.extend([2, 3, b'a', b'.', b'c', 1]);
        bytes.extend([1; 32]);
        bytes.extend([3, b'a', b'.', b'h', 0]);
        bytes.extend([1, 3, b'a', b'.', b'o', 1]);
        bytes.extend([2; 32]);
        bytes
    }

    fn v1_record() -> v1::TaskRecord {
        v1::TaskRecord {
            command_hash: [7; 32],
            declared_inputs: vec![PathBuf::from("a.c")],
            inputs: Snapshot::from([
                (PathBuf::from("a.c"), FileState::Present([1; 32])),
                (PathBuf::from("a.h"), FileState::Missing),
            ]),
            outputs: Snapshot::from([(PathBuf::from("a.o"), FileState::Present([2; 32]))]),
        }
    }

    #[test]
    fn a_version_1_file_is_converted_with_unknown_environments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let old = v1::Database {
            version: 1,
            tasks: BTreeMap::from([(PathBuf::from("a.o"), v1_record())]),
        };
        let bytes = postcard::to_allocvec(&old).unwrap();
        assert_eq!(bytes, v1_file());
        fs::write(&path, bytes).unwrap();

        let mut db = Database::load_or_empty(&path);
        let rec = v1_record();
        let converted = TaskRecord {
            command_hash: rec.command_hash,
            declared_inputs: rec.declared_inputs,
            inputs: rec.inputs,
            outputs: rec.outputs,
            env: RecordEnv::Unknown,
        };
        assert_eq!(db.version, DB_VERSION);
        assert!(db.envs.is_empty());
        assert_eq!(
            db.tasks,
            BTreeMap::from([(PathBuf::from("a.o"), converted)])
        );

        db.save(&path).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(u32::from(bytes[0]), DB_VERSION);
        assert_eq!(Database::load_or_empty(&path).tasks, db.tasks);
    }

    #[test]
    fn a_cut_off_version_1_file_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let mut bytes = v1_file();
        bytes.truncate(bytes.len() - 1);
        assert!(decode(&bytes).is_err());
        fs::write(&path, bytes).unwrap();
        assert!(Database::load_or_empty(&path).tasks.is_empty());
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/forge.db");
        let mut db = Database::new();
        db.tasks.insert(PathBuf::from("a.o"), record());
        db.save(&path).unwrap();

        let loaded = Database::load_or_empty(&path);
        assert_eq!(loaded.tasks.get(Path::new("a.o")), Some(&record()));
    }

    #[test]
    fn save_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        Database::new().save(&path).unwrap();
        assert!(path.exists());
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1, "only the database is left: {names:?}");
    }

    #[test]
    fn overlapping_writes_do_not_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        std::thread::scope(|s| {
            for n in 0..8u8 {
                let path = &path;
                s.spawn(move || {
                    for _ in 0..50 {
                        // Windows may refuse a rename that meets another one;
                        // what matters is that no file is ever mixed.
                        let _ = write_atomic(path, &[n; 4096]);
                    }
                });
            }
        });
        // Whoever wrote last, the file is one whole write.
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 4096);
        assert!(bytes.iter().all(|&b| b == bytes[0]));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        // The destination is a directory, so the rename fails.
        let path = dir.path().join("forge.db");
        fs::create_dir(&path).unwrap();
        assert!(write_atomic(&path, b"x").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn missing_file_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            Database::load_or_empty(&dir.path().join("nope.db"))
                .tasks
                .is_empty()
        );
    }

    #[test]
    fn corrupt_file_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let garbage = b"\xff\xff\xff not a database";
        fs::write(&path, garbage).unwrap();
        assert!(Database::load_or_empty(&path).tasks.is_empty());
        // warned about as unreadable, not as another version
        assert!(decode(garbage).is_err());
    }

    #[test]
    fn wrong_version_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let mut db = Database::new();
        db.version = DB_VERSION + 1;
        db.tasks.insert(PathBuf::from("a.o"), record());
        db.save(&path).unwrap();
        assert!(Database::load_or_empty(&path).tasks.is_empty());
        // warned about by its version, not as unreadable
        let decoded = decode(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(decoded.version, DB_VERSION + 1);
    }

    #[test]
    fn missing_and_empty_files_differ() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        let empty_state = file_state(&empty).unwrap();
        let missing_state = file_state(&dir.path().join("absent")).unwrap();
        assert_ne!(empty_state, missing_state);
        assert_eq!(missing_state, FileState::Missing);
    }

    #[test]
    fn binary_content_changes_are_detected() {
        // read_to_string would fail on both and hash them identically
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("bin");
        fs::write(&p, [0xff, 0xfe, 0x01]).unwrap();
        let a = file_state(&p).unwrap();
        fs::write(&p, [0xff, 0xfe, 0x02]).unwrap();
        assert_ne!(a, file_state(&p).unwrap());
    }

    #[test]
    fn states_resolve_relative_paths_against_root() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.cpp"), b"int x;").unwrap();
        let s = states(
            dir.path(),
            [&PathBuf::from("x.cpp"), &PathBuf::from("gone.cpp")],
        );
        assert!(matches!(s[Path::new("x.cpp")], FileState::Present(_)));
        assert_eq!(s[Path::new("gone.cpp")], FileState::Missing);
    }
}
