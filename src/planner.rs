//! The planner: decides which tasks are out of date, and why.
//!
//! It is a pure function of the graph, a snapshot of the files, the saved
//! records, the current command hashes and the watched environment. It never
//! touches the disk or runs a process, so it is testable without a compiler.
//! `forge explain` prints its output without executing anything.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    ffi::OsStr,
    fmt,
    path::PathBuf,
};

use crate::{
    database::{Database, FileState, States, TaskRecord},
    graph::{Graph, Task, TaskId},
    watched_env,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirtyReason {
    /// Never built, or the previous build left no trustworthy record.
    NoRecord,
    CommandChanged,
    /// A watched environment variable differs from what the task ran with;
    /// `None` means unset.
    EnvChanged {
        name: String,
        old: Option<String>,
        new: Option<String>,
    },
    /// The task's declared inputs differ from last time (a source was added or removed).
    InputListChanged,
    /// A source or header differs from the recorded state.
    InputChanged(PathBuf),
    OutputMissing(PathBuf),
    OutputModified(PathBuf),
    /// An upstream task is being rebuilt, so this one must be too.
    InputRebuilt(PathBuf),
}

impl fmt::Display for DirtyReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DirtyReason::NoRecord => write!(f, "no previous build record"),
            DirtyReason::CommandChanged => write!(f, "command or compiler changed"),
            DirtyReason::EnvChanged { name, old, new } => write!(
                f,
                "{name} changed (was {}, now {})",
                shown(old.as_deref()),
                shown(new.as_deref())
            ),
            DirtyReason::InputListChanged => write!(f, "list of inputs changed"),
            DirtyReason::InputChanged(p) => write!(f, "{} changed", p.display()),
            DirtyReason::OutputMissing(p) => write!(f, "output missing: {}", p.display()),
            DirtyReason::OutputModified(p) => write!(f, "output modified: {}", p.display()),
            DirtyReason::InputRebuilt(p) => write!(
                f,
                "{} was rebuilt (skipped if it comes out unchanged)",
                p.display()
            ),
        }
    }
}

/// How a reason shows the value of a variable; `None` means unset. One that is
/// not valid Unicode is marked as such.
fn shown(value: Option<&str>) -> Cow<'_, str> {
    let Some(value) = value else {
        return "unset".into();
    };
    match watched_env::lossy(value) {
        Some(lossy) => format!("{} (not valid Unicode)", shortened(&lossy)).into(),
        None => shortened(value),
    }
}

/// A set value as shown. A long one (Windows `INCLUDE`) keeps only both ends.
fn shortened(value: &str) -> Cow<'_, str> {
    /// The longest value shown whole, and how much of each end a longer one keeps.
    const WHOLE: usize = 80;
    const END: usize = 38;

    if value.is_empty() {
        return "\"\"".into();
    }
    // counted in characters, so a cut never splits one
    let length = value.chars().count();
    if length <= WHOLE {
        return value.into();
    }
    let head: String = value.chars().take(END).collect();
    let tail: String = value.chars().skip(length - END).collect();
    format!("{head}…{tail}").into()
}

/// The first variable, by name, whose value differs between two lists of set
/// variables, as a reason. `None` if the lists are equal.
fn env_change(old: &[(String, String)], now: &[(String, String)]) -> Option<DirtyReason> {
    fn by_name(vars: &[(String, String)]) -> BTreeMap<&str, &str> {
        vars.iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }
    let (old, now) = (by_name(old), by_name(now));
    let name = old
        .keys()
        .chain(now.keys())
        .filter(|&name| old.get(name) != now.get(name))
        .min()?;
    Some(DirtyReason::EnvChanged {
        name: name.to_string(),
        old: old.get(name).map(|value| value.to_string()),
        new: now.get(name).map(|value| value.to_string()),
    })
}

