//! Persistent build records: what each task looked like the last time it
//! succeeded, and the identity each tool program last reported.
//!
//! Only successful tasks are recorded. A task with no record is always rebuilt,
//! and a program with no identity is asked for it again, so a missing, corrupt
//! or outdated database can only cost time, never correctness.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    fs, io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::tool_cache::ToolKey;

/// Bump when the on-disk layout changes. Versions 1 and 2 are converted on load;
/// a newer or unknown version is ignored (full rebuild).
pub const DB_VERSION: u32 = 3;

/// The state of one file: absent, or present with this content hash.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FileState {
    Missing,
    Present([u8; 32]),
}

/// File states keyed by path (project-root-relative, or absolute for external files).
pub type Snapshot = BTreeMap<PathBuf, FileState>;

/// The current state of each of a set of files, by path as spelled: what the
/// planner compares the records with.
pub type States<'a> = HashMap<&'a OsStr, FileState>;

/// A record's inputs and the state of each, in path order.
///
/// Not a [`Snapshot`]: a large project's records name each system header once
/// per compile, so a loaded database holds each path once and shares it, and
/// loading compares no paths. It serializes as a [`Snapshot`] does.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Inputs(Vec<(Arc<Path>, FileState)>);

impl Inputs {
    pub fn iter(&self) -> impl Iterator<Item = (&Path, FileState)> {
        self.0.iter().map(|(path, state)| (&**path, *state))
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.iter().map(|(path, _)| path)
    }
}

impl From<Snapshot> for Inputs {
    fn from(snapshot: Snapshot) -> Self {
        let inputs = snapshot.into_iter();
        Inputs(inputs.map(|(path, state)| (path.into(), state)).collect())
    }
}

