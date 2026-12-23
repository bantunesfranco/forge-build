//! What `forge install` installs and where (design, "Layout" and "Libraries
//! and their dependencies"). Pure planning: it reads a configured project and
//! returns data. Copying the files, the headers and the `pkg-config` files are
//! other steps that work from this plan.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use crate::{
    config::{key::Visibility, types::DepKind, vocab::Os},
    configure::model::{Configured, UnitKind, edges, link_reach, name_index},
    project::{BuildTarget, Project},
};

/// Where the installed files go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallDirs {
    /// What installed files refer to (the `.pc` files): absolute, for the
    /// target platform.
    pub prefix: PathBuf,
    /// The directory the files are written under instead (staging): the
    /// prefix is placed below it.
    pub destdir: Option<PathBuf>,
}

impl InstallDirs {
    /// The prefix of `--prefix` (`None` when it is not given) for a target
    /// platform: `/usr/local` by default on every platform but Windows, which
    /// has no conventional prefix. It has to be absolute.
    pub fn resolve(
        os: Os,
        prefix: Option<&Path>,
        destdir: Option<&Path>,
    ) -> Result<InstallDirs, InstallError> {
        let prefix = match prefix {
            Some(p) => p.to_path_buf(),
            None if os == Os::Windows => return Err(InstallError::NoPrefix),
            None => PathBuf::from("/usr/local"),
        };
        check_absolute(os, &prefix)?;
        Ok(InstallDirs {
            prefix,
            destdir: destdir.map(Path::to_path_buf),
        })
    }

    /// The directory the prefix is on disk: the prefix itself, or below the
    /// `destdir` with its root (on Windows its drive letter too) dropped, so
    /// `C:\Program Files\X` is `<destdir>/Program Files/X`.
    pub fn root(&self, os: Os) -> PathBuf {
        let Some(destdir) = &self.destdir else {
            return self.prefix.clone();
        };
        let mut root = destdir.clone();
        root.extend(prefix_parts(os, &self.prefix));
        root
    }
}

/// An absolute path in the target platform's own spelling: the host running
/// forge may not be the target (`--target`).
fn is_absolute(os: Os, path: &Path) -> bool {
    let text = path.to_string_lossy();
    let b = text.as_bytes();
    if os != Os::Windows {
        return b.first() == Some(&b'/');
    }
    let sep = |c: u8| c == b'\\' || c == b'/';
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(b[2]);
    let unc = b.len() >= 2 && sep(b[0]) && sep(b[1]);
    drive || unc
}

fn check_absolute(os: Os, prefix: &Path) -> Result<(), InstallError> {
    if is_absolute(os, prefix) {
        Ok(())
    } else {
        Err(InstallError::RelativePrefix(
            prefix.to_string_lossy().into_owned(),
        ))
    }
}

/// The directory names of an absolute prefix, without its root or drive.
fn prefix_parts(os: Os, prefix: &Path) -> Vec<String> {
    let text = prefix.to_string_lossy();
    let (rest, seps): (&str, &[char]) = if os == Os::Windows {
        let rest = match text.as_bytes() {
            [d, b':', ..] if d.is_ascii_alphabetic() => &text[2..],
            _ => &text,
        };
        (rest, &['\\', '/'])
    } else {
        (&text, &['/'])
    };
    rest.split(seps)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

/// A file to copy from the build tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallFile {
    /// The built file (absolute, below the project root).
    pub source: PathBuf,
    /// Where it goes below the prefix: `bin/app`, `lib/libengine.so`.
    pub relative: PathBuf,
    /// Where it is written: below the prefix, or the `destdir`'s copy of it.
    pub dest: PathBuf,
    /// A program or shared library, which keeps its executable bit.
    pub executable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryKind {
    Static,
    Shared,
    /// A `lib` without sources: headers and a `.pc`, no file.
    HeaderOnly,
}

/// Another installed library that a library names in its `.pc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requirement {
    /// Index into `Project::configured.units`.
    pub unit: usize,
    /// `Requires` rather than `Requires.private`.
    pub public: bool,
}

