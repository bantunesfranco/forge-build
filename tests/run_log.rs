//! The run log through its public API: one directory per run under
//! `<build dir>/logs/`, the newest five kept, and a log that cannot be
//! written never gets in the way.

use std::{
    fs,
    path::{Path, PathBuf},
};

use forge_build::run_log::{RunHeader, RunLog, TimingKind, TimingResult, TimingRow};

fn header() -> RunHeader {
    RunHeader::new("forge build --release", "release", "linux-x86_64")
}

fn run_dirs(build_dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(build_dir.join("logs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn row(name: &str) -> TimingRow {
    TimingRow {
        start_ms: 12,
        duration_ms: 345,
        kind: TimingKind::Compile,
        name: name.to_string(),
        result: TimingResult::Ok,
    }
}

#[test]
fn creates_a_timestamped_directory_with_both_files() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());

    let dir = log.dir().unwrap().to_path_buf();
    assert_eq!(dir.parent().unwrap(), tmp.path().join("logs"));
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    // 20261223T190512Z, possibly followed by -N.
    let stamp: String = name.chars().take(16).collect();
    assert_eq!(stamp.len(), 16);
    assert_eq!(stamp.as_bytes()[8], b'T');
    assert_eq!(stamp.as_bytes()[15], b'Z');
    assert!(dir.join("build.log").is_file());
    assert!(dir.join("timings.tsv").is_file());
    assert_eq!(log.build_log_path().unwrap(), dir.join("build.log"));
}

#[test]
fn build_log_starts_with_the_header_then_the_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    log.entry("== Compiling a.o (0.10s, ok)\n$ cc -c a.c\n");
    log.entry("== Linking app (0.20s, ok)");

    let text = fs::read_to_string(log.build_log_path().unwrap()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("forge "), "{text}");
    assert!(lines[0].contains(env!("CARGO_PKG_VERSION")), "{text}");
    assert!(text.contains("forge build --release"), "{text}");
    assert!(text.contains("release"), "{text}");
    assert!(text.contains("linux-x86_64"), "{text}");
    let first = text.find("== Compiling a.o").unwrap();
    let second = text.find("== Linking app").unwrap();
    assert!(text.find("linux-x86_64").unwrap() < first);
    assert!(first < second);
    assert!(text.ends_with('\n'), "an entry always ends with a newline");
}

#[test]
fn timings_have_a_header_and_escaped_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    log.timing(row("src/a.o"));
    log.timing(TimingRow {
        kind: TimingKind::CmakeConfigure,
        result: TimingResult::Cached,
        ..row("odd\tname\nwith\r\nbreaks")
    });

    let dir = log.dir().unwrap();
    let text = fs::read_to_string(dir.join("timings.tsv")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text:?}");
    assert_eq!(lines[0], "start_ms\tduration_ms\tkind\tname\tresult");
    assert_eq!(lines[1], "12\t345\tcompile\tsrc/a.o\tok");
    assert_eq!(
        lines[2],
        "12\t345\tcmake-configure\todd\\tname\\nwith\\r\\nbreaks\tcached"
    );
    for line in &lines {
        assert_eq!(line.split('\t').count(), 5, "{line:?}");
    }
}

#[test]
fn every_kind_and_result_has_its_documented_spelling() {
    let kinds = [
        (TimingKind::Compile, "compile"),
        (TimingKind::Archive, "archive"),
        (TimingKind::Link, "link"),
        (TimingKind::Copy, "copy"),
        (TimingKind::CmakeConfigure, "cmake-configure"),
        (TimingKind::CmakeBuild, "cmake-build"),
        (TimingKind::Probe, "probe"),
        (TimingKind::Test, "test"),
    ];
    for (kind, text) in kinds {
        assert_eq!(kind.as_str(), text);
    }
    let results = [
        (TimingResult::Ok, "ok"),
        (TimingResult::Failed, "failed"),
        (TimingResult::Cutoff, "cutoff"),
        (TimingResult::Cached, "cached"),
        (TimingResult::Interrupted, "interrupted"),
    ];
    for (result, text) in results {
        assert_eq!(result.as_str(), text);
    }
}

