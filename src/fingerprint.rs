//! Command fingerprints: a stable hash of everything that determines what a
//! task's command produces.

use std::path::Path;

use crate::{
    config::vocab::Compiler,
    executor::{CommandSpec, Executor},
    platform::msvc_like_by_name,
};

/// Hashes the program, every argument (length-prefixed, so `["ab","c"]` and
/// `["a","bc"]` differ), the compiler identity and the environment.
///
/// The environment follows the arguments after a `u64::MAX` marker, which no
/// field can start with (a length that large is impossible), so env entries
/// can't be confused with arguments. An empty environment adds nothing, so
/// commands without env keep their existing hashes.
pub fn command_hash(spec: &CommandSpec, compiler_id: &str) -> [u8; 32] {
    fn field(h: &mut blake3::Hasher, bytes: &[u8]) {
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    let mut h = blake3::Hasher::new();
    field(&mut h, compiler_id.as_bytes());
    field(&mut h, spec.program.as_bytes());
    for arg in &spec.args {
        field(&mut h, arg.as_bytes());
    }
    if !spec.env.is_empty() {
        h.update(&u64::MAX.to_le_bytes());
        h.update(&(spec.env.len() as u64).to_le_bytes());
        for (key, value) in &spec.env {
            field(&mut h, key.as_bytes());
            field(&mut h, value.as_bytes());
        }
    }
    *h.finalize().as_bytes()
}

/// The compiler's name plus its `--version` output, so upgrading the
/// compiler invalidates every object. Run once per build, through the
/// `Executor`, so tests with a fake executor stay hermetic.
///
/// If the compiler cannot be run, the identity says so; the real compile
/// then fails with a proper error.
pub fn compiler_identity(exec: &dyn Executor, program: &str, cwd: &Path) -> String {
    // `cl` has no `--version`: `/Bv` prints its banner (version and the
    // host/target architecture) on stderr and exits with an error code.
    let is_cl = msvc_like_by_name(program) == Some(Compiler::Msvc);
    let probe = if is_cl { "/Bv" } else { "--version" };
    let spec = CommandSpec {
        program: program.to_string(),
        args: vec![probe.to_string()],
        cwd: cwd.to_path_buf(),
        env: vec![],
    };
    match exec.run(&spec) {
        Ok(o) if is_cl && !(o.stdout.is_empty() && o.stderr.is_empty()) => {
            format!("{program}\n{}\n{}", o.stdout, o.stderr)
        }
        Ok(o) if o.success() => format!("{program}\n{}", o.stdout),
        _ => format!("{program}\n<version unavailable>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::Outcome;
    use std::{io, path::PathBuf};

    fn spec(args: &[&str]) -> CommandSpec {
        CommandSpec {
            program: "clang++".into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            cwd: PathBuf::from("."),
            env: vec![],
        }
    }

    #[test]
    fn hash_is_deterministic() {
        assert_eq!(
            command_hash(&spec(&["-O2", "a"]), "id"),
            command_hash(&spec(&["-O2", "a"]), "id")
        );
    }

    #[test]
    fn hash_changes_with_args_and_compiler() {
        let base = command_hash(&spec(&["-O0", "a"]), "id");
        assert_ne!(base, command_hash(&spec(&["-O2", "a"]), "id"));
        assert_ne!(base, command_hash(&spec(&["-O0", "a"]), "other id"));
    }

    fn with_env(args: &[&str], env: &[(&str, &str)]) -> CommandSpec {
        CommandSpec {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..spec(args)
        }
    }

    #[test]
    fn empty_env_keeps_the_original_hash() {
        // the pre-env scheme: compiler id, program, then each argument
        let mut h = blake3::Hasher::new();
        for f in ["id", "clang++", "-O2", "a"] {
            h.update(&(f.len() as u64).to_le_bytes());
            h.update(f.as_bytes());
        }
        assert_eq!(
            command_hash(&spec(&["-O2", "a"]), "id"),
            *h.finalize().as_bytes()
        );
    }

    #[test]
    fn hash_changes_with_env() {
        let none = command_hash(&spec(&["a"]), "id");
        let one = command_hash(&with_env(&["a"], &[("ZERO_AR_DATE", "1")]), "id");
        let other = command_hash(&with_env(&["a"], &[("ZERO_AR_DATE", "0")]), "id");
        let renamed = command_hash(&with_env(&["a"], &[("OTHER", "1")]), "id");
        assert_ne!(none, one);
        assert_ne!(one, other);
        assert_ne!(one, renamed);
        assert_eq!(
            one,
            command_hash(&with_env(&["a"], &[("ZERO_AR_DATE", "1")]), "id")
        );
    }

    #[test]
    fn env_boundaries_and_order_matter() {
        assert_ne!(
            command_hash(&with_env(&["a"], &[("AB", "c")]), "id"),
            command_hash(&with_env(&["a"], &[("A", "bc")]), "id")
        );
        assert_ne!(
            command_hash(&with_env(&["a"], &[("A", "1"), ("B", "2")]), "id"),
            command_hash(&with_env(&["a"], &[("B", "2"), ("A", "1")]), "id")
        );
    }

    #[test]
    fn env_cannot_be_mistaken_for_arguments() {
        // arguments that spell out what an env entry would hash to
        let with_env = command_hash(&with_env(&["a"], &[("K", "V")]), "id");
        let as_args = command_hash(&spec(&["a", "K", "V"]), "id");
        assert_ne!(with_env, as_args);
    }

    #[test]
    fn argument_boundaries_matter() {
        assert_ne!(
            command_hash(&spec(&["ab", "c"]), "id"),
            command_hash(&spec(&["a", "bc"]), "id")
        );
    }

    struct Version(&'static str);
    impl Executor for Version {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            Ok(Outcome {
                code: Some(0),
                stdout: self.0.into(),
                stderr: String::new(),
            })
        }
    }
    struct Broken;
    impl Executor for Broken {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            Err(io::Error::new(io::ErrorKind::NotFound, "no such compiler"))
        }
    }

    #[test]
    fn identity_includes_version_output() {
        let a = compiler_identity(&Version("clang 17"), "clang++", Path::new("."));
        let b = compiler_identity(&Version("clang 18"), "clang++", Path::new("."));
        assert_ne!(a, b);
    }

    /// `cl /Bv`: banner on stderr, stdout empty, nonzero exit.
    struct Banner(&'static str);
    impl Executor for Banner {
        fn run(&self, _: &CommandSpec) -> io::Result<Outcome> {
            Ok(Outcome {
                code: Some(2),
                stdout: String::new(),
                stderr: self.0.into(),
            })
        }
    }

    #[test]
    fn cl_identity_comes_from_the_banner_on_stderr() {
        let x64 = compiler_identity(&Banner("Version 19.40 for x64"), "cl", Path::new("."));
        let x86 = compiler_identity(&Banner("Version 19.40 for x86"), "cl.exe", Path::new("."));
        assert!(!x64.contains("unavailable"), "{x64}");
        assert!(x64.contains("19.40 for x64"), "{x64}");
        assert_ne!(x64, x86);
    }

    #[test]
    fn identity_survives_a_missing_compiler() {
        assert!(compiler_identity(&Broken, "nope", Path::new(".")).contains("unavailable"));
    }
}