/// A library that is installed completely: its files, headers and `.pc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallLibrary {
    /// Index into `Project::configured.units`.
    pub unit: usize,
    pub name: String,
    /// What names its files and `.pc`: the `output` key, else the name.
    pub output: String,
    pub kind: LibraryKind,
    /// The `.pc` file below the prefix and where it is written.
    pub pc_relative: PathBuf,
    pub pc_path: PathBuf,
    /// Installed libraries it needs, in the order the configuration lists its `deps` (private ones first). A static or
    /// header-only library lists every library of this project it depends
    /// on; a shared one, the shared libraries and the header-only ones its
    /// public side uses, and what its folded libraries use in turn.
    pub requires: Vec<Requirement>,
    /// Static libraries inside a shared one that its public side uses: their
    /// headers and public settings are the shared library's own, and there is
    /// no archive or `.pc` for them (unit indices).
    pub folded: Vec<usize>,
    /// The directories its headers are copied from, absolute: its own
    /// `include.public` then those of the folded libraries.
    pub header_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub prefix: PathBuf,
    pub destdir: Option<PathBuf>,
    /// Programs first, then library files, each in the order of the project.
    pub files: Vec<InstallFile>,
    /// The libraries that get headers and a `.pc`, in the order of the
    /// project. A shared library that a program only loads is not here.
    pub libraries: Vec<InstallLibrary>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InstallError {
    #[error("--prefix `{0}` is not an absolute path")]
    RelativePrefix(String),
    #[error("--prefix is required when installing for Windows: there is no default prefix")]
    NoPrefix,
    #[error("`{0}` is a test; tests are not installed (name a lib or bin)")]
    Test(String),
    #[error("`{0}` is a dependency; dependencies are not installed (name a lib or bin)")]
    Dependency(String),
    #[error("`{name}` is not a lib or bin of this project{known}")]
    Unknown { name: String, known: String },
    #[error("nothing to install: the project has no lib or bin")]
    Nothing,
    #[error(
        "library {library} depends publicly on the header-only dependency `{dependency}`, \
         whose headers would not be installed; installing this is not supported yet"
    )]
    PublicHeaderOnly { library: String, dependency: String },
    #[error(
        "library {library} depends publicly on the {kind} dependency `{dependency}`; \
         installing a library that exposes a {kind} dependency is not supported yet"
    )]
    PublicExternal {
        library: String,
        dependency: String,
        kind: &'static str,
    },
    #[error(
        "static library {library} needs the {kind} dependency `{dependency}` to link, \
         so its users would have to link it too; installing this is not supported yet"
    )]
    StaticExternal {
        library: String,
        dependency: String,
        kind: &'static str,
    },
}

/// What to install for `selected` (names of libs and bins; none means every
/// one): the files, and the libraries with their headers and `.pc` data.
/// Besides the selection, a library needs every library of this project that
/// a consumer links or loads with it, and a program the shared libraries it
/// loads (their files only).
pub fn plan(
    project: &Project,
    selected: &[String],
    dirs: &InstallDirs,
) -> Result<InstallPlan, InstallError> {
    let os = project.platform.os;
    check_absolute(os, &dirs.prefix)?;
    let c = &project.configured;
    let index = name_index(c);
    let roots = select(c, selected)?;

    // The libraries installed completely: the selected ones and what they
    // need, which in turn need theirs.
    let mut scans: HashMap<usize, Scan> = HashMap::new();
    let mut full: Vec<usize> = Vec::new();
    let mut todo: Vec<usize> = roots.iter().copied().filter(|&u| is_lib(c, u)).collect();
    todo.reverse();
    while let Some(unit) = todo.pop() {
        if full.contains(&unit) {
            continue;
        }
        full.push(unit);
        let mut scan = scan_library(c, &index, unit);
        if let Some(problem) = scan.problem.take() {
            return Err(problem);
        }
        todo.extend(scan.requires.iter().rev().map(|r| r.unit));
        scans.insert(unit, scan);
    }

    // The shared libraries the selected programs load, and those load in turn.
    let mut runtime: Vec<usize> = Vec::new();
    let mut todo: Vec<usize> = roots
        .iter()
        .copied()
        .filter(|&u| c.units[u].kind == UnitKind::Bin)
        .collect();
    while let Some(unit) = todo.pop() {
        for shared in link_reach(c, unit) {
            if c.units[shared].kind == UnitKind::SharedLib && !runtime.contains(&shared) {
                runtime.push(shared);
                todo.push(shared);
            }
        }
    }

    let bins = roots.iter().copied().filter(|&u| !is_lib(c, u));
    let mut libs: Vec<usize> = full.iter().chain(&runtime).copied().collect();
    libs.sort_unstable();
    libs.dedup();
    let mut bins: Vec<usize> = bins.collect();
    bins.sort_unstable();

    let root = dirs.root(os);
    let mut files = Vec::new();
    for &unit in bins.iter().chain(&libs) {
        let target = target_of(project, unit);
        let place = |source: PathBuf, dir: &str, executable: bool| {
            let name = source.file_name().expect("a built file has a name");
            let relative = Path::new(dir).join(name);
            InstallFile {
                source: project.root.join(source),
                dest: root.join(&relative),
                relative,
                executable,
            }
        };
        match c.units[unit].kind {
            UnitKind::Bin => files.push(place(project.target_output_path(target), "bin", true)),
            UnitKind::Lib => files.push(place(project.target_output_path(target), "lib", false)),
            UnitKind::SharedLib => {
                // Windows loads a DLL from next to the program.
                let dir = if os == Os::Windows { "bin" } else { "lib" };
                files.push(place(project.target_output_path(target), dir, true));
                if full.contains(&unit)
                    && let Some(import) = project.import_library_path(target)
                {
                    files.push(place(import, "lib", false));
                }
            }
            _ => {}
        }
    }

    let mut libraries = Vec::new();
    for &unit in &libs {
        let Some(scan) = scans.remove(&unit) else {
            continue;
        };
        let u = &c.units[unit];
        let pc_relative = Path::new("lib")
            .join("pkgconfig")
            .join(format!("{}.pc", u.output));
        let mut header_dirs: Vec<PathBuf> = Vec::new();
        for &owner in std::iter::once(&unit).chain(&scan.folded) {
            for inc in &c.units[owner].public.include {
                let dir = project.root.join(&inc.path);
                if !header_dirs.contains(&dir) {
                    header_dirs.push(dir);
                }
            }
        }
        libraries.push(InstallLibrary {
            unit,
            name: u.name.clone(),
            output: u.output.clone(),
            kind: match u.kind {
                UnitKind::SharedLib => LibraryKind::Shared,
                UnitKind::InterfaceLib => LibraryKind::HeaderOnly,
                _ => LibraryKind::Static,
            },
            pc_path: root.join(&pc_relative),
            pc_relative,
            requires: scan.requires,
            folded: scan.folded,
            header_dirs,
        });
    }

    Ok(InstallPlan {
        prefix: dirs.prefix.clone(),
        destdir: dirs.destdir.clone(),
        files,
        libraries,
    })
}