impl Serialize for Inputs {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

impl<'de> Deserialize<'de> for Inputs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Snapshot::deserialize(deserializer).map(Inputs::from)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TaskRecord {
    /// Hash of the full command line plus compiler identity.
    pub command_hash: [u8; 32],
    /// The task's declared inputs when it ran. A change here (a source added
    /// or removed) invalidates the task even if every file is unchanged.
    pub declared_inputs: Vec<PathBuf>,
    /// Declared inputs plus discovered headers, as they were when the task launched.
    pub inputs: Inputs,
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

/// What a tool program said it is, and what that answer depended on.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ToolEntry {
    /// The output of the identity probe (`fingerprint::compiler_identity`).
    pub identity: String,
    /// While this holds, the probe would print `identity` again.
    pub key: ToolKey,
}

impl ToolEntry {
    /// Whether every path of the key is Unicode: `forge.db` can hold no other,
    /// and writing one would fail the whole save.
    fn can_be_written(&self) -> bool {
        let files = self.key.files.iter().map(|(path, _)| path);
        let xcode = self.key.xcode.iter().flat_map(|x| &x.select_link);
        files.chain(xcode).all(|path| path.to_str().is_some())
    }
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
    /// Keyed by the program as the commands write it. Entries are kept even if
    /// a build used none of them: there are only a handful.
    tools: BTreeMap<String, ToolEntry>,
}

/// The layout of `forge.db`: a [`Database`] whose records name their inputs by
/// index into one table, so that a header many compiles read is written once for
/// each state it was recorded in. Borrowed when written, owned when read.
///
/// The fields are written in this order with no names, so a file that lacks one,
/// such as `tools`, cannot be read.
#[derive(Serialize, Deserialize)]
struct DiskDatabase<'a> {
    version: u32,
    /// The distinct input files and states, in the order the records, sorted by
    /// output, first name them. Only those some record names.
    files: Vec<(Cow<'a, Path>, FileState)>,
    tasks: BTreeMap<Cow<'a, Path>, DiskRecord<'a>>,
    envs: Cow<'a, [Vec<(String, String)>]>,
    tools: Cow<'a, BTreeMap<String, ToolEntry>>,
}

/// A [`TaskRecord`] as `forge.db` holds it.
#[derive(Serialize, Deserialize)]
struct DiskRecord<'a> {
    command_hash: [u8; 32],
    declared_inputs: Cow<'a, [PathBuf]>,
    /// Indexes into [`DiskDatabase::files`].
    inputs: Vec<u32>,
    outputs: Cow<'a, Snapshot>,
    env: RecordEnv,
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
            tools: BTreeMap::new(),
        }
    }

    /// The stored identity of `program`, as the commands write it. It is only
    /// current while its key [holds](ToolKey::holds).
    pub fn tool(&self, program: &str) -> Option<&ToolEntry> {
        self.tools.get(program)
    }

    /// Stores `entry` for `program`, replacing what was there. An entry that
    /// `forge.db` cannot hold (a path that is not Unicode) is not stored, and
    /// the one it would replace is removed.
    ///
    /// Returns whether the database changed, so needs saving.
    pub fn set_tool(&mut self, program: &str, entry: ToolEntry) -> bool {
        if !entry.can_be_written() {
            return self.tools.remove(program).is_some();
        }
        if self.tool(program) == Some(&entry) {
            return false;
        }
        self.tools.insert(program.to_string(), entry);
        true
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

    /// Builds the on-disk form, with a table of just the input states the
    /// records name now.
    fn to_disk(&self) -> DiskDatabase<'_> {
        let mut files = Vec::new();
        // by the path as spelled: `Path` equality would give one record the
        // spelling of another, such as `a/./b` for `a/b`
        let mut indexes = HashMap::new();
        let mut index_of = |path, state| {
            *indexes
                .entry((Path::as_os_str(path), state))
                .or_insert_with(|| {
                    files.push((Cow::Borrowed(path), state));
                    u32::try_from(files.len() - 1).expect("fewer than 2^32 input states")
                })
        };
        let tasks = self
            .tasks
            .iter()
            .map(|(out, rec)| {
                let disk = DiskRecord {
                    command_hash: rec.command_hash,
                    declared_inputs: Cow::Borrowed(&rec.declared_inputs),
                    inputs: rec
                        .inputs
                        .0
                        .iter()
                        .map(|(path, state)| index_of(path, *state))
                        .collect(),
                    outputs: Cow::Borrowed(&rec.outputs),
                    env: rec.env,
                };
                (Cow::Borrowed(out.as_path()), disk)
            })
            .collect();
        DiskDatabase {
            version: self.version,
            files,
            tasks,
            envs: Cow::Borrowed(&self.envs),
            tools: Cow::Borrowed(&self.tools),
        }
    }

    /// The in-memory form of `disk`, or `None` if a record names an input that
    /// is not in the table.
    fn from_disk(disk: DiskDatabase) -> Option<Database> {
        // one allocation for a path, however many of its states the table lists
        let mut held: HashMap<&OsStr, Arc<Path>> = HashMap::new();
        let files: Vec<(Arc<Path>, FileState)> = disk
            .files
            .iter()
            .map(|(path, state)| {
                let path = held
                    .entry(path.as_os_str())
                    .or_insert_with(|| Arc::from(&**path));
                (Arc::clone(path), *state)
            })
            .collect();
        let tasks = disk.tasks.into_iter().map(|(out, rec)| {
            // the indexes were written in path order, so need no sorting
            let inputs = rec.inputs.iter().map(|&i| files.get(i as usize).cloned());
            let record = TaskRecord {
                command_hash: rec.command_hash,
                declared_inputs: rec.declared_inputs.into_owned(),
                inputs: Inputs(inputs.collect::<Option<_>>()?),
                outputs: rec.outputs.into_owned(),
                env: rec.env,
            };
            Some((out.into_owned(), record))
        });
        Some(Database {
            version: disk.version,
            tasks: tasks.collect::<Option<_>>()?,
            envs: disk.envs.into_owned(),
            tools: disk.tools.into_owned(),
        })
    }

    /// Loads the database, converting a version-1 or version-2 file. Anything
    /// wrong with it (missing, corrupt, another version) yields an empty
    /// database, which rebuilds everything.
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
        let bytes = postcard::to_allocvec(&self.to_disk())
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

