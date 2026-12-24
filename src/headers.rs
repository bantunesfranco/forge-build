//! Turning a compiler-written depfile into a list of normalized paths.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use crate::{config::vocab::Compiler, depfile::parse_depfile, executor::path_arg};

/// Normalizes a path from a depfile:
/// * `./` and `x/../` segments are removed lexically,
/// * paths inside `root` become root-relative,
/// * paths outside `root` stay absolute.
pub fn normalize(root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        match strip_root(p, root) {
            Some(rel) => clean(&rel),
            None => clean(p),
        }
    } else {
        clean(p)
    }
}

/// The path a depfile entry is recorded as. Inside `root` it is [`normalize`]d.
/// Outside it the compiler's spelling is kept for the filesystem to resolve:
/// clang writes system headers as `<gcc dir>/../../include/...`, and `x/..`
/// cannot be removed lexically when `x` is a symlink.
fn record_path(root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    let rel = if p.has_root() {
        strip_root(p, root)
    } else {
        Some(p.to_path_buf())
    };
    // `<root>/../x` starts with the root and leads out of it.
    let inside = rel
        .as_deref()
        .is_some_and(|rel| !clean(rel).starts_with("..") && !symlink_before_dotdot(root, rel));
    if inside {
        normalize(root, raw)
    } else {
        p.to_path_buf()
    }
}

/// Whether some `x/..` in `rel`, a path under `root`, has a symlink as `x`, so
/// removing it lexically could name another file (`sdk/current/../x.h` with
/// `sdk/current` pointing elsewhere). Only paths with a `..` touch the disk.
fn symlink_before_dotdot(root: &Path, rel: &Path) -> bool {
    let mut prefix = root.to_path_buf();
    let mut components = rel.components().peekable();
    while let Some(component) = components.next() {
        prefix.push(component);
        if matches!(component, Component::Normal(_))
            && components.peek() == Some(&Component::ParentDir)
            && fs::symlink_metadata(&prefix).is_ok_and(|m| m.file_type().is_symlink())
        {
            return true;
        }
    }
    false
}

/// `p` relative to `root`, if it lies inside it. On Windows the comparison
/// ignores case and the `\\?\` prefix: MSVC writes absolute, lowercased paths,
/// while the root is canonical.
fn strip_root(p: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(rel) = p.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    if !cfg!(windows) {
        return None;
    }
    let (p, root) = (path_arg(p), path_arg(root));
    let (p, root) = (p.replace('/', "\\"), root.replace('/', "\\"));
    let root = root.trim_end_matches('\\');
    let head = p.get(..root.len())?;
    let rest = p.get(root.len()..)?;
    (head.eq_ignore_ascii_case(root) && rest.starts_with('\\'))
        .then(|| PathBuf::from(rest.trim_start_matches('\\')))
}

/// Whether the recorded `path` lies inside `root` or one of `dirs`, which are
/// root-relative or absolute. The comparison is lexical, so it decides only
/// what is shown, never what is tracked.
pub fn lies_within(root: &Path, path: &Path, dirs: &[PathBuf]) -> bool {
    let base = PathBuf::from(path_arg(root));
    let full = |p: &Path| clean(&base.join(p));
    let path = full(path);
    strip_root(&path, root).is_some()
        || dirs
            .iter()
            .any(|dir| strip_root(&path, &full(dir)).is_some())
}

fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(".."); // leading `..` must be kept
                }
                // `/..` is `/`
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// What a compiler writes for header tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepFormat {
    /// A Makefile rule (gcc, clang, clang-cl with `/clang:-MD`).
    Makefile,
    /// The JSON of MSVC's `/sourceDependencies`.
    MsvcJson,
}

impl DepFormat {
    /// The format the compiler's command line asks for.
    pub fn of(compiler: Compiler) -> DepFormat {
        match compiler {
            Compiler::Msvc => DepFormat::MsvcJson,
            _ => DepFormat::Makefile,
        }
    }

    /// The extension of the depfile after the object's name.
    pub fn extension(self) -> &'static str {
        match self {
            DepFormat::Makefile => "d",
            DepFormat::MsvcJson => "json",
        }
    }
}