#[test]
fn rows_are_on_disk_as_soon_as_they_are_written() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    log.timing(row("x.o"));
    log.entry("== Compiling x.o");
    // `log` is still alive and nothing was flushed by hand.
    let dir = log.dir().unwrap();
    assert!(
        fs::read_to_string(dir.join("timings.tsv"))
            .unwrap()
            .contains("x.o")
    );
    assert!(
        fs::read_to_string(dir.join("build.log"))
            .unwrap()
            .contains("== Compiling x.o")
    );
}

#[test]
fn elapsed_ms_grows() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    let a = log.elapsed_ms();
    std::thread::sleep(std::time::Duration::from_millis(15));
    assert!(log.elapsed_ms() >= a + 10);
}

#[test]
fn dependency_output_is_written_whole_under_deps_with_a_safe_name() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());

    let path = log
        .dep_output("glfw", "configure", "$ cmake ..\nconfiguring\n")
        .unwrap();
    assert_eq!(
        path,
        log.dir().unwrap().join("deps").join("glfw-configure.log")
    );
    assert_eq!(path, log.dep_log_path("glfw", "configure").unwrap());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "$ cmake ..\nconfiguring\n"
    );
    assert_eq!(
        log.dep_log_name("glfw", "configure"),
        "deps/glfw-configure.log"
    );

    // The same step again replaces the file.
    log.dep_output("glfw", "configure", "second").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "second");

    // A name that tries to leave the directory stays inside it.
    log.dep_output("../../etc/pa ss:wd", "build", "x").unwrap();
    let deps = log.dir().unwrap().join("deps");
    let mut found: Vec<String> = fs::read_dir(&deps)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|f| f.ends_with(".log")));
    assert!(found.iter().all(|f| !f.contains('/') && !f.contains('\\')));
    assert!(
        found.iter().any(|f| f.contains("etc_pa_ss_wd")),
        "{found:?}"
    );
}

#[test]
fn a_failed_dependency_step_is_remembered_for_the_note() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    assert_eq!(log.failed_step_log(), None);
    let path = log.dep_output("zlib", "build", "boom").unwrap();
    log.note_failed_step("zlib", "build");
    assert_eq!(log.failed_step_log(), Some(path));

    // A log that is off points nowhere.
    let off = RunLog::disabled();
    off.note_failed_step("zlib", "build");
    assert_eq!(off.failed_step_log(), None);
}

#[test]
fn a_step_that_failed_before_the_log_was_attached_names_its_file_afterwards() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::pending();
    log.dep_output("zlib", "probe", "boom");
    log.note_failed_step("zlib", "probe");
    assert_eq!(log.failed_step_log(), None, "no run directory yet");

    log.attach(tmp.path(), header());
    let path = log.failed_step_log().unwrap();
    assert_eq!(path, log.dir().unwrap().join("deps").join("zlib-probe.log"));
    assert_eq!(fs::read_to_string(path).unwrap(), "boom");
}

#[test]
fn keeps_the_newest_five_run_directories_and_nothing_else_is_touched() {
    let tmp = tempfile::tempdir().unwrap();
    let logs = tmp.path().join("logs");
    for name in [
        "20200101T000001Z",
        "20200101T000002Z",
        "20200101T000003Z",
        "20200101T000004Z",
        "20200101T000005Z",
        "20200101T000006Z",
        "20200101T000006Z-2",
        "20200101T000006Z-9",
        "20200101T000006Z-10",
        // Not run directories: left alone however old they look.
        "notes",
        "20200101T000000",
        "2020-01-01",
        "20200101T000000Z-x",
    ] {
        fs::create_dir_all(logs.join(name).join("deps")).unwrap();
    }
    fs::write(logs.join("20190101T000000Z"), "a file, not a run").unwrap();

    let log = RunLog::start(tmp.path(), header());
    let new_name = log
        .dir()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Exactly the new run plus the four greatest old names (`-10` is after
    // `-9`, so all four same-second runs stay and `...05Z` goes), and
    // everything that is not a run directory.
    let mut expected = vec![
        "20200101T000006Z",
        "20200101T000006Z-2",
        "20200101T000006Z-9",
        "20200101T000006Z-10",
        new_name.as_str(),
        "20190101T000000Z",
        "notes",
        "20200101T000000",
        "2020-01-01",
        "20200101T000000Z-x",
    ];
    expected.sort();
    let left = run_dirs(tmp.path());
    assert_eq!(
        left.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        expected
    );
    for kept in [
        "notes",
        "20200101T000000",
        "2020-01-01",
        "20200101T000000Z-x",
    ] {
        assert!(logs.join(kept).is_dir(), "{kept} must be left alone");
    }
    assert!(logs.join("20190101T000000Z").is_file());
}

#[test]
fn concurrent_starts_never_share_a_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let base: PathBuf = tmp.path().to_path_buf();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let base = base.clone();
            std::thread::spawn(move || {
                let log = RunLog::start(&base, header());
                log.dir().unwrap().to_path_buf()
            })
        })
        .collect();
    let mut dirs: Vec<PathBuf> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    dirs.sort();
    dirs.dedup();
    assert_eq!(dirs.len(), 4);
}

