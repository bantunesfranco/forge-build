//! What `forge install` installs and where (design, "Layout" and "Libraries
//! and their dependencies"). Pure planning: it reads a configured project and
//! returns data. Copying the files, the headers and the `pkg-config` files are
//! other steps that work from this plan.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use crate::{
    config::{key::Visibility, types::DepKind, vocab::Os},
    configure::model::{Configured, UnitKind, edges, link_reach, name_index},
    interrupt::Interrupt,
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
    /// The public headers, below `include/`: each library's `header_dirs`
    /// without what is in two of them twice, in the order of the libraries
    /// and then of the directories. Never executable.
    pub headers: Vec<InstallFile>,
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
    #[error("cannot read the header directory `{dir}`: {reason}")]
    HeaderDir { dir: String, reason: String },
    #[error(
        "the headers `{first}` and `{second}` would both be installed as `{dest}`, \
         and they differ"
    )]
    HeaderCollision {
        first: String,
        second: String,
        /// Below the prefix, `/`-separated.
        dest: String,
    },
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
    #[error(
        "the system dependency `{dependency}` of library {library} has not been found, \
         so the library's `.pc` file cannot name it"
    )]
    NotPrepared { library: String, dependency: String },
    #[error("cannot copy `{from}` to `{to}`: {reason}")]
    Copy {
        from: String,
        to: String,
        reason: String,
    },
    #[error("cannot write `{path}`: {reason}")]
    Write { path: String, reason: String },
    /// Ctrl-C stopped the copying.
    #[error("Install interrupted: installed {installed} of {total} file(s)")]
    Interrupted { installed: usize, total: usize },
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

    let headers = collect_headers(project, &libraries, &root)?;

    Ok(InstallPlan {
        prefix: dirs.prefix.clone(),
        destdir: dirs.destdir.clone(),
        files,
        headers,
        libraries,
    })
}

// ------------------------------------------------------------------ copying

/// Copies the files and headers of `plan` and writes the `.pc` files `pcs`
/// (one per library of the plan, in its order: `pkgconfig::pc_files`), and
/// says `Installing <path below the prefix>` on `out` after each. Files that
/// exist are replaced. The first failure ends it; what was written stays. So
/// does it once `interrupt` is set: the file being copied is finished and no
/// other is started.
pub fn install_files(
    plan: &InstallPlan,
    pcs: &[(PathBuf, String)],
    out: &mut dyn Write,
    interrupt: &Interrupt,
) -> Result<(), InstallError> {
    let total = plan.files.len() + plan.headers.len() + pcs.len().min(plan.libraries.len());
    let unless_interrupted = |installed| match interrupt.is_set() {
        true => Err(InstallError::Interrupted { installed, total }),
        false => Ok(()),
    };
    let mut installed = 0;
    for file in plan.files.iter().chain(&plan.headers) {
        unless_interrupted(installed)?;
        copy_file(file)?;
        say(out, &file.relative);
        installed += 1;
    }
    for ((path, text), library) in pcs.iter().zip(&plan.libraries) {
        unless_interrupted(installed)?;
        write_file(path, text.as_bytes())?;
        say(out, &library.pc_relative);
        installed += 1;
    }
    Ok(())
}

fn say(out: &mut dyn Write, relative: &Path) {
    let shown: Vec<_> = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    // Nobody to tell (a closed pipe) is not a reason to stop installing.
    let _ = writeln!(out, "Installing {}", shown.join("/"));
}

/// Makes the directory of `dest`, and removes what is there: a program that
/// runs cannot be written to, and a link would be followed.
fn prepare_destination(dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::symlink_metadata(dest) {
        Ok(m) if !m.is_dir() => fs::remove_file(dest),
        _ => Ok(()),
    }
}