fn is_lib(c: &Configured, unit: usize) -> bool {
    matches!(
        c.units[unit].kind,
        UnitKind::Lib | UnitKind::SharedLib | UnitKind::InterfaceLib
    )
}

fn target_of(project: &Project, unit: usize) -> &BuildTarget {
    project
        .targets
        .iter()
        .find(|t| t.unit == unit)
        .expect("every lib and bin has a build target")
}

/// The units named by `selected` (every lib and bin when it is empty), each
/// once, in the order of the project.
fn select(c: &Configured, selected: &[String]) -> Result<Vec<usize>, InstallError> {
    let installable = |u: usize| is_lib(c, u) || c.units[u].kind == UnitKind::Bin;
    let mut units: Vec<usize> = Vec::new();
    if selected.is_empty() {
        units.extend((0..c.units.len()).filter(|&u| installable(u)));
        if units.is_empty() {
            return Err(InstallError::Nothing);
        }
        return Ok(units);
    }
    for name in selected {
        let unit = c
            .units
            .iter()
            .position(|u| &u.name == name)
            .filter(|&u| installable(u));
        match unit {
            Some(u) => units.push(u),
            None if c.units.iter().any(|u| &u.name == name) => {
                return Err(InstallError::Dependency(name.clone()));
            }
            None if c.tests.iter().any(|t| &t.name == name) => {
                return Err(InstallError::Test(name.clone()));
            }
            None => {
                let known: Vec<&str> = c
                    .units
                    .iter()
                    .enumerate()
                    .filter(|&(u, _)| installable(u))
                    .map(|(_, u)| u.name.as_str())
                    .collect();
                return Err(InstallError::Unknown {
                    name: name.clone(),
                    known: if known.is_empty() {
                        String::new()
                    } else {
                        format!("; libs and bins: {}", known.join(", "))
                    },
                });
            }
        }
    }
    units.sort_unstable();
    units.dedup();
    Ok(units)
}

// ------------------------------------------------------------- one library

/// What a library needs from the rest of the project, and what stops it from
/// being installed.
#[derive(Default)]
struct Scan {
    requires: Vec<Requirement>,
    folded: Vec<usize>,
    problem: Option<InstallError>,
}