#[test]
fn a_run_log_can_be_shared_between_threads() {
    fn assert_sync<T: Sync + Send>() {}
    assert_sync::<RunLog>();

    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    std::thread::scope(|s| {
        for i in 0..4 {
            let log = &log;
            s.spawn(move || {
                for j in 0..10 {
                    log.timing(row(&format!("t{i}-{j}")));
                }
            });
        }
    });
    let text = fs::read_to_string(log.dir().unwrap().join("timings.tsv")).unwrap();
    assert_eq!(text.lines().count(), 41);
}

#[test]
fn a_directory_that_cannot_be_created_disables_the_log() {
    let tmp = tempfile::tempdir().unwrap();
    // `logs` is a file, so no run directory can be made below it.
    fs::write(tmp.path().join("logs"), "in the way").unwrap();

    let log = RunLog::start(tmp.path(), header());
    assert!(log.dir().is_none());
    assert!(log.build_log_path().is_none());
    // Nothing panics and nothing is returned as an error.
    log.entry("ignored");
    log.timing(row("ignored"));
    assert!(log.dep_output("zlib", "probe", "x").is_none());
    assert!(log.dep_log_path("zlib", "probe").is_none());
}

#[test]
fn a_disabled_log_does_nothing() {
    let log = RunLog::disabled();
    log.entry("x");
    log.timing(row("x"));
    assert!(log.dir().is_none());
    assert!(log.dep_output("a", "b", "x").is_none());
    let _ = log.elapsed_ms();
}

#[test]
fn a_named_file_collects_appended_text_in_the_run_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    log.append_file("test.log", "PASS a\n");
    log.append_file("test.log", "PASS b\n");
    let text = fs::read_to_string(log.dir().unwrap().join("test.log")).unwrap();
    assert_eq!(text, "PASS a\nPASS b\n");

    // Other files in the directory are not touched.
    let build = fs::read_to_string(log.build_log_path().unwrap()).unwrap();
    assert!(!build.contains("PASS"), "{build}");
}

#[test]
fn a_named_file_that_cannot_be_written_turns_the_log_off() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::start(tmp.path(), header());
    // A directory is in the way of the file.
    fs::create_dir(log.dir().unwrap().join("test.log")).unwrap();
    log.append_file("test.log", "PASS a\n");
    assert!(log.dir().is_none());
    assert!(log.build_log_path().is_none());
}

#[test]
fn a_disabled_log_ignores_named_files() {
    RunLog::disabled().append_file("test.log", "x");
}