/// Every file the compiler listed for one translation unit (the source itself
/// and the headers it included), de-duplicated, in order. Paths inside `root`
/// are normalized; the others stay as the compiler wrote them.
pub fn read_headers(
    root: &Path,
    depfile: &Path,
    format: DepFormat,
) -> Result<Vec<PathBuf>, String> {
    let bytes = fs::read(depfile).map_err(|e| format!("cannot read {}: {e}", depfile.display()))?;
    let mut out: Vec<PathBuf> = Vec::new();
    let paths = if format == DepFormat::MsvcJson {
        let json: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", depfile.display()))?;
        let data = json.get("Data").unwrap_or(&json);
        let mut paths = Vec::new();
        if let Some(source) = data.get("Source").and_then(serde_json::Value::as_str) {
            paths.push(source.to_owned());
        }
        for key in ["Includes", "ImportedHeaderUnits"] {
            if let Some(entries) = data.get(key).and_then(serde_json::Value::as_array) {
                for entry in entries {
                    if let Some(path) = entry.as_str() {
                        paths.push(path.to_owned());
                    } else if let Some(path) = entry
                        .get("Path")
                        .or_else(|| entry.get("Header"))
                        .and_then(serde_json::Value::as_str)
                    {
                        paths.push(path.to_owned());
                    }
                }
            }
        }
        paths
    } else {
        parse_depfile(&bytes)
            .map_err(|e| format!("{}: {e}", depfile.display()))?
            .ins
    };
    for raw in &paths {
        let p = record_path(root, raw);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(root: &str, raw: &str) -> PathBuf {
        normalize(Path::new(root), raw)
    }

    /// An absolute path on every OS: Windows needs a drive letter.
    fn abs(p: &str) -> String {
        if cfg!(windows) {
            format!("C:{p}")
        } else {
            p.to_string()
        }
    }

    #[test]
    fn strips_leading_dot_slash() {
        assert_eq!(n("/proj", "./src/main.cpp"), PathBuf::from("src/main.cpp"));
    }

    #[test]
    fn resolves_dotdot_lexically() {
        assert_eq!(
            n("/proj", "src/../include/a.hpp"),
            PathBuf::from("include/a.hpp")
        );
    }

    #[test]
    fn keeps_leading_dotdot() {
        assert_eq!(n("/proj", "../shared/x.h"), PathBuf::from("../shared/x.h"));
    }

    #[test]
    fn absolute_inside_root_becomes_relative() {
        assert_eq!(
            n(&abs("/proj"), &abs("/proj/include/a.hpp")),
            PathBuf::from("include/a.hpp")
        );
    }

    #[test]
    fn windows_paths_match_the_root_ignoring_case_and_verbatim_prefix() {
        if !cfg!(windows) {
            return;
        }
        // cl writes `c:\users\...`; the canonical root is `\\?\C:\Users\...`.
        assert_eq!(
            n(r"\\?\C:\Users\Me\proj", r"c:\users\me\proj\include\a.hpp"),
            PathBuf::from(r"include\a.hpp")
        );
        assert_eq!(
            n(r"C:\proj", r"c:/proj/include/a.hpp"),
            PathBuf::from("include/a.hpp")
        );
        // Whole components only, still.
        assert_eq!(
            n(r"C:\proj", r"c:\project\a.h"),
            PathBuf::from(r"c:\project\a.h")
        );
    }

    #[test]
    fn absolute_outside_root_stays_absolute() {
        assert_eq!(
            n(&abs("/proj"), &abs("/usr/include/x.h")),
            PathBuf::from(abs("/usr/include/x.h"))
        );
    }

    #[test]
    fn root_prefix_must_match_whole_components() {
        // /project is not inside /proj
        assert_eq!(
            n(&abs("/proj"), &abs("/project/a.h")),
            PathBuf::from(abs("/project/a.h"))
        );
    }

    #[test]
    fn dotdot_cannot_climb_above_filesystem_root() {
        assert_eq!(
            n(&abs("/proj"), &abs("/../etc/x")),
            PathBuf::from(abs("/etc/x"))
        );
    }

    #[test]
    fn lies_within_the_root_or_one_of_the_directories() {
        let root = abs("/proj");
        let dirs = [PathBuf::from(abs("/dep/include")), PathBuf::from("../near")];
        let within = |path: &str| lies_within(Path::new(&root), Path::new(path), &dirs);

        assert!(within("include/a.h"));
        assert!(within(&abs("/proj/include/a.h")));
        assert!(within(&abs("/dep/include/sub/d.h")));
        assert!(within(&abs("/usr/../dep/include/d.h")));
        assert!(within("../near/n.h"));
        assert!(within(&abs("/near/n.h")));

        assert!(!within(&abs("/usr/include/stdio.h")));
        assert!(!within(&abs("/dep/include/../other.h")));
        assert!(!within(&abs("/dep/include-next/d.h")));
        assert!(!within("../elsewhere/x.h"));
    }

    #[test]
    fn lies_within_ignores_case_and_the_verbatim_prefix_on_windows() {
        if !cfg!(windows) {
            return;
        }
        let root = Path::new(r"\\?\C:\Users\Me\proj");
        let dirs = [PathBuf::from("C:/Deps/include")];
        let within = |path: &str| lies_within(root, Path::new(path), &dirs);

        assert!(within(r"c:\users\me\proj\a.h"));
        assert!(within(r"c:\deps\include\d.h"));
        assert!(!within(r"c:\program files\msvc\include\vector"));
    }

    #[test]
    fn read_headers_normalizes_and_dedupes() {
        let dir = tempfile::tempdir().unwrap();
        let dep = dir.path().join("main.cpp.o.d");
        fs::write(
            &dep,
            "build/o/main.cpp.o: ./src/main.cpp include/hello.hpp \\\n src/../include/hello.hpp\n",
        )
        .unwrap();
        let got = read_headers(Path::new("/proj"), &dep, DepFormat::Makefile).unwrap();
        assert_eq!(
            got,
            vec![
                PathBuf::from("src/main.cpp"),
                PathBuf::from("include/hello.hpp")
            ]
        );
    }

    /// What `read_headers` records for a depfile listing `paths`, as written.
    fn recorded(root: &str, paths: &[&str]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let dep = dir.path().join("a.o.d");
        fs::write(&dep, format!("a.o: {}\n", paths.join(" "))).unwrap();
        read_headers(Path::new(root), &dep, DepFormat::Makefile)
            .unwrap()
            .iter()
            .map(|p| p.to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn read_headers_keeps_the_compilers_spelling_outside_the_root() {
        let absolute = abs("/usr/lib/gcc/15/../../include/./c++/iostream");
        // starts like a path inside the root, and leaves it
        let leaves = abs("/proj/../sys/current/../x.h");
        let paths = [
            absolute.as_str(),
            leaves.as_str(),
            "../dep/link/../x.h",
            "src/../../y.h",
            "./../z.h",
        ];
        assert_eq!(recorded(&abs("/proj"), &paths), paths);
    }

    #[test]
    fn read_headers_still_cleans_an_absolute_path_inside_the_root() {
        let inside = abs("/proj/src/../include/a.h");
        let want = Path::new("include").join("a.h");
        assert_eq!(
            recorded(&abs("/proj"), &[&inside]),
            [want.to_str().unwrap()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dotdot_after_a_symlink_outside_the_root_names_the_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let (root, sys) = (top.join("proj"), top.join("sys"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(sys.join("versioned/15")).unwrap();
        fs::write(sys.join("versioned/x.h"), "").unwrap();
        std::os::unix::fs::symlink(sys.join("versioned/15"), sys.join("current")).unwrap();

        // Collapsed lexically, both would name `sys/x.h`, which does not exist.
        let absolute = format!("{}/current/../x.h", sys.display());
        let through_root = format!("{}/../sys/current/../x.h", root.display());
        let got = recorded(
            root.to_str().unwrap(),
            &[&absolute, "../sys/current/../x.h", &through_root],
        );

        assert_eq!(got.len(), 3, "{got:?}");
        for path in got {
            assert_eq!(
                root.join(&path).canonicalize().ok(),
                Some(sys.join("versioned/x.h")),
                "{path}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_dotdot_after_a_symlink_inside_the_root_keeps_the_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let (root, sys) = (top.join("proj"), top.join("sys"));
        fs::create_dir_all(root.join("sdk")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(sys.join("versioned/15")).unwrap();
        fs::write(sys.join("versioned/x.h"), "").unwrap();
        std::os::unix::fs::symlink(sys.join("versioned/15"), root.join("sdk/current")).unwrap();

        // Collapsed lexically, both would name `sdk/x.h`, which does not exist.
        let absolute = format!("{}/sdk/current/../x.h", root.display());
        let got = recorded(
            root.to_str().unwrap(),
            &[&absolute, "sdk/current/../x.h", "src/../sdk/y.h"],
        );

        assert_eq!(got[..2], [absolute.as_str(), "sdk/current/../x.h"]);
        for path in &got[..2] {
            assert_eq!(
                root.join(path).canonicalize().ok(),
                Some(sys.join("versioned/x.h")),
                "{path}"
            );
        }
        // a real directory before `..` is still cleaned
        assert_eq!(got[2], Path::new("sdk").join("y.h").to_str().unwrap());
    }

    #[test]
    fn missing_depfile_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.d");
        assert!(read_headers(dir.path(), &missing, DepFormat::Makefile).is_err());
        assert!(read_headers(dir.path(), &missing, DepFormat::MsvcJson).is_err());
    }

    #[test]
    fn format_follows_the_compiler_not_the_msvc_family() {
        assert_eq!(DepFormat::of(Compiler::Msvc), DepFormat::MsvcJson);
        for c in [
            Compiler::ClangCl,
            Compiler::Clang,
            Compiler::Gcc,
            Compiler::AppleClang,
        ] {
            assert_eq!(DepFormat::of(c), DepFormat::Makefile, "{c:?}");
        }
        assert_eq!(DepFormat::Makefile.extension(), "d");
        assert_eq!(DepFormat::MsvcJson.extension(), "json");
    }

    #[test]
    fn each_format_reads_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = Path::new("/proj");

        let make = dir.path().join("a.obj.d");
        fs::write(
            &make,
            "a.obj: src/a.c include/a.h
",
        )
        .unwrap();
        let got = read_headers(root, &make, DepFormat::Makefile).unwrap();
        assert_eq!(
            got,
            vec![PathBuf::from("src/a.c"), PathBuf::from("include/a.h")]
        );

        let json = dir.path().join("a.obj.json");
        fs::write(
            &json,
            r#"{"Version":"1.2","Data":{"Source":"src/a.c","Includes":["include/a.h"]}}"#,
        )
        .unwrap();
        let got = read_headers(root, &json, DepFormat::MsvcJson).unwrap();
        assert_eq!(got, read_headers(root, &make, DepFormat::Makefile).unwrap());
        // The wrong format is an error, not a silent guess.
        assert!(read_headers(root, &json, DepFormat::Makefile).is_err());
    }
}