/// Every path the planner needs a current state for, as spelled.
///
/// Borrowed and hashed as plain strings: a large project records each system
/// header once per compile, and cloning or comparing paths component by
/// component that often costs more than the rest of an up-to-date build.
pub fn tracked_paths<'a>(graph: &'a Graph, db: &'a Database) -> HashSet<&'a OsStr> {
    let mut paths = HashSet::new();
    for t in &graph.tasks {
        paths.extend(t.all_inputs().map(|p| p.as_os_str()));
        paths.extend(t.outputs.iter().map(|p| p.as_os_str()));
        if let Some(rec) = db.tasks.get(&t.outputs[0]) {
            paths.extend(rec.inputs.paths().map(|p| p.as_os_str()));
        }
    }
    paths
}

/// Returns the dirty tasks with a reason each. Anything not in the map is up to date.
///
/// `commands[i]` is the current command hash of `graph.tasks[i]`, and
/// `watched[i]` the set watched variables it covers, sorted by name. Tasks are
/// visited dependencies-first, so a task whose upstream is dirty is dirty
/// too, with no second propagation pass.
pub fn plan(
    graph: &Graph,
    snap: &States,
    db: &Database,
    commands: &[[u8; 32]],
    watched: &[Vec<(String, String)>],
) -> BTreeMap<TaskId, DirtyReason> {
    let mut dirty = BTreeMap::new();
    for &id in graph.order() {
        if let Some(reason) = reason_for(graph, id, snap, db, commands, watched, &dirty) {
            dirty.insert(id, reason);
        }
    }
    dirty
}

fn reason_for(
    graph: &Graph,
    id: TaskId,
    snap: &States,
    db: &Database,
    commands: &[[u8; 32]],
    watched: &[Vec<(String, String)>],
    dirty: &BTreeMap<TaskId, DirtyReason>,
) -> Option<DirtyReason> {
    let task = &graph.tasks[id];

    let Some(rec) = db.tasks.get(&task.outputs[0]) else {
        return Some(DirtyReason::NoRecord);
    };

    for &dep in graph.deps(id) {
        if dirty.contains_key(&dep) {
            return Some(DirtyReason::InputRebuilt(
                graph.tasks[dep].outputs[0].clone(),
            ));
        }
    }

    record_reason(task, rec, snap, &commands[id], db.env_of(rec), &watched[id])
}

