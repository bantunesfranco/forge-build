//! The environment variables that change what compilers and linkers do, and
//! their values as forge saw them.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
};

use crate::{
    config::vocab::{Compiler, Os},
    graph::TaskKind,
};

/// The built-in variables for a kind of task, sorted. The compiler and the
/// target's OS decide, not the host.
pub fn watched(compiler: Compiler, os: Os, kind: TaskKind) -> &'static [&'static str] {
    use Compiler::{AppleClang, Clang, ClangCl, Gcc, Msvc};
    // `clang` with Windows is the MSVC-ABI driver; for a clang that targets
    // MinGW the build asks with another OS.
    match (kind, compiler, os) {
        // Archivers read nothing forge does not set itself; copies run nothing.
        (TaskKind::Archive | TaskKind::Copy, _, _) => &[],

        (TaskKind::Compile, Msvc, _) => &["CL", "EXTERNAL_INCLUDE", "INCLUDE", "_CL_"],
        // `clang-cl` is the clang driver: it reads clang's variables as well
        // as `cl`'s.
        (TaskKind::Compile, ClangCl, _) => &[
            "CCC_OVERRIDE_OPTIONS",
            "CL",
            "CPATH",
            "CPLUS_INCLUDE_PATH",
            "C_INCLUDE_PATH",
            "EXTERNAL_INCLUDE",
            "INCLUDE",
            "_CL_",
        ],
        (TaskKind::Compile, Clang, Os::Windows) => &[
            "CCC_OVERRIDE_OPTIONS",
            "COMPILER_PATH",
            "CPATH",
            "CPLUS_INCLUDE_PATH",
            "C_INCLUDE_PATH",
            "EXTERNAL_INCLUDE",
            "GCC_EXEC_PREFIX",
            "INCLUDE",
            "SOURCE_DATE_EPOCH",
        ],
        (TaskKind::Compile, Clang | AppleClang, Os::Macos) => &[
            "CCC_OVERRIDE_OPTIONS",
            "COMPILER_PATH",
            "CPATH",
            "CPLUS_INCLUDE_PATH",
            "C_INCLUDE_PATH",
            "GCC_EXEC_PREFIX",
            "MACOSX_DEPLOYMENT_TARGET",
            "SDKROOT",
            "SOURCE_DATE_EPOCH",
        ],
        (TaskKind::Compile, Clang | AppleClang, _) => &[
            "CCC_OVERRIDE_OPTIONS",
            "COMPILER_PATH",
            "CPATH",
            "CPLUS_INCLUDE_PATH",
            "C_INCLUDE_PATH",
            "GCC_EXEC_PREFIX",
            "SOURCE_DATE_EPOCH",
        ],
        (TaskKind::Compile, Gcc, Os::Macos) => &[
            "COMPILER_PATH",
            "CPATH",
            "CPLUS_INCLUDE_PATH",
            "C_INCLUDE_PATH",
            "GCC_EXEC_PREFIX",
            "MACOSX_DEPLOYMENT_TARGET",
            "SDKROOT",
            "SOURCE_DATE_EPOCH",
        ],
        (TaskKind::Compile, Gcc, _) => &[
            "COMPILER_PATH",
            "CPATH",
            "CPLUS_INCLUDE_PATH",
            "C_INCLUDE_PATH",
            "GCC_EXEC_PREFIX",
            "SOURCE_DATE_EPOCH",
        ],

        // Links go through the compiler driver, so `cl` reads its own
        // variables as well as the linker's.
        (TaskKind::Link, Msvc, _) => &["CL", "LIB", "LINK", "_CL_", "_LINK_"],
        (TaskKind::Link, ClangCl, _) => &[
            "CCC_OVERRIDE_OPTIONS",
            "CL",
            "LIB",
            "LINK",
            "_CL_",
            "_LINK_",
        ],
        (TaskKind::Link, Clang, Os::Windows) => &["CCC_OVERRIDE_OPTIONS", "LIB", "LINK", "_LINK_"],
        (TaskKind::Link, Clang | AppleClang, Os::Macos) => &[
            "CCC_OVERRIDE_OPTIONS",
            "COMPILER_PATH",
            "GCC_EXEC_PREFIX",
            "LD_RUN_PATH",
            "LIBRARY_PATH",
            "MACOSX_DEPLOYMENT_TARGET",
            "SDKROOT",
        ],
        (TaskKind::Link, Clang | AppleClang, _) => &[
            "CCC_OVERRIDE_OPTIONS",
            "COMPILER_PATH",
            "GCC_EXEC_PREFIX",
            "LD_RUN_PATH",
            "LIBRARY_PATH",
        ],
        (TaskKind::Link, Gcc, Os::Macos) => &[
            "COMPILER_PATH",
            "GCC_EXEC_PREFIX",
            "LD_RUN_PATH",
            "LIBRARY_PATH",
            "MACOSX_DEPLOYMENT_TARGET",
            "SDKROOT",
        ],
        (TaskKind::Link, Gcc, _) => &[
            "COMPILER_PATH",
            "GCC_EXEC_PREFIX",
            "LD_RUN_PATH",
            "LIBRARY_PATH",
        ],
    }
}