impl Scan {
    fn require(&mut self, unit: usize, public: bool) {
        match self.requires.iter_mut().find(|r| r.unit == unit) {
            Some(r) => r.public |= public,
            None => self.requires.push(Requirement { unit, public }),
        }
    }

    fn fail(&mut self, problem: InstallError) {
        self.problem.get_or_insert(problem);
    }
}

fn scan_library(c: &Configured, index: &HashMap<&str, usize>, lib: usize) -> Scan {
    let mut scan = Scan::default();
    let mut seen = HashSet::new();
    visit(c, index, lib, lib, true, &mut scan, &mut seen);
    scan
}

/// Looks at the dependencies of `unit`, which is `lib` or a static library
/// inside the shared library `lib`. `public` is whether every edge from `lib`
/// to `unit` is a public one: what `unit` exposes is then part of what `lib`
/// exposes.
fn visit(
    c: &Configured,
    index: &HashMap<&str, usize>,
    lib: usize,
    unit: usize,
    public: bool,
    scan: &mut Scan,
    seen: &mut HashSet<(usize, bool)>,
) {
    let inside = c.units[lib].kind == UnitKind::SharedLib;
    for (dep, vis) in edges(c, index, unit) {
        let p = public && vis == Visibility::Public;
        match c.units[dep].kind {
            // A static library is its own archive and `.pc`, unless it is
            // inside a shared library.
            UnitKind::Lib if !inside => scan.require(dep, vis == Visibility::Public),
            UnitKind::Lib => {
                if p && !scan.folded.contains(&dep) {
                    scan.folded.push(dep);
                }
                if seen.insert((dep, p)) {
                    visit(c, index, lib, dep, p, scan, seen);
                }
            }
            UnitKind::SharedLib => scan.require(dep, p),
            UnitKind::InterfaceLib if !inside || p => scan.require(dep, p),
            // Private to a shared library: only what it reaches matters.
            UnitKind::InterfaceLib => {
                if seen.insert((dep, false)) {
                    visit(c, index, lib, dep, false, scan, seen);
                }
            }
            UnitKind::Dep(_) => {
                let via = (unit != lib).then_some(unit);
                let mut deps = HashSet::new();
                check_dependency(c, index, lib, via, dep, p, scan, &mut deps);
            }
            UnitKind::Bin => {}
        }
    }
}

/// The v1 limits on external dependencies (design, "Libraries and their
/// dependencies"). `via` is the folded static library that has the edge.
#[allow(clippy::too_many_arguments)]
fn check_dependency(
    c: &Configured,
    index: &HashMap<&str, usize>,
    lib: usize,
    via: Option<usize>,
    dep: usize,
    public: bool,
    scan: &mut Scan,
    seen: &mut HashSet<usize>,
) {
    let UnitKind::Dep(kind) = c.units[dep].kind else {
        return;
    };
    if !seen.insert(dep) {
        return;
    }
    let dependency = c.units[dep].name.clone();
    let mut library = format!("`{}`", c.units[lib].name);
    if let Some(via) = via {
        library.push_str(&format!(" (through `{}`)", c.units[via].name));
    }
    match kind {
        DepKind::System => {}
        DepKind::HeaderOnly => {
            if public {
                scan.fail(InstallError::PublicHeaderOnly {
                    library,
                    dependency,
                });
            }
            // What it depends on is linked or exposed with it.
            for (next, vis) in edges(c, index, dep) {
                let p = public && vis == Visibility::Public;
                check_dependency(c, index, lib, via, next, p, scan, seen);
            }
        }
        DepKind::Sources | DepKind::Cmake | DepKind::Prebuilt => {
            let kind = kind.as_str();
            if public {
                scan.fail(InstallError::PublicExternal {
                    library,
                    dependency,
                    kind,
                });
            } else if c.units[lib].kind == UnitKind::Lib {
                scan.fail(InstallError::StaticExternal {
                    library,
                    dependency,
                    kind,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_parts_drop_the_root_and_the_drive() {
        let parts = |os, p: &str| prefix_parts(os, Path::new(p));
        assert_eq!(parts(Os::Linux, "/usr/local/"), ["usr", "local"]);
        assert_eq!(parts(Os::Linux, "/"), Vec::<String>::new());
        assert_eq!(
            parts(Os::Windows, "C:\\Program Files\\X"),
            ["Program Files", "X"]
        );
        assert_eq!(parts(Os::Windows, "d:/a//b"), ["a", "b"]);
        assert_eq!(
            parts(Os::Windows, "\\\\server\\share\\x"),
            ["server", "share", "x"]
        );
    }
}