/// Why `task` differs from its own saved `rec`, ignoring upstream tasks.
///
/// Checks, in order: command hash, outputs missing or modified, the declared
/// input list, then the recorded input contents. `None` means the record
/// still matches. It does not look at whether an upstream task is being
/// rebuilt: the build loop calls this right before launching a task that was
/// planned only for that reason (early cutoff), with a fresh snapshot.
///
/// The command hash covers the watched environment, so a difference there is
/// named: `old_env` is what the record ran with (`None` if unknown) and `env`
/// what the task would run with now.
///
/// `snap` must hold a current state for every path in `task.outputs` and
/// every path in `rec.inputs` (the declared inputs plus the discovered
/// headers). `task.all_inputs()` is covered too, because when the declared
/// list matches the record those paths are in `rec.inputs`. A path
/// absent from `snap` is treated as `Missing`, never as unchanged, so a
/// snapshot that is too small can only make the answer "dirty", not hide a
/// change. It must be complete for the answer `None` to be trustworthy.
pub fn record_reason(
    task: &Task,
    rec: &TaskRecord,
    snap: &States,
    command_hash: &[u8; 32],
    old_env: Option<&[(String, String)]>,
    env: &[(String, String)],
) -> Option<DirtyReason> {
    if rec.command_hash != *command_hash {
        let named = old_env.and_then(|old| env_change(old, env));
        return Some(named.unwrap_or(DirtyReason::CommandChanged));
    }

    for out in &task.outputs {
        let now = snap.get(out.as_os_str()).unwrap_or(&FileState::Missing);
        if *now == FileState::Missing {
            return Some(DirtyReason::OutputMissing(out.clone()));
        }
        if rec.outputs.get(out) != Some(now) {
            return Some(DirtyReason::OutputModified(out.clone()));
        }
    }

    if !rec.declared_inputs.iter().eq(task.all_inputs()) {
        return Some(DirtyReason::InputListChanged);
    }

    for (path, saved) in rec.inputs.iter() {
        let now = snap.get(path.as_os_str()).unwrap_or(&FileState::Missing);
        if *now != saved {
            return Some(DirtyReason::InputChanged(path.to_path_buf()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        database::{RecordEnv, Snapshot, TaskRecord},
        graph::{Task, TaskKind},
        lang::Lang,
    };

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }
    fn os(s: &str) -> &OsStr {
        OsStr::new(s)
    }
    fn h(b: u8) -> FileState {
        FileState::Present([b; 32])
    }

    struct Fx {
        graph: Graph,
        db: Database,
        snap: States<'static>,
        cmds: Vec<[u8; 32]>,
        envs: Vec<Vec<(String, String)>>,
    }

    /// a.cpp (+ a.hpp) -> a.o, a.o.d -> app. Task 0 = compile, task 1 = link.
    /// Everything matches the saved records.
    fn fx() -> Fx {
        let graph = Graph::new(vec![
            Task {
                kind: TaskKind::Compile,
                target: 0,
                lang: Lang::Cxx,
                inputs: vec![p("a.cpp")],
                implicit_inputs: vec![],
                outputs: vec![p("a.o"), p("a.o.d")],
            },
            Task {
                kind: TaskKind::Link,
                target: 0,
                lang: Lang::Cxx,
                inputs: vec![p("a.o")],
                implicit_inputs: vec![],
                outputs: vec![p("app")],
            },
        ])
        .unwrap();

        let mut db = Database::new();
        db.tasks.insert(
            p("a.o"),
            TaskRecord {
                command_hash: [1; 32],
                declared_inputs: vec![p("a.cpp")],
                inputs: Snapshot::from([(p("a.cpp"), h(1)), (p("a.hpp"), h(2))]).into(),
                outputs: Snapshot::from([(p("a.o"), h(3)), (p("a.o.d"), h(4))]),
                env: RecordEnv::None,
            },
        );
        db.tasks.insert(
            p("app"),
            TaskRecord {
                command_hash: [2; 32],
                declared_inputs: vec![p("a.o")],
                inputs: Snapshot::from([(p("a.o"), h(3))]).into(),
                outputs: Snapshot::from([(p("app"), h(5))]),
                env: RecordEnv::None,
            },
        );
        let snap = States::from([
            (os("a.cpp"), h(1)),
            (os("a.hpp"), h(2)),
            (os("a.o"), h(3)),
            (os("a.o.d"), h(4)),
            (os("app"), h(5)),
        ]);
        Fx {
            graph,
            db,
            snap,
            cmds: vec![[1; 32], [2; 32]],
            envs: vec![Vec::new(); 2],
        }
    }

    fn run(f: &Fx) -> BTreeMap<TaskId, DirtyReason> {
        plan(&f.graph, &f.snap, &f.db, &f.cmds, &f.envs)
    }

    #[test]
    fn everything_matching_is_clean() {
        assert!(run(&fx()).is_empty());
    }

    #[test]
    fn empty_database_rebuilds_everything() {
        let mut f = fx();
        f.db = Database::new();
        let r = run(&f);
        assert_eq!(r[&0], DirtyReason::NoRecord);
        assert_eq!(r[&1], DirtyReason::NoRecord);
    }

    #[test]
    fn changed_header_rebuilds_the_unit_and_relinks() {
        let mut f = fx();
        f.snap.insert(os("a.hpp"), h(9));
        let r = run(&f);
        assert_eq!(r[&0], DirtyReason::InputChanged(p("a.hpp")));
        assert_eq!(r[&1], DirtyReason::InputRebuilt(p("a.o")));
    }

    #[test]
    fn changed_source_is_reported_by_name() {
        let mut f = fx();
        f.snap.insert(os("a.cpp"), h(7));
        assert_eq!(run(&f)[&0], DirtyReason::InputChanged(p("a.cpp")));
    }

    #[test]
    fn deleted_header_counts_as_changed() {
        let mut f = fx();
        f.snap.remove(os("a.hpp"));
        assert_eq!(run(&f)[&0], DirtyReason::InputChanged(p("a.hpp")));
    }

    #[test]
    fn deleted_object_is_recreated_and_relinks() {
        let mut f = fx();
        f.snap.insert(os("a.o"), FileState::Missing);
        let r = run(&f);
        assert_eq!(r[&0], DirtyReason::OutputMissing(p("a.o")));
        assert_eq!(r[&1], DirtyReason::InputRebuilt(p("a.o")));
    }

    #[test]
    fn missing_depfile_is_an_output_problem_too() {
        let mut f = fx();
        f.snap.remove(os("a.o.d"));
        assert_eq!(run(&f)[&0], DirtyReason::OutputMissing(p("a.o.d")));
    }

    #[test]
    fn tampered_output_is_rebuilt() {
        let mut f = fx();
        f.snap.insert(os("a.o"), h(8));
        assert_eq!(run(&f)[&0], DirtyReason::OutputModified(p("a.o")));
    }

    #[test]
    fn changed_command_rebuilds() {
        let mut f = fx();
        f.cmds[0] = [9; 32];
        let r = run(&f);
        assert_eq!(r[&0], DirtyReason::CommandChanged);
        assert_eq!(r[&1], DirtyReason::InputRebuilt(p("a.o")));
    }

    #[test]
    fn changed_link_command_relinks_only() {
        let mut f = fx();
        f.cmds[1] = [9; 32];
        let r = run(&f);
        assert!(!r.contains_key(&0));
        assert_eq!(r[&1], DirtyReason::CommandChanged);
    }

    #[test]
    fn changed_input_list_rebuilds() {
        let mut f = fx();
        f.db.tasks
            .get_mut(Path::new("a.o"))
            .unwrap()
            .declared_inputs = vec![p("old.cpp")];
        assert_eq!(run(&f)[&0], DirtyReason::InputListChanged);
    }

    #[test]
    fn tracked_paths_cover_declared_recorded_and_outputs() {
        let f = fx();
        let paths = tracked_paths(&f.graph, &f.db);
        for want in ["a.cpp", "a.hpp", "a.o", "a.o.d", "app"] {
            assert!(paths.contains(os(want)), "{want}");
        }
    }

    use std::path::Path;

    fn rr(f: &Fx, id: TaskId) -> Option<DirtyReason> {
        let task = &f.graph.tasks[id];
        let rec = &f.db.tasks[&task.outputs[0]];
        let old_env = f.db.env_of(rec);
        record_reason(task, rec, &f.snap, &f.cmds[id], old_env, &f.envs[id])
    }

    #[test]
    fn record_reason_matching_record_is_none() {
        let f = fx();
        assert_eq!(rr(&f, 0), None);
        assert_eq!(rr(&f, 1), None);
    }

    #[test]
    fn record_reason_command_changed() {
        let mut f = fx();
        f.cmds[0] = [9; 32];
        assert_eq!(rr(&f, 0), Some(DirtyReason::CommandChanged));
    }

    #[test]
    fn record_reason_output_missing_and_modified() {
        let mut f = fx();
        f.snap.remove(os("a.o.d"));
        assert_eq!(rr(&f, 0), Some(DirtyReason::OutputMissing(p("a.o.d"))));
        f.snap.insert(os("a.o.d"), h(4));
        f.snap.insert(os("a.o"), h(8));
        assert_eq!(rr(&f, 0), Some(DirtyReason::OutputModified(p("a.o"))));
    }

    #[test]
    fn record_reason_input_list_changed() {
        let mut f = fx();
        f.db.tasks
            .get_mut(Path::new("a.o"))
            .unwrap()
            .declared_inputs = vec![p("old.cpp")];
        assert_eq!(rr(&f, 0), Some(DirtyReason::InputListChanged));
    }

    #[test]
    fn record_reason_input_changed_or_absent_from_snapshot() {
        let mut f = fx();
        f.snap.insert(os("a.hpp"), h(9));
        assert_eq!(rr(&f, 0), Some(DirtyReason::InputChanged(p("a.hpp"))));
        // A path missing from the snapshot is never treated as unchanged.
        f.snap.remove(os("a.hpp"));
        assert_eq!(rr(&f, 0), Some(DirtyReason::InputChanged(p("a.hpp"))));
    }

    #[test]
    fn record_reason_ignores_upstream_rebuilds() {
        // The link is planned only because a.o is rebuilt, but its own inputs
        // match its record (the early-cutoff case): record_reason says clean.
        let mut f = fx();
        f.snap.insert(os("a.hpp"), h(9));
        let r = run(&f);
        assert_eq!(r[&1], DirtyReason::InputRebuilt(p("a.o")));
        assert_eq!(rr(&f, 1), None);
    }

    #[test]
    fn record_reason_sees_changed_upstream_output() {
        // Once the compile actually produced a different a.o, the link differs.
        let mut f = fx();
        f.snap.insert(os("a.o"), h(8));
        assert_eq!(rr(&f, 1), Some(DirtyReason::InputChanged(p("a.o"))));
    }

    #[test]
    fn input_rebuilt_display_mentions_cutoff() {
        assert_eq!(
            DirtyReason::InputRebuilt(p("a.o")).to_string(),
            "a.o was rebuilt (skipped if it comes out unchanged)"
        );
    }

    #[test]
    fn an_unrecorded_environment_is_never_blamed() {
        let mut f = fx();
        f.db.tasks.get_mut(Path::new("a.o")).unwrap().env = RecordEnv::Unknown;
        f.envs[0] = vec![("CPATH".to_string(), "/x".to_string())];
        f.cmds[0] = [9; 32];
        assert_eq!(run(&f)[&0], DirtyReason::CommandChanged);
    }

    fn env_reason(old: Option<&str>, new: Option<&str>) -> String {
        DirtyReason::EnvChanged {
            name: "CPATH".to_string(),
            old: old.map(str::to_string),
            new: new.map(str::to_string),
        }
        .to_string()
    }

    #[test]
    fn env_changed_display_shows_unset_and_empty_values() {
        assert_eq!(
            env_reason(Some("/opt/a/include"), Some("/opt/b/include")),
            "CPATH changed (was /opt/a/include, now /opt/b/include)"
        );
        assert_eq!(
            env_reason(None, Some("/x")),
            "CPATH changed (was unset, now /x)"
        );
        assert_eq!(
            env_reason(Some(""), None),
            "CPATH changed (was \"\", now unset)"
        );
    }

    // The stored form of a value that is not Unicode: a NUL, then its bytes.
    #[cfg(unix)]
    #[test]
    fn env_changed_display_marks_values_that_are_not_unicode() {
        assert_eq!(
            env_reason(Some("\u{0}2f696e63ff"), Some("/inc\u{fffd}")),
            "CPATH changed (was /inc\u{fffd} (not valid Unicode), now /inc\u{fffd})"
        );
        let long = format!("\u{0}{}ff", "61".repeat(100));
        let short = format!("{}…{}\u{fffd}", "a".repeat(38), "a".repeat(37));
        assert_eq!(
            env_reason(None, Some(&long)),
            format!("CPATH changed (was unset, now {short} (not valid Unicode))")
        );
    }

    #[test]
    fn env_changed_display_shortens_long_values_in_the_middle() {
        // 80 characters are shown whole, however many bytes they take
        let whole = "é".repeat(80);
        assert_eq!(
            env_reason(Some(&whole), None),
            format!("CPATH changed (was {whole}, now unset)")
        );
        let long = format!("{}-middle-{}", "é".repeat(38), "ü".repeat(38));
        assert_eq!(long.chars().count(), 84);
        let short = format!("{}…{}", "é".repeat(38), "ü".repeat(38));
        assert_eq!(
            env_reason(None, Some(&long)),
            format!("CPATH changed (was unset, now {short})")
        );
    }
}
