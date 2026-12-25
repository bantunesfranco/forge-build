//! `forge run`, through the real binary: build, then run the program.
mod common;

use std::process::Output;

use common::{Fixture, exe, real_cxx};

const MANIFEST: &str = concat!(
    "[workspace]\nname = \"t\"\nversion = \"1\"\ncxx = \"17\"\n",
    "[lib.util]\nsources = [\"util.cpp\"]\n",
    "[bin.app]\nsources = [\"app.cpp\"]\ndeps = [\"util\"]\n",
);

/// Prints its arguments and whether `marker.txt` is in the working directory,
/// then exits with `util()`.
const APP: &str = concat!(
    "#include <cstdio>\n",
    "#include <fstream>\n",
    "int util();\n",
    "int main(int argc, char** argv) {\n",
    "  for (int i = 1; i < argc; i++) std::printf(\"arg=[%s]\\n\", argv[i]);\n",
    "  std::ifstream marker(\"marker.txt\");\n",
    "  std::printf(\"marker=%s\\n\", marker.good() ? \"yes\" : \"no\");\n",
    "  std::fprintf(stderr, \"program stderr\\n\");\n",
    "  return util();\n",
    "}\n",
);

fn fixture() -> Option<Fixture> {
    let cxx = real_cxx()?;
    let f = Fixture::with_toolchain(MANIFEST, &cxx, &cxx);
    f.write("app.cpp", APP);
    f.write("util.cpp", "int util() { return 7; }\n");
    Some(f)
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The lines the program printed, from the stdout of a run.
fn program_lines(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|l| l.starts_with("arg=") || l.starts_with("marker="))
        .collect()
}

#[test]
fn run_builds_then_runs_with_the_arguments_and_the_exit_code() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let out = f.forge(&["run", "app", "--", "a", "b c", "--flag"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(7), "{stdout}{stderr}");
    // stdout is the program's output and nothing else, though this run built;
    // the progress lines are on stderr
    assert_eq!(
        stdout.replace("\r\n", "\n"),
        "arg=[a]\narg=[b c]\narg=[--flag]\nmarker=no\n"
    );
    assert!(stderr.contains("Compiling"), "{stderr}");
    assert!(stderr.contains("Linking"), "{stderr}");
    // The notice goes to stderr before the program's own stderr.
    let path = ["build", "debug", "bin"]
        .iter()
        .collect::<std::path::PathBuf>()
        .join(exe("app"));
    let notice = format!("Running {}", path.display());
    let at = stderr
        .find(&notice)
        .unwrap_or_else(|| panic!("{notice}: {stderr}"));
    assert!(stderr[at..].contains("program stderr"), "{stderr}");
    // like build, it wrote the compilation database
    assert!(f.root.join("build/debug/compile_commands.json").exists());
}

#[test]
fn run_without_a_name_runs_the_only_bin_and_skips_an_up_to_date_build() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    assert_eq!(f.forge(&["run"]).status.code(), Some(7));
    let out = f.forge(&["run", "--", "x"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(7), "{stdout}{stderr}");
    assert_eq!(
        stdout.replace("\r\n", "\n"),
        "arg=[x]\nmarker=no\n",
        "{stderr}"
    );
    assert!(stderr.contains("Build is up to date"), "{stderr}");
    assert!(!stderr.contains("Compiling"), "{stderr}");
}

#[test]
fn the_program_runs_in_the_directory_forge_was_started_from() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    f.write("sub/marker.txt", "here");
    let out = f.forge_in(&f.root.join("sub"), &["run", "app"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(7), "{stdout}{stderr}");
    assert_eq!(program_lines(&stdout), ["marker=yes"], "{stdout}");
    // the build still went to the project root
    assert!(f.root.join("build/debug/bin").join(exe("app")).exists());
    assert!(!f.root.join("sub/build").exists());
}

#[test]
fn a_failed_build_does_not_run_the_program() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    // an older, working build exists: it must not be run either
    assert_eq!(f.forge(&["run"]).status.code(), Some(7));
    f.write("app.cpp", "int main() { this is not c++ }\n");
    let out = f.forge(&["run", "--", "x"]);
    let (stdout, stderr) = text(&out);
    assert!(!out.status.success());
    assert_ne!(out.status.code(), Some(7), "{stdout}{stderr}");
    assert!(program_lines(&stdout).is_empty(), "{stdout}");
    assert!(!stderr.contains("Running"), "{stderr}");
    assert!(stderr.contains("error:"), "{stderr}");
}

/// Counts its `SIGINT`s and, after the second, ends with a code of its own.
/// Its marks hold its process id. Gives up after 30 seconds.
#[cfg(unix)]
const HANDLES_CTRL_C: &str = concat!(
    "#include <csignal>\n",
    "#include <cstdio>\n",
    "#include <unistd.h>\n",
    "static volatile std::sig_atomic_t presses = 0;\n",
    "static void press(int) { presses = presses + 1; }\n",
    "static void mark(const char* name) {\n",
    "  std::FILE* file = std::fopen(name, \"w\");\n",
    "  std::fprintf(file, \"%ld\", static_cast<long>(getpid()));\n",
    "  std::fclose(file);\n",
    "}\n",
    "int main() {\n",
    "  std::signal(SIGINT, press);\n",
    "  mark(\"started\");\n",
    "  for (int i = 0, seen = 0; i < 600; i++) {\n",
    "    if (presses > seen) { seen = presses; mark(seen == 1 ? \"first\" : \"second\"); }\n",
    "    if (seen >= 2) return 42;\n",
    "    usleep(50000);\n",
    "  }\n",
    "  return 3;\n",
    "}\n",
);