fn copy_file(file: &InstallFile) -> Result<(), InstallError> {
    let failed = |e: std::io::Error| InstallError::Copy {
        from: file.source.to_string_lossy().into_owned(),
        to: file.dest.to_string_lossy().into_owned(),
        reason: e.to_string(),
    };
    // A source that is not there must not cost the old installed file.
    fs::metadata(&file.source).map_err(failed)?;
    prepare_destination(&file.dest).map_err(failed)?;
    // The content of a link's target, never the link.
    fs::copy(&file.source, &file.dest).map_err(failed)?;
    set_mode(&file.dest, file.executable).map_err(failed)
}

#[cfg(unix)]
fn set_mode(path: &Path, executable: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), InstallError> {
    let failed = |e: std::io::Error| InstallError::Write {
        path: path.to_string_lossy().into_owned(),
        reason: e.to_string(),
    };
    prepare_destination(path).map_err(failed)?;
    fs::write(path, bytes).map_err(failed)?;
    set_mode(path, false).map_err(failed)
}

// ----------------------------------------------------------------- headers

/// The extensions of the files installed as headers, lower case.
const HEADER_EXTENSIONS: [&str; 9] = ["h", "hh", "hpp", "hxx", "h++", "inl", "ipp", "tpp", "tcc"];

fn is_header(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| HEADER_EXTENSIONS.iter().any(|h| e.eq_ignore_ascii_case(h)))
}

/// The headers of every installed library (design, "Headers"): the header
/// files below each of its `header_dirs`, installed as `include/<path below
/// that directory>`.
fn collect_headers(
    project: &Project,
    libraries: &[InstallLibrary],
    root: &Path,
) -> Result<Vec<InstallFile>, InstallError> {
    let build = project.root.join(project.build_root());
    let mut headers: Vec<InstallFile> = Vec::new();
    let mut by_relative: HashMap<PathBuf, usize> = HashMap::new();
    for dir in libraries.iter().flat_map(|l| &l.header_dirs) {
        for source in header_files(dir, &build)? {
            let below = source.strip_prefix(dir).expect("found below the directory");
            let relative = Path::new("include").join(below);
            let Some(&taken) = by_relative.get(&relative) else {
                by_relative.insert(relative.clone(), headers.len());
                headers.push(InstallFile {
                    source,
                    dest: root.join(&relative),
                    relative,
                    executable: false,
                });
                continue;
            };
            // The same file again, or another with the same content.
            let first = &headers[taken].source;
            if *first != source && !same_content(first, &source) {
                return Err(InstallError::HeaderCollision {
                    first: first.to_string_lossy().into_owned(),
                    second: source.to_string_lossy().into_owned(),
                    dest: relative.to_string_lossy().replace('\\', "/"),
                });
            }
        }
    }
    Ok(headers)
}

/// The header files below `dir`, sorted by path. Not looked into: `build`
/// (forge's build directory), hidden directories and symbolic links to
/// directories. (`project.toml` is not a header by its extension.) A directory that does not
/// exist has none.
fn header_files(dir: &Path, build: &Path) -> Result<Vec<PathBuf>, InstallError> {
    let walk = walkdir::WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !(e.file_type().is_dir()
                    && (e.path() == build || e.file_name().to_string_lossy().starts_with('.')))
        });
    let mut files = Vec::new();
    for entry in walk {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.depth() == 0 && e.io_error().is_some_and(is_not_found) => break,
            Err(e) => {
                return Err(InstallError::HeaderDir {
                    dir: dir.to_string_lossy().into_owned(),
                    reason: e.to_string(),
                });
            }
        };
        let path = entry.path();
        // A link to a file counts as the file; one to a directory is not
        // followed (it may lead back).
        let is_file = entry.file_type().is_file()
            || (entry.path_is_symlink() && path.metadata().is_ok_and(|m| m.is_file()));
        if is_file && is_header(path) {
            files.push(entry.into_path());
        }
    }
    Ok(files)
}

fn is_not_found(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}

/// Both files can be read and hold the same bytes.
fn same_content(a: &Path, b: &Path) -> bool {
    matches!((std::fs::read(a), std::fs::read(b)), (Ok(a), Ok(b)) if a == b)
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