/// Every variable in some built-in list.
fn built_in() -> BTreeSet<&'static str> {
    let mut names = BTreeSet::new();
    for &compiler in Compiler::ALL {
        for &os in Os::ALL {
            for kind in [TaskKind::Compile, TaskKind::Link] {
                names.extend(watched(compiler, os, kind));
            }
        }
    }
    names
}

/// Starts the stored form of a value that is not valid Unicode. A real
/// variable cannot hold it, so that form never equals another value.
const NOT_UNICODE: char = '\0';

/// What a value is compared, hashed and recorded as: itself, or, if it is not
/// valid Unicode, [`NOT_UNICODE`] and its raw code units in hexadecimal.
fn stored(value: OsString) -> String {
    value
        .into_string()
        .unwrap_or_else(|value| format!("{NOT_UNICODE}{}", hex(&value)))
}

/// A readable form of a stored value that is not valid Unicode, with the invalid
/// parts replaced. `None` for any other value, which reads as it is.
pub(crate) fn lossy(stored: &str) -> Option<String> {
    stored.strip_prefix(NOT_UNICODE).map(unhex_lossy)
}

#[cfg(unix)]
fn hex(value: &OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    value
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(windows)]
fn hex(value: &OsStr) -> String {
    use std::os::windows::ffi::OsStrExt;
    value
        .encode_wide()
        .map(|unit| format!("{unit:04x}"))
        .collect()
}

#[cfg(unix)]
fn unhex_lossy(hex: &str) -> String {
    let bytes: Vec<u8> = units(hex, 2)
        .filter_map(|unit| u8::try_from(unit).ok())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(windows)]
fn unhex_lossy(hex: &str) -> String {
    String::from_utf16_lossy(&units(hex, 4).collect::<Vec<u16>>())
}

/// The numbers written in `hex`, `digits` each. What is not one is skipped, as
/// only a damaged database holds such a thing.
fn units(hex: &str, digits: usize) -> impl Iterator<Item = u16> + '_ {
    hex.as_bytes()
        .chunks(digits)
        .filter_map(|unit| u16::from_str_radix(std::str::from_utf8(unit).ok()?, 16).ok())
}

/// The values of the variables forge may watch, read once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvSnapshot {
    values: BTreeMap<String, String>,
}

impl EnvSnapshot {
    /// Reads every built-in variable and every name in `extra` from the
    /// environment of this process.
    pub fn capture(extra: &[String]) -> Self {
        // One lookup per name: Windows ignores the case of variable names.
        Self::from_vars(
            built_in()
                .into_iter()
                .chain(extra.iter().map(String::as_str))
                .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
        )
    }

