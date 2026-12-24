//! Command fingerprints: a stable hash of everything that determines what a
//! task's command produces.

use std::path::Path;

use crate::{
    config::vocab::Compiler,
    executor::{CommandSpec, Executor},
    platform::msvc_like_by_name,
};

/// Marks where `CommandSpec.env` starts in the hashed bytes. No field can start
/// with it or with [`WATCHED_ENV`]: a length that large is impossible.
const COMMAND_ENV: u64 = u64::MAX;
/// Marks where the watched variables start.
const WATCHED_ENV: u64 = u64::MAX - 1;

/// Hashes the program, every argument (length-prefixed, so `["ab","c"]` and
/// `["a","bc"]` differ), the compiler identity and the environment.
///
/// The environment follows the arguments after a marker, so env entries can't
/// be confused with arguments. An empty environment adds nothing, so commands
/// without env keep their existing hashes.
pub fn command_hash(spec: &CommandSpec, compiler_id: &str) -> [u8; 32] {
    command_hash_with_env(spec, compiler_id, &[])
}

/// [`command_hash`] of a task that runs under the `watched` variables: those of
/// forge's own environment that change what the tool does, sorted by name.
///
/// They come last, after their own marker, apart from the variables forge sets
/// (`CommandSpec.env`). With none set this is exactly [`command_hash`].
pub fn command_hash_with_env(
    spec: &CommandSpec,
    compiler_id: &str,
    watched: &[(String, String)],
) -> [u8; 32] {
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
    for (marker, env) in [(COMMAND_ENV, spec.env.as_slice()), (WATCHED_ENV, watched)] {
        if env.is_empty() {
            continue;
        }
        h.update(&marker.to_le_bytes());
        h.update(&(env.len() as u64).to_le_bytes());
        for (key, value) in env {
            field(&mut h, key.as_bytes());
            field(&mut h, value.as_bytes());
        }
    }
    *h.finalize().as_bytes()
}

/// The second line of the identity of a program that did not answer.
const UNAVAILABLE: &str = "<version unavailable>";

fn is_cl(program: &str) -> bool {
    msvc_like_by_name(program) == Some(Compiler::Msvc)
}

/// The command [`compiler_identity`] runs.
pub(crate) fn identity_probe(program: &str, cwd: &Path) -> CommandSpec {
    // `cl` has no `--version`: `/Bv` prints its banner (version and the
    // host/target architecture) on stderr and exits with an error code.
    let probe = if is_cl(program) { "/Bv" } else { "--version" };
    CommandSpec {
        program: program.to_string(),
        args: vec![probe.to_string()],
        cwd: cwd.to_path_buf(),
        env: vec![],
    }
}

/// Whether `identity` is what [`compiler_identity`] gives for a `program` that
/// did not answer: it says nothing that could be kept.
pub(crate) fn probe_failed(program: &str, identity: &str) -> bool {
    identity == format!("{program}\n{UNAVAILABLE}")
}

/// The compiler's name plus its `--version` output, so upgrading the
/// compiler invalidates every object. Run through the `Executor`, so tests
/// with a fake executor stay hermetic; a build keeps the answer in `forge.db`.
///
/// If the compiler cannot be run, the identity says so; the real compile
/// then fails with a proper error.
pub fn compiler_identity(exec: &dyn Executor, program: &str, cwd: &Path) -> String {
    let is_cl = is_cl(program);
    match exec.run(&identity_probe(program, cwd)) {
        Ok(o) if is_cl && !(o.stdout.is_empty() && o.stderr.is_empty()) => {
            format!("{program}\n{}\n{}", o.stdout, o.stderr)
        }
        Ok(o) if o.success() => format!("{program}\n{}", o.stdout),
        _ => format!("{program}\n{UNAVAILABLE}"),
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

    // The value from before watched variables were hashed: `forge.db` files
    // hold such hashes, so it must not move.
    #[test]
    fn todays_hash_is_pinned() {
        let hash = command_hash(&spec(&["-O2", "a"]), "id");
        assert_eq!(
            blake3::Hash::from(hash).to_hex().as_str(),
            "0fd88f704be43e80517754930b31ef97d3b8746c104c5af0b4ca88bcde32b17c"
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

    fn watched(vars: &[(&str, &str)]) -> Vec<(String, String)> {
        vars.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn no_watched_variable_adds_nothing() {
        for spec in [spec(&["-O2", "a"]), with_env(&["a"], &[("K", "V")])] {
            assert_eq!(
                command_hash_with_env(&spec, "id", &[]),
                command_hash(&spec, "id")
            );
        }
    }

    #[test]
    fn watched_variables_change_the_hash() {
        let hash = |vars| command_hash_with_env(&spec(&["a"]), "id", &watched(vars));
        let one = hash(&[("CPATH", "/a")]);
        assert_ne!(one, command_hash(&spec(&["a"]), "id"));
        assert_eq!(one, hash(&[("CPATH", "/a")]));
        assert_ne!(one, hash(&[("CPATH", "/b")]));
        assert_ne!(one, hash(&[("CPATH", "")]));
        assert_ne!(one, hash(&[("SDKROOT", "/a")]));
        assert_ne!(hash(&[("AB", "c")]), hash(&[("A", "bc")]));
    }

    // Records in `forge.db` hold these hashes, so the layout must not move.
    #[test]
    fn watched_variables_follow_everything_else_after_their_own_marker() {
        let mut h = blake3::Hasher::new();
        let field = |h: &mut blake3::Hasher, f: &str| {
            h.update(&(f.len() as u64).to_le_bytes());
            h.update(f.as_bytes());
        };
        for f in ["id", "clang++", "a"] {
            field(&mut h, f);
        }
        for (marker, name, value) in [(u64::MAX, "K", "V"), (u64::MAX - 1, "CPATH", "/a")] {
            h.update(&marker.to_le_bytes());
            h.update(&1u64.to_le_bytes());
            field(&mut h, name);
            field(&mut h, value);
        }
        assert_eq!(
            command_hash_with_env(
                &with_env(&["a"], &[("K", "V")]),
                "id",
                &watched(&[("CPATH", "/a")])
            ),
            *h.finalize().as_bytes()
        );
    }

    #[test]
    fn watched_variables_cannot_be_mistaken_for_args_or_the_command_env() {
        let seen = command_hash_with_env(&spec(&["a"]), "id", &watched(&[("K", "V")]));
        assert_ne!(seen, command_hash(&with_env(&["a"], &[("K", "V")]), "id"));
        assert_ne!(seen, command_hash(&spec(&["a", "K", "V"]), "id"));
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