/// Decodes a database file by the version it starts with. Versions 1 and 2 have
/// layouts of their own; anything else is read as the current one, and the
/// caller checks `version`.
fn decode(bytes: &[u8]) -> postcard::Result<Database> {
    match postcard::take_from_bytes::<u32>(bytes)?.0 {
        1 => postcard::from_bytes::<v1::Database>(bytes).map(Database::from),
        2 => postcard::from_bytes::<v2::Database>(bytes).map(Database::from),
        _ => Database::from_disk(postcard::from_bytes(bytes)?)
            .ok_or(postcard::Error::DeserializeBadEncoding),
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
                    inputs: rec.inputs.into(),
                    outputs: rec.outputs,
                    env: RecordEnv::Unknown,
                };
                (out, rec)
            });
            super::Database {
                version: DB_VERSION,
                tasks: tasks.collect(),
                envs: Vec::new(),
                tools: BTreeMap::new(),
            }
        }
    }
}

/// The layout of a version-2 `forge.db`, which held each record's inputs in the
/// record itself.
mod v2 {
    use std::{collections::BTreeMap, path::PathBuf};

    use serde::{Deserialize, Serialize};

    use super::{DB_VERSION, RecordEnv, Snapshot};

    #[derive(Serialize, Deserialize)]
    pub struct TaskRecord {
        pub command_hash: [u8; 32],
        pub declared_inputs: Vec<PathBuf>,
        pub inputs: Snapshot,
        pub outputs: Snapshot,
        pub env: RecordEnv,
    }

    #[derive(Serialize, Deserialize)]
    pub struct Database {
        pub version: u32,
        pub tasks: BTreeMap<PathBuf, TaskRecord>,
        pub envs: Vec<Vec<(String, String)>>,
    }

    impl From<Database> for super::Database {
        fn from(old: Database) -> Self {
            let tasks = old.tasks.into_iter().map(|(out, rec)| {
                let rec = super::TaskRecord {
                    command_hash: rec.command_hash,
                    declared_inputs: rec.declared_inputs,
                    inputs: rec.inputs.into(),
                    outputs: rec.outputs,
                    env: rec.env,
                };
                (out, rec)
            });
            super::Database {
                version: DB_VERSION,
                tasks: tasks.collect(),
                envs: old.envs,
                tools: BTreeMap::new(),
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
    let paths: Vec<&PathBuf> = paths.into_iter().collect();
    let states = hash_all(root, &paths);
    paths.into_iter().cloned().zip(states).collect()
}

/// Like [`states`], keyed as the planner looks files up.
pub fn current_states<'a>(root: &Path, paths: impl IntoIterator<Item = &'a OsStr>) -> States<'a> {
    let paths: Vec<&OsStr> = paths.into_iter().collect();
    let states = hash_all(root, &paths);
    paths.into_iter().zip(states).collect()
}

/// The state of each of `paths`, in their order, hashed on every core.
fn hash_all<P: AsRef<Path> + Sync>(root: &Path, paths: &[P]) -> Vec<FileState> {
    /// Fewer files than this are hashed on this thread alone: starting others
    /// would cost about what it saves.
    const SHARED_FROM: usize = 64;

    let threads = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    if threads == 1 || paths.len() < SHARED_FROM {
        return hash_serial(root, paths);
    }
    std::thread::scope(|scope| {
        // Every thread is started before any of them is waited for.
        let chunks: Vec<_> = paths
            .chunks(paths.len().div_ceil(threads))
            .map(|chunk| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || hash_serial(root, chunk))
                    .map_err(|_| chunk)
            })
            .collect();
        chunks
            .into_iter()
            .flat_map(|chunk| match chunk {
                Ok(thread) => thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                // The OS refused a thread, e.g. at a container's process limit.
                Err(chunk) => hash_serial(root, chunk),
            })
            .collect()
    })
}