/// Leaves `SIGINT` to its default, which ends it. Gives up after 30 seconds.
#[cfg(unix)]
const DIES_OF_CTRL_C: &str = concat!(
    "#include <cstdio>\n",
    "#include <unistd.h>\n",
    "int main() {\n",
    "  std::fclose(std::fopen(\"started\", \"w\"));\n",
    "  sleep(30);\n",
    "  return 3;\n",
    "}\n",
);

/// Who a `SIGINT` is sent to.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum To {
    /// The process group, as a terminal does for Ctrl-C.
    Group,
    /// The process `forge run` was started as, and no other.
    Forge,
}

/// Runs `forge run` in a process group of its own and sends a `SIGINT` each
/// time the program has made the next of `marks`. Returns the process id of
/// forge and what it ended with.
#[cfg(unix)]
fn run_and_press(f: &Fixture, to: To, marks: &[&str]) -> (u32, Output) {
    use std::{
        os::unix::process::CommandExt,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .current_dir(&f.root)
        .arg("--toolchain")
        .arg(f.root.join("toolchain.toml"))
        .arg("run")
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs between fork and exec, where only
    // async-signal-safe calls are allowed; `signal` is one. A test run that
    // ignores `SIGINT` would have forge ignore it too.
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGINT, libc::SIG_DFL) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut forge = command.spawn().unwrap();
    let pid = forge.id();
    let group = -(pid as i32);
    // SAFETY: `kill` takes plain integers; a negative pid is the group.
    let kill = |target, signal| unsafe { libc::kill(target, signal) };

    // the first mark waits for the build too
    let give_up = Instant::now() + Duration::from_secs(120);
    let wait_until = |done: &mut dyn FnMut() -> bool| {
        while !done() {
            if Instant::now() >= give_up {
                kill(group, libc::SIGKILL);
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    };
    for mark in marks {
        let mut ended = false;
        let there = wait_until(&mut || {
            ended = forge.try_wait().unwrap().is_some();
            ended || f.root.join(mark).exists()
        });
        if !there || ended {
            break;
        }
        let target = match to {
            To::Group => group,
            To::Forge => pid as i32,
        };
        assert_eq!(kill(target, libc::SIGINT), 0);
    }
    wait_until(&mut || forge.try_wait().unwrap().is_some());
    (pid, forge.wait_with_output().unwrap())
}

/// The program handles both presses and chooses how to end. It runs as the
/// process `forge run` was started as, so what it ends with is what a shell
/// sees, and a signal sent to that process alone reaches it.
#[cfg(unix)]
#[test]
fn the_program_takes_forges_place_and_gets_its_signals() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    f.write("app.cpp", HANDLES_CTRL_C);
    for to in [To::Group, To::Forge] {
        for mark in ["started", "first", "second"] {
            let _ = std::fs::remove_file(f.root.join(mark));
        }
        let (pid, out) = run_and_press(&f, to, &["started", "first"]);
        let (stdout, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(42), "{out:?} {stdout}{stderr}");
        let program = std::fs::read_to_string(f.root.join("second")).unwrap();
        assert_eq!(program, pid.to_string());
        assert!(!stderr.contains("interrupted"), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn a_program_that_ctrl_c_kills_is_seen_to_die_of_the_signal() {
    use std::os::unix::process::ExitStatusExt;
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    f.write("app.cpp", DIES_OF_CTRL_C);
    let (_, out) = run_and_press(&f, To::Group, &["started"]);
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.signal(), Some(2), "{out:?} {stdout}{stderr}");
    assert!(!stderr.contains("interrupted"), "{stderr}");
}

#[test]
fn run_names_the_bins_when_there_are_several() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    f.write(
        "project.toml",
        &format!("{MANIFEST}[bin.tool]\nsources = [\"app.cpp\"]\n"),
    );
    let out = f.forge(&["run"]);
    let (stdout, stderr) = text(&out);
    assert!(!out.status.success());
    assert!(
        stderr.contains("several bins: app, tool; name one: forge run <bin>"),
        "{stderr}"
    );
    // nothing was built
    assert!(!f.root.join("build").exists(), "{stdout}");
}

#[test]
fn run_refuses_a_lib() {
    let Some(f) = fixture() else {
        eprintln!("skipped: no C++ compiler");
        return;
    };
    let out = f.forge(&["run", "util"]);
    let (_, stderr) = text(&out);
    assert!(!out.status.success());
    assert!(stderr.contains("`util` is a lib, not a bin"), "{stderr}");
    assert!(!f.root.join("build").exists());
}