fn lines_of(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn a_pending_log_keeps_what_it_is_given_until_it_is_attached() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::pending();
    log.entry("== probe zlib (0.10s, ok) -> deps/zlib-probe.log");
    log.timing(TimingRow {
        kind: TimingKind::Probe,
        ..row("zlib")
    });
    assert!(
        log.dep_output("zlib", "probe", "$ pkg-config --exists zlib\n")
            .is_none()
    );
    log.append_file("extra.log", "early\n");

    // Nothing exists yet, and nothing points at a log.
    assert!(log.dir().is_none());
    assert!(log.build_log_path().is_none());
    assert!(!tmp.path().join("logs").exists());

    log.attach(tmp.path(), header());
    log.entry("== Compiling a.o (0.20s, ok)");
    log.timing(row("a.o"));
    log.append_file("extra.log", "late\n");

    let dir = log.dir().unwrap().to_path_buf();
    // The header first, then the buffered entry, then the one written after.
    let build = lines_of(&dir.join("build.log"));
    let probe = build
        .iter()
        .position(|l| l.starts_with("== probe zlib"))
        .unwrap();
    let compile = build
        .iter()
        .position(|l| l.starts_with("== Compiling a.o"))
        .unwrap();
    assert!(build[0].starts_with("forge "), "{build:?}");
    assert!(build.iter().position(|l| l.starts_with("target:")).unwrap() < probe);
    assert!(probe < compile, "{build:?}");

    let rows = lines_of(&dir.join("timings.tsv"));
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0], "start_ms\tduration_ms\tkind\tname\tresult");
    assert!(rows[1].ends_with("\tprobe\tzlib\tok"), "{rows:?}");
    assert!(rows[2].ends_with("\tcompile\ta.o\tok"), "{rows:?}");

    assert_eq!(
        fs::read_to_string(dir.join("deps").join("zlib-probe.log")).unwrap(),
        "$ pkg-config --exists zlib\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("extra.log")).unwrap(),
        "early\nlate\n"
    );
}

#[test]
fn the_clock_of_a_pending_log_runs_from_its_creation() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::pending();
    std::thread::sleep(std::time::Duration::from_millis(25));
    let before = log.elapsed_ms();
    assert!(before >= 20, "{before}");
    log.attach(tmp.path(), header());
    // Attaching does not start the clock again.
    assert!(log.elapsed_ms() >= before);
}

#[test]
fn a_pending_log_that_is_never_attached_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let log = RunLog::pending();
        log.entry("x");
        log.timing(row("x"));
        log.dep_output("zlib", "probe", "x");
    }
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn attaching_twice_or_to_a_disabled_log_makes_nothing_more() {
    let tmp = tempfile::tempdir().unwrap();
    let log = RunLog::pending();
    log.attach(tmp.path(), header());
    let dir = log.dir().unwrap().to_path_buf();
    log.attach(tmp.path(), header());
    assert_eq!(log.dir().unwrap(), dir);
    assert_eq!(run_dirs(tmp.path()).len(), 1);

    let off = tempfile::tempdir().unwrap();
    let disabled = RunLog::disabled();
    disabled.entry("x");
    disabled.attach(off.path(), header());
    assert!(disabled.dir().is_none());
    assert_eq!(fs::read_dir(off.path()).unwrap().count(), 0);
}

#[test]
fn a_pending_log_that_cannot_be_attached_turns_into_a_no_op() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("logs"), "in the way").unwrap();
    let log = RunLog::pending();
    log.entry("buffered");
    log.attach(tmp.path(), header());
    assert!(log.dir().is_none());
    log.entry("after");
    assert!(log.dep_output("zlib", "probe", "x").is_none());
}

#[test]
fn entries_from_other_threads_while_attaching_are_neither_lost_nor_repeated() {
    for _ in 0..20 {
        let tmp = tempfile::tempdir().unwrap();
        let log = RunLog::pending();
        std::thread::scope(|s| {
            for i in 0..4 {
                let log = &log;
                s.spawn(move || {
                    for j in 0..25 {
                        log.entry(&format!("entry {i}-{j}"));
                    }
                });
            }
            log.attach(tmp.path(), header());
        });
        let build = lines_of(&log.build_log_path().unwrap());
        for i in 0..4 {
            // Each thread's entries are in the order it wrote them.
            let mine: Vec<&String> = build
                .iter()
                .filter(|l| l.starts_with(&format!("entry {i}-")))
                .collect();
            let want: Vec<String> = (0..25).map(|j| format!("entry {i}-{j}")).collect();
            assert_eq!(mine, want.iter().collect::<Vec<_>>());
        }
    }
}
