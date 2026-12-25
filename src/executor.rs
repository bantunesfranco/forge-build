use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

use crate::interrupt::{self, ended_by_ctrl_c};

/// Formats filesystem paths for native command-line tools. `canonicalize`
/// returns Windows verbatim paths (`\\?\C:\...`), which many tools don't
/// accept even though the Windows APIs do.
pub fn path_arg(path: &Path) -> String {
    let path = path.to_string_lossy();
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.into_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Variables set on the child process on top of the inherited
    /// environment, in order. Part of the command hash: a changed value
    /// rebuilds the task.
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    /// The command as printed for humans: `KEY=value` pairs, then the program
    /// and its arguments. Without env this is just `program args...`.
    pub fn display(&self) -> String {
        let mut parts: Vec<String> = self.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        parts.push(self.program.clone());
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub code: Option<i32>,   // None = killed by a signal
    pub signal: Option<i32>, // the signal that killed it (Unix only)
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// Whether Ctrl-C ended the program.
    pub fn ended_by_ctrl_c(&self) -> bool {
        ended_by_ctrl_c(self.code, self.signal)
    }
}

/// The signal that ended a process (`None` on Windows, or if it exited).
pub(crate) fn exit_signal(status: ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal()
    }
    #[cfg(windows)]
    {
        let _ = status;
        None
    }
}

pub trait Executor {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome>;
}

pub struct ProcessExecutor;

impl Executor for ProcessExecutor {
    fn run(&self, spec: &CommandSpec) -> io::Result<Outcome> {
        let mut command = Command::new(&spec.program); // argument array, never a shell string
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .envs(spec.env.iter().map(|(k, v)| (k, v)));
        let out = interrupt::output(&mut command)?;
        Ok(Outcome {
            code: out.status.code(),
            signal: exit_signal(out.status),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(env: &[(&str, &str)]) -> CommandSpec {
        let (program, args) = if cfg!(windows) {
            ("cmd", vec!["/C", "echo %FORGE_TEST_ENV%"])
        } else {
            ("sh", vec!["-c", "printf %s \"$FORGE_TEST_ENV\""])
        };
        CommandSpec {
            program: program.into(),
            args: args.into_iter().map(String::from).collect(),
            cwd: PathBuf::from("."),
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn process_executor_passes_env_to_the_child() {
        let out = ProcessExecutor
            .run(&spec(&[("FORGE_TEST_ENV", "hello")]))
            .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.trim(), "hello");
    }

    #[test]
    fn later_env_entries_override_earlier_ones() {
        let out = ProcessExecutor
            .run(&spec(&[
                ("FORGE_TEST_ENV", "one"),
                ("FORGE_TEST_ENV", "two"),
            ]))
            .unwrap();
        assert_eq!(out.stdout.trim(), "two");
    }

    #[cfg(unix)]
    #[test]
    fn the_signal_that_ended_a_process_is_reported() {
        let mut s = spec(&[]);
        s.args = vec!["-c".into(), "kill -KILL $$".into()];
        let out = ProcessExecutor.run(&s).unwrap();
        assert_eq!((out.code, out.signal), (None, Some(9)));
        s.args = vec!["-c".into(), "exit 3".into()];
        let out = ProcessExecutor.run(&s).unwrap();
        assert_eq!((out.code, out.signal), (Some(3), None));
    }

    #[test]
    fn display_prefixes_env_and_is_unchanged_without_it() {
        let mut s = spec(&[]);
        s.program = "ar".into();
        s.args = vec!["crs".into(), "libx.a".into()];
        assert_eq!(s.display(), "ar crs libx.a");
        s.env = vec![("ZERO_AR_DATE".into(), "1".into())];
        assert_eq!(s.display(), "ZERO_AR_DATE=1 ar crs libx.a");
    }
}