    /// A snapshot of the given variables, instead of the process environment.
    pub fn from_vars<K, V>(vars: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<OsString>,
    {
        EnvSnapshot {
            values: vars
                .into_iter()
                .map(|(name, value)| (name.into(), stored(value.into())))
                .collect(),
        }
    }

    /// The set variables a task runs under, sorted by name: the built-in ones
    /// for it, and for compiles and links those in `extra`. `extra` must be
    /// among the names given to [`EnvSnapshot::capture`].
    pub fn for_task(
        &self,
        compiler: Compiler,
        os: Os,
        kind: TaskKind,
        extra: &[String],
    ) -> Vec<(String, String)> {
        let extra = match kind {
            TaskKind::Compile | TaskKind::Link => extra,
            TaskKind::Archive | TaskKind::Copy => &[],
        };
        let names: BTreeSet<&str> = watched(compiler, os, kind)
            .iter()
            .copied()
            .chain(extra.iter().map(String::as_str))
            .collect();
        names
            .into_iter()
            .filter_map(|name| Some((name.to_string(), self.values.get(name)?.clone())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::{executor::CommandSpec, fingerprint::command_hash_with_env};

    const KINDS: [TaskKind; 4] = [
        TaskKind::Compile,
        TaskKind::Archive,
        TaskKind::Link,
        TaskKind::Copy,
    ];

    fn check(compiler: Compiler, os: Os, compile: &[&str], link: &[&str]) {
        assert_eq!(
            watched(compiler, os, TaskKind::Compile),
            compile,
            "compile, {compiler:?} {os:?}"
        );
        assert_eq!(
            watched(compiler, os, TaskKind::Link),
            link,
            "link, {compiler:?} {os:?}"
        );
    }

    #[test]
    fn gcc_lists() {
        for os in [Os::Linux, Os::Bsd, Os::Windows] {
            check(
                Compiler::Gcc,
                os,
                &[
                    "COMPILER_PATH",
                    "CPATH",
                    "CPLUS_INCLUDE_PATH",
                    "C_INCLUDE_PATH",
                    "GCC_EXEC_PREFIX",
                    "SOURCE_DATE_EPOCH",
                ],
                &[
                    "COMPILER_PATH",
                    "GCC_EXEC_PREFIX",
                    "LD_RUN_PATH",
                    "LIBRARY_PATH",
                ],
            );
        }
        check(
            Compiler::Gcc,
            Os::Macos,
            &[
                "COMPILER_PATH",
                "CPATH",
                "CPLUS_INCLUDE_PATH",
                "C_INCLUDE_PATH",
                "GCC_EXEC_PREFIX",
                "MACOSX_DEPLOYMENT_TARGET",
                "SDKROOT",
                "SOURCE_DATE_EPOCH",
            ],
            &[
                "COMPILER_PATH",
                "GCC_EXEC_PREFIX",
                "LD_RUN_PATH",
                "LIBRARY_PATH",
                "MACOSX_DEPLOYMENT_TARGET",
                "SDKROOT",
            ],
        );
    }

    #[test]
    fn clang_lists() {
        for os in [Os::Linux, Os::Bsd] {
            check(
                Compiler::Clang,
                os,
                &[
                    "CCC_OVERRIDE_OPTIONS",
                    "COMPILER_PATH",
                    "CPATH",
                    "CPLUS_INCLUDE_PATH",
                    "C_INCLUDE_PATH",
                    "GCC_EXEC_PREFIX",
                    "SOURCE_DATE_EPOCH",
                ],
                &[
                    "CCC_OVERRIDE_OPTIONS",
                    "COMPILER_PATH",
                    "GCC_EXEC_PREFIX",
                    "LD_RUN_PATH",
                    "LIBRARY_PATH",
                ],
            );
        }
        for compiler in [Compiler::Clang, Compiler::AppleClang] {
            check(
                compiler,
                Os::Macos,
                &[
                    "CCC_OVERRIDE_OPTIONS",
                    "COMPILER_PATH",
                    "CPATH",
                    "CPLUS_INCLUDE_PATH",
                    "C_INCLUDE_PATH",
                    "GCC_EXEC_PREFIX",
                    "MACOSX_DEPLOYMENT_TARGET",
                    "SDKROOT",
                    "SOURCE_DATE_EPOCH",
                ],
                &[
                    "CCC_OVERRIDE_OPTIONS",
                    "COMPILER_PATH",
                    "GCC_EXEC_PREFIX",
                    "LD_RUN_PATH",
                    "LIBRARY_PATH",
                    "MACOSX_DEPLOYMENT_TARGET",
                    "SDKROOT",
                ],
            );
        }
    }

    #[test]
    fn clang_targeting_windows_reads_the_msvc_variables_too() {
        check(
            Compiler::Clang,
            Os::Windows,
            &[
                "CCC_OVERRIDE_OPTIONS",
                "COMPILER_PATH",
                "CPATH",
                "CPLUS_INCLUDE_PATH",
                "C_INCLUDE_PATH",
                "EXTERNAL_INCLUDE",
                "GCC_EXEC_PREFIX",
                "INCLUDE",
                "SOURCE_DATE_EPOCH",
            ],
            &["CCC_OVERRIDE_OPTIONS", "LIB", "LINK", "_LINK_"],
        );
    }

    #[test]
    fn cl_lists() {
        check(
            Compiler::Msvc,
            Os::Windows,
            &["CL", "EXTERNAL_INCLUDE", "INCLUDE", "_CL_"],
            &["CL", "LIB", "LINK", "_CL_", "_LINK_"],
        );
    }

    #[test]
    fn clang_cl_reads_the_clang_driver_variables_too() {
        check(
            Compiler::ClangCl,
            Os::Windows,
            &[
                "CCC_OVERRIDE_OPTIONS",
                "CL",
                "CPATH",
                "CPLUS_INCLUDE_PATH",
                "C_INCLUDE_PATH",
                "EXTERNAL_INCLUDE",
                "INCLUDE",
                "_CL_",
            ],
            &[
                "CCC_OVERRIDE_OPTIONS",
                "CL",
                "LIB",
                "LINK",
                "_CL_",
                "_LINK_",
            ],
        );
    }

    #[test]
    fn every_list_is_sorted_without_repeats_and_archive_and_copy_have_none() {
        for &compiler in Compiler::ALL {
            for &os in Os::ALL {
                for kind in KINDS {
                    let names = watched(compiler, os, kind);
                    assert!(
                        names.windows(2).all(|w| w[0] < w[1]),
                        "{compiler:?} {os:?} {kind:?}: {names:?}"
                    );
                    if matches!(kind, TaskKind::Archive | TaskKind::Copy) {
                        assert!(names.is_empty(), "{compiler:?} {os:?} {kind:?}");
                    }
                }
            }
        }
    }

    fn names(extra: &[&str]) -> Vec<String> {
        extra.iter().map(|n| n.to_string()).collect()
    }

    fn pairs(vars: &[(&str, &str)]) -> Vec<(String, String)> {
        vars.iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_task_gets_only_its_set_variables_in_name_order() {
        let env = EnvSnapshot::from_vars([
            ("SDKROOT", "/sdk"),
            ("LIBRARY_PATH", "/lib"),
            ("CPATH", "/inc"),
            ("UNRELATED", "x"),
        ]);
        let got = |os, kind| env.for_task(Compiler::Clang, os, kind, &[]);
        assert_eq!(
            got(Os::Linux, TaskKind::Compile),
            pairs(&[("CPATH", "/inc")])
        );
        assert_eq!(
            got(Os::Macos, TaskKind::Compile),
            pairs(&[("CPATH", "/inc"), ("SDKROOT", "/sdk")])
        );
        assert_eq!(
            got(Os::Linux, TaskKind::Link),
            pairs(&[("LIBRARY_PATH", "/lib")])
        );
        assert_eq!(got(Os::Linux, TaskKind::Archive), pairs(&[]));
    }

    #[test]
    fn an_empty_value_counts_as_set() {
        let env = EnvSnapshot::from_vars([("CPATH", "")]);
        assert_eq!(
            env.for_task(Compiler::Gcc, Os::Linux, TaskKind::Compile, &[]),
            pairs(&[("CPATH", "")])
        );
    }

    #[test]
    fn extra_names_apply_to_compiles_and_links_once_each() {
        let env = EnvSnapshot::from_vars([
            ("CPATH", "/inc"),
            ("LIBRARY_PATH", "/lib"),
            ("MY_WRAPPER", "on"),
        ]);
        // `CPATH` is built in for compiles only; named as extra it is watched
        // by links as well, and a compile still lists it once.
        let extra = names(&["MY_WRAPPER", "UNSET_ONE", "CPATH", "MY_WRAPPER"]);
        let got = |kind| env.for_task(Compiler::Gcc, Os::Linux, kind, &extra);
        assert_eq!(
            got(TaskKind::Compile),
            pairs(&[("CPATH", "/inc"), ("MY_WRAPPER", "on")])
        );
        assert_eq!(
            got(TaskKind::Link),
            pairs(&[
                ("CPATH", "/inc"),
                ("LIBRARY_PATH", "/lib"),
                ("MY_WRAPPER", "on")
            ])
        );
        assert_eq!(got(TaskKind::Archive), pairs(&[]));
        assert_eq!(got(TaskKind::Copy), pairs(&[]));
    }

    // Reads the real environment but never changes it: `PATH` is set for any
    // test run.
    #[test]
    fn capture_reads_the_named_variables_from_the_process() {
        let extra = names(&["PATH", "FORGE_TEST_SURELY_UNSET"]);
        let got = EnvSnapshot::capture(&extra).for_task(
            Compiler::Msvc,
            Os::Windows,
            TaskKind::Link,
            &extra,
        );
        let path = got
            .iter()
            .find(|(n, _)| n == "PATH")
            .map(|(_, v)| v.clone());
        assert_eq!(path, std::env::var("PATH").ok());
        assert!(path.is_some());
        assert!(!got.iter().any(|(n, _)| n == "FORGE_TEST_SURELY_UNSET"));
    }

    #[cfg(unix)]
    #[test]
    fn values_that_are_not_utf8_stay_different() {
        use std::os::unix::ffi::OsStringExt;
        let get = |bytes: &[u8]| {
            EnvSnapshot::from_vars([("CPATH", OsString::from_vec(bytes.to_vec()))]).for_task(
                Compiler::Gcc,
                Os::Linux,
                TaskKind::Compile,
                &[],
            )
        };
        assert_ne!(get(b"/inc\xfe"), get(b"/inc\xff"));
    }

    fn cpath(value: OsString) -> Vec<(String, String)> {
        EnvSnapshot::from_vars([("CPATH", value)]).for_task(
            Compiler::Gcc,
            Os::Linux,
            TaskKind::Compile,
            &[],
        )
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_utf8_differs_from_every_text_it_reads_as() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(b"/inc\xff".to_vec());
        let spec = CommandSpec {
            program: "gcc".to_string(),
            args: vec![],
            cwd: ".".into(),
            env: vec![],
        };
        let hash = |vars: &[(String, String)]| command_hash_with_env(&spec, "id", vars);

        let seen = cpath(raw.clone());
        assert_eq!(seen[0].1, "\u{0}2f696e63ff");
        for text in [format!("{raw:?}"), raw.to_string_lossy().into_owned()] {
            let other = cpath(text.clone().into());
            assert_eq!(other[0].1, text, "valid Unicode is kept as it is");
            assert_ne!(seen, other);
            assert_ne!(hash(&seen), hash(&other));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_value_that_is_not_utf16_is_kept_as_its_units() {
        use std::os::windows::ffi::OsStringExt;
        // an unpaired surrogate
        let seen = cpath(OsString::from_wide(&[0x43, 0xd800]));
        assert_eq!(seen[0].1, "\u{0}0043d800");
        assert_eq!(lossy(&seen[0].1).as_deref(), Some("C\u{fffd}"));
        assert_ne!(seen, cpath("C\u{fffd}".into()));
    }
}