/// The state of each of `paths`, in their order, hashed on this thread.
fn hash_serial<P: AsRef<Path>>(root: &Path, paths: &[P]) -> Vec<FileState> {
    paths
        .iter()
        .map(|p| file_state(&root.join(p)).unwrap_or(FileState::Missing))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_cache::{FileStamp, Xcode};

    fn record() -> TaskRecord {
        TaskRecord {
            command_hash: [7; 32],
            declared_inputs: vec![PathBuf::from("a.cpp")],
            inputs: Snapshot::from([(PathBuf::from("a.cpp"), FileState::Present([1; 32]))]).into(),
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
            inputs: rec.inputs.into(),
            outputs: rec.outputs,
            env: RecordEnv::Unknown,
        };
        assert_eq!(db.version, DB_VERSION);
        assert!(db.envs.is_empty());
        assert!(db.tools.is_empty());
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
    fn a_header_many_records_share_is_stored_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let headers: Snapshot = (0..300)
            .map(|n| {
                let header = format!("/usr/include/c++/15/bits/header_{n:03}.h");
                (PathBuf::from(header), FileState::Present([3; 32]))
            })
            .collect();
        let mut db = Database::new();
        for n in 0..100 {
            let mut inputs = headers.clone();
            inputs.insert(
                PathBuf::from(format!("src/{n:03}.cpp")),
                FileState::Present([4; 32]),
            );
            db.tasks.insert(
                PathBuf::from(format!("build/{n:03}.o")),
                TaskRecord {
                    inputs: inputs.into(),
                    ..record()
                },
            );
        }
        db.save(&path).unwrap();

        // The list once; then for each record at most 2 bytes per input (there
        // are under 2^14 table entries) and 200 bytes for all the rest,
        // including the entry for its own source. About 100 kB, where storing
        // the list in every record takes over 2 MB.
        let list = postcard::to_allocvec(&headers).unwrap().len();
        let bound = list + 100 * (301 * 2 + 200);
        let size = fs::read(&path).unwrap().len();
        assert!(bound < 100 * list / 10);
        assert!(size < bound, "{size} bytes, bound {bound}");
        assert_eq!(Database::load_or_empty(&path).tasks, db.tasks);
    }

    /// The version-2 `forge.db` for [`v2_record`] at `a.o`, written out by hand
    /// and checked against the code that wrote version 2, so it does not depend
    /// on the structs in [`v2`].
    fn v2_file() -> Vec<u8> {
        let mut bytes = vec![2, 1, 3, b'a', b'.', b'o'];
        bytes.extend([7; 32]);
        bytes.extend([1, 3, b'a', b'.', b'c']);
        bytes.extend([2, 3, b'a', b'.', b'c', 1]);
        bytes.extend([1; 32]);
        bytes.extend([3, b'a', b'.', b'h', 0]);
        bytes.extend([1, 3, b'a', b'.', b'o', 1]);
        bytes.extend([2; 32]);
        bytes.extend([2, 0]);
        bytes.extend([1, 1, 5]);
        bytes.extend(*b"CPATH");
        bytes.extend([2, b'/', b'a']);
        bytes
    }

    fn v2_record() -> v2::TaskRecord {
        let v1 = v1_record();
        v2::TaskRecord {
            command_hash: v1.command_hash,
            declared_inputs: v1.declared_inputs,
            inputs: v1.inputs,
            outputs: v1.outputs,
            env: RecordEnv::Entry(0),
        }
    }

    #[test]
    fn a_version_2_file_is_converted_and_saved_as_version_3() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let env = vars(&[("CPATH", "/a")]);
        let old = v2::Database {
            version: 2,
            tasks: BTreeMap::from([(PathBuf::from("a.o"), v2_record())]),
            envs: vec![env.clone()],
        };
        assert_eq!(postcard::to_allocvec(&old).unwrap(), v2_file());
        fs::write(&path, v2_file()).unwrap();

        let mut db = Database::load_or_empty(&path);
        let rec = v2_record();
        let converted = TaskRecord {
            command_hash: rec.command_hash,
            declared_inputs: rec.declared_inputs,
            inputs: rec.inputs.into(),
            outputs: rec.outputs,
            env: RecordEnv::Entry(0),
        };
        assert_eq!(db.version, DB_VERSION);
        assert_eq!(db.envs, std::slice::from_ref(&env));
        assert!(db.tools.is_empty());
        assert_eq!(
            db.tasks,
            BTreeMap::from([(PathBuf::from("a.o"), converted)])
        );

        db.save(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap()[0], 3);
        let loaded = Database::load_or_empty(&path);
        assert_eq!(loaded.tasks, db.tasks);
        assert_eq!(env_of(&loaded, "a.o"), Some(env.as_slice()));
    }

    #[test]
    fn a_cut_off_version_2_file_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let mut bytes = v2_file();
        bytes.truncate(bytes.len() - 1);
        assert!(decode(&bytes).is_err());
        fs::write(&path, bytes).unwrap();
        assert!(Database::load_or_empty(&path).tasks.is_empty());
    }

    /// The table of the database file at `path`.
    fn table(path: &Path) -> Vec<(PathBuf, FileState)> {
        let bytes = fs::read(path).unwrap();
        let disk: DiskDatabase = postcard::from_bytes(&bytes).unwrap();
        disk.files
            .into_iter()
            .map(|(file, state)| (file.into_owned(), state))
            .collect()
    }

    #[test]
    fn the_table_holds_each_state_in_use_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let old = (PathBuf::from("a.h"), FileState::Present([1; 32]));
        let new = (PathBuf::from("a.h"), FileState::Present([2; 32]));
        let gone = (PathBuf::from("b.h"), FileState::Missing);
        let with = |inputs: &[&(PathBuf, FileState)]| TaskRecord {
            inputs: Inputs::from(
                inputs
                    .iter()
                    .map(|&file| file.clone())
                    .collect::<Snapshot>(),
            ),
            ..record()
        };
        let mut db = Database::new();
        // inserted out of order: the table follows the records as they sort
        db.tasks.insert("c.o".into(), with(&[&old, &gone]));
        db.tasks.insert("a.o".into(), with(&[&old]));
        db.tasks.insert("b.o".into(), with(&[&new, &gone]));
        db.save(&path).unwrap();

        assert_eq!(table(&path), [old.clone(), new.clone(), gone.clone()]);
        assert_eq!(Database::load_or_empty(&path).tasks, db.tasks);

        // the last records using the old state and the missing header change
        db.tasks.insert("a.o".into(), with(&[&new]));
        db.tasks.insert("b.o".into(), with(&[&new]));
        db.tasks.remove(Path::new("c.o"));
        db.save(&path).unwrap();

        assert_eq!(table(&path), [new]);
        assert_eq!(Database::load_or_empty(&path).tasks, db.tasks);
    }

    #[test]
    fn a_loaded_path_is_held_once_however_many_records_name_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let with = |name: &str, state: u8| {
            let inputs = Snapshot::from([(PathBuf::from(name), FileState::Present([state; 32]))]);
            TaskRecord {
                inputs: inputs.into(),
                ..record()
            }
        };
        let mut db = Database::new();
        db.tasks.insert("a.o".into(), with("sys/a.h", 1));
        db.tasks.insert("b.o".into(), with("sys/a.h", 1));
        // another state of it, so another entry in the table
        db.tasks.insert("c.o".into(), with("sys/a.h", 2));
        // equal as a `Path`, but each record keeps its own spelling
        db.tasks.insert("d.o".into(), with("sys/./a.h", 1));
        db.save(&path).unwrap();

        let loaded = Database::load_or_empty(&path);
        let held = |out: &str| &loaded.tasks[Path::new(out)].inputs.0[0].0;
        assert!(Arc::ptr_eq(held("a.o"), held("b.o")));
        assert!(Arc::ptr_eq(held("a.o"), held("c.o")));
        assert_eq!(held("d.o").as_os_str(), "sys/./a.h");
    }

    #[test]
    fn an_input_index_outside_the_table_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let file = |inputs| {
            let rec = record();
            let disk = DiskDatabase {
                version: DB_VERSION,
                files: vec![(Cow::Borrowed(Path::new("a.h")), FileState::Missing)],
                tasks: BTreeMap::from([(
                    Cow::Borrowed(Path::new("a.o")),
                    DiskRecord {
                        command_hash: rec.command_hash,
                        declared_inputs: Cow::Owned(rec.declared_inputs),
                        inputs,
                        outputs: Cow::Owned(rec.outputs),
                        env: rec.env,
                    },
                )]),
                envs: Cow::Owned(Vec::new()),
                tools: Cow::Owned(BTreeMap::new()),
            };
            postcard::to_allocvec(&disk).unwrap()
        };
        assert!(decode(&file(vec![0])).is_ok());

        let bytes = file(vec![0, 1]);
        assert!(decode(&bytes).is_err());
        fs::write(&path, bytes).unwrap();
        assert!(Database::load_or_empty(&path).tasks.is_empty());
    }

    /// A macOS entry and one for another host, between them with every part a
    /// key can have.
    fn tool_entries() -> [(&'static str, ToolEntry); 2] {
        let stamp = |size, mtime_ns| FileStamp::Present { size, mtime_ns };
        let apple = ToolEntry {
            identity: "Apple clang version 17.0.0\nInstalledDir: /x/bin\n".to_string(),
            key: ToolKey {
                files: vec![
                    (PathBuf::from("/x/bin/clang"), stamp(u64::MAX, i128::MAX)),
                    (PathBuf::from("/x/bin/clang.cfg"), FileStamp::Missing),
                ],
                xcode: Some(Xcode {
                    developer_dir: Some("/Applications/Xcode.app".to_string()),
                    select_link: Some(PathBuf::from("/Library/Developer/CommandLineTools")),
                }),
            },
        };
        let gnu = ToolEntry {
            identity: "GNU ar 2.45".to_string(),
            key: ToolKey {
                // before 1970
                files: vec![(PathBuf::from("/usr/bin/ar"), stamp(1, -1))],
                xcode: None,
            },
        };
        [("cc", apple), ("ar", gnu)]
    }

    #[test]
    fn tool_entries_round_trip_and_stay_without_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let mut db = Database::new();
        assert_eq!(db.tool("cc"), None);
        for (program, entry) in tool_entries() {
            assert!(db.set_tool(program, entry));
        }
        // no record names a program: entries are kept whatever was built
        db.save(&path).unwrap();

        let loaded = Database::load_or_empty(&path);
        for (program, entry) in tool_entries() {
            assert_eq!(db.tool(program), Some(&entry));
            assert_eq!(loaded.tool(program), Some(&entry));
        }
        assert_eq!(loaded.tool("c++"), None);
    }

    #[test]
    fn setting_a_tool_entry_tells_whether_it_changed() {
        let [(_, first), (_, second)] = tool_entries();
        let mut db = Database::new();
        assert!(db.set_tool("cc", first.clone()));
        assert!(!db.set_tool("cc", first.clone()));
        assert!(db.set_tool("cc", second.clone()));
        assert_eq!(db.tool("cc"), Some(&second));
        // only the key differs: a touched binary that printed the same
        let touched = ToolEntry {
            identity: second.identity.clone(),
            ..first
        };
        assert!(db.set_tool("cc", touched.clone()));
        assert_eq!(db.tool("cc"), Some(&touched));
    }

    /// `forge.db` holds paths as Unicode, so a save would fail on any other.
    #[cfg(unix)]
    #[test]
    fn a_tool_key_that_cannot_be_written_is_not_stored() {
        use std::os::unix::ffi::OsStrExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let odd = PathBuf::from(OsStr::from_bytes(b"/opt/\xff/cc"));
        let [(_, apple), (_, gnu)] = tool_entries();
        let mut in_files = gnu.clone();
        in_files.key.files.push((odd.clone(), FileStamp::Missing));
        let mut in_xcode = apple;
        in_xcode.key.xcode.as_mut().unwrap().select_link = Some(odd);

        let mut db = Database::new();
        assert!(!db.set_tool("cc", in_files.clone()));
        assert!(!db.set_tool("c++", in_xcode));
        assert_eq!(db.tool("cc"), None);
        assert_eq!(db.tool("c++"), None);

        // an older entry is stale, so it goes, and that is a change
        assert!(db.set_tool("cc", gnu));
        assert!(db.set_tool("cc", in_files));
        assert_eq!(db.tool("cc"), None);
        db.save(&path).unwrap();
    }

    /// What `FORGE_DEBUG_DB` writes.
    #[test]
    fn a_database_with_tool_entries_is_written_as_json() {
        let mut db = Database::new();
        for (program, entry) in tool_entries() {
            db.set_tool(program, entry);
        }
        let text = serde_json::to_string_pretty(&db).unwrap();
        assert!(text.contains("\"GNU ar 2.45\""), "{text}");
        assert!(text.contains(&i128::MAX.to_string()), "{text}");
    }

    /// The layout of version 3 before it held tool identities.
    #[derive(Serialize)]
    struct DiskWithoutTools<'a> {
        version: u32,
        files: Vec<(&'a Path, FileState)>,
        tasks: BTreeMap<&'a Path, DiskRecord<'a>>,
        envs: Vec<Vec<(String, String)>>,
    }

    #[test]
    fn a_version_3_file_without_tool_entries_gives_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.db");
        let rec = record();
        let old = DiskWithoutTools {
            version: 3,
            files: vec![(Path::new("a.cpp"), FileState::Present([1; 32]))],
            tasks: BTreeMap::from([(
                Path::new("a.o"),
                DiskRecord {
                    command_hash: rec.command_hash,
                    declared_inputs: Cow::Owned(rec.declared_inputs),
                    inputs: vec![0],
                    outputs: Cow::Owned(rec.outputs),
                    env: RecordEnv::Entry(0),
                },
            )]),
            envs: vec![vars(&[("CPATH", "/a")])],
        };
        let mut bytes = postcard::to_allocvec(&old).unwrap();
        assert!(decode(&bytes).is_err());
        fs::write(&path, &bytes).unwrap();
        assert!(Database::load_or_empty(&path).tasks.is_empty());

        // all it lacks is the table: with an empty one it loads
        bytes.push(0);
        assert_eq!(decode(&bytes).unwrap().tasks.len(), 1);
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
    fn hashing_many_files_gives_what_hashing_each_alone_gives() {
        let dir = tempfile::tempdir().unwrap();
        // enough to be shared out among threads, and not a multiple of their count
        let paths: Vec<PathBuf> = (0..501)
            .map(|n| {
                let path = PathBuf::from(format!("f{n:03}"));
                let file = dir.path().join(&path);
                match n % 4 {
                    0 => fs::write(&file, format!("contents {n}")).unwrap(),
                    1 => fs::write(&file, b"").unwrap(),
                    // a directory: there, but it cannot be read as a file
                    2 => fs::create_dir(&file).unwrap(),
                    _ => {} // absent
                }
                path
            })
            .collect();
        let alone: Vec<FileState> = paths
            .iter()
            .map(|p| file_state(&dir.path().join(p)).unwrap_or(FileState::Missing))
            .collect();
        assert!(file_state(&dir.path().join("f002")).is_err());
        assert_eq!(alone[2], FileState::Missing);
        assert_ne!(alone[0], alone[4]);

        // what a chunk gets when no thread can be started for it
        let serial: Vec<FileState> = paths
            .chunks(100)
            .flat_map(|chunk| hash_serial(dir.path(), chunk))
            .collect();
        assert_eq!(serial, alone);

        let expected: Snapshot = paths.iter().cloned().zip(alone.clone()).collect();
        assert_eq!(states(dir.path(), &paths), expected);

        let current = current_states(dir.path(), paths.iter().map(|p| p.as_os_str()));
        assert_eq!(current.len(), paths.len());
        for (path, state) in paths.iter().zip(alone) {
            assert_eq!(current[path.as_os_str()], state, "{}", path.display());
        }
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
