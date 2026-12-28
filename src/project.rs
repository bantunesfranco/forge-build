//! `Project::load`: the whole configure pipeline (spec 11) up to the build
//! targets, each with its own compile and link arguments.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use crate::{
    build::Stream,
    config::{
        self, ConfigError, Diagnostics,
        flat::Locations,
        schema::Manifest,
        types::DepKind,
        vocab::{Compiler, Os, Platform},
    },
    configure::{
        configure,
        model::{
            Configured, Invocation, TestEffective, TestUnit, UnitKind, effective, link_lang,
            link_reach, test_effective,
        },
        options::{cache_path, load_cache},
    },
    deps::{Phase, Prepared, prepare_all, reached},
    executor::Executor,
    flags,
    headers::DepFormat,
    interrupt::Interrupt,
    lang::Lang,
    platform::{
        Toolchains, check_combination, clang_defaults_to_mingw, cross_compile_warning,
        detect_compiler, host_os_arch, load_toolchains, parse_target,
    },
    probe_cache::{self, ProbeCache, Surroundings},
    run_log::{RunHeader, RunLog, command_line_from_args},
    watched_env::EnvSnapshot,
};

/// The directory everything forge builds lives below (see
/// `Project::build_root`).
const BUILD_ROOT: &str = "build";

/// A validated, configured project: one build target per lib and bin, each
/// with the arguments that its own settings produce.
pub struct Project {
    pub root: PathBuf,
    pub profile: String,
    pub platform: Platform,
    /// `--target` was given (the build directory then names the target).
    pub target_override: bool,
    pub toolchains: Toolchains,
    /// The values of the variables that change what compilers and linkers do,
    /// read once when the project was loaded.
    pub watched_env: EnvSnapshot,
    /// The static-library archiver (`ar`, `llvm-ar` or `lib.exe`).
    pub archiver: String,
    pub configured: Configured,
    pub targets: Vec<BuildTarget>,
    /// What the external dependencies add, by unit index.
    pub prepared: BTreeMap<usize, Prepared>,
    /// Warnings and infos found while configuring.
    pub diagnostics: Diagnostics,
    /// Where the manifest's tables and keys are, for messages about them.
    pub locations: Locations,
    /// The run log of the command, which the dependency steps write to. A
    /// log that is off when the command has none.
    pub log: Arc<RunLog>,
    /// `--refresh-deps`: the dependency cache is not used this time.
    pub refresh_deps: bool,
    /// Where the dependency cache says why it reused a result or not.
    pub verbose: Option<Stream>,
    /// Stops the dependency steps once set.
    pub interrupt: Interrupt,
    /// What the tool programs answered when asked what they are.
    pub(crate) probes: ProbeCache,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildTargetKind {
    StaticLibrary,
    /// A `lib` with `kind = "shared"`: linked like a binary.
    SharedLibrary,
    Binary,
    /// A header-only library: nothing to compile, archive or link.
    Interface,
    /// A test table: one compile set, one linked program for each of its
    /// programs (`BuildTarget::test`). Not part of a plain `forge build`.
    Test,
}

/// `BuildTarget::unit` of a test table, which is not one of the units.
pub const NO_UNIT: usize = usize::MAX;

#[derive(Clone, Debug)]
pub struct BuildTarget {
    /// A test table's full name (`scenes`, `engine/unit`).
    pub name: String,
    pub kind: BuildTargetKind,
    /// Index into `Project::configured.units`; `NO_UNIT` for a test table.
    pub unit: usize,
    /// Relative to `root`, sorted.
    pub sources: Vec<PathBuf>,
    /// Compile arguments for this target's C sources (empty without any).
    pub compile_c: Vec<String>,
    /// Compile arguments for this target's C++ sources (empty without any).
    pub compile_cxx: Vec<String>,
    /// What follows the object files on the link line (binaries and shared
    /// libraries only).
    pub link: Vec<String>,
    /// Library files that are linked but not built here; they are implicit
    /// inputs of the link.
    pub link_inputs: Vec<PathBuf>,
    /// The static- and shared-library targets that get linked, in link order.
    pub deps: Vec<String>,
    /// What only a test table has.
    pub test: Option<TestTarget>,
}

/// The build side of a test table: `BuildTarget::sources` is `shared_sources`
/// and the programs' entry files, each compiled once, with the one set of
/// compile arguments of the table.
#[derive(Clone, Debug)]
pub struct TestTarget {
    /// Index into `Project::configured.tests`.
    pub index: usize,
    /// The library (a unit index) whose object files every program links
    /// instead of its archive or shared library: a scoped test's library.
    pub lib_objects: Option<usize>,
    /// The table's `sources`, linked into every program.
    pub shared_sources: Vec<PathBuf>,
    pub programs: Vec<ProgramTarget>,
    /// Shared libraries (unit indices) that the programs load at run time and
    /// that a Windows program finds only next to itself, so they are copied
    /// there. Empty elsewhere (the programs get run paths).
    pub runtime_dlls: Vec<usize>,
}

/// One program of a test table.
#[derive(Clone, Debug)]
pub struct ProgramTarget {
    /// `engine/unit/pool`: also its place below `build/<profile>/test/`.
    pub name: String,
    /// Its own source file; `None` when the table's `sources` are the program.
    pub entry: Option<PathBuf>,
    /// Relative to `root`.
    pub output: PathBuf,
    /// What follows the object files on its link line.
    pub link: Vec<String>,
}

impl BuildTarget {
    /// The directory name below `obj/` and `dep/`, which keeps a test table
    /// apart from a lib or bin that has the same name.
    pub fn group(&self) -> String {
        match self.kind {
            BuildTargetKind::Test => format!("test/{}", self.name),
            _ => self.name.clone(),
        }
    }
}

impl Project {
    pub fn uses_msvc(&self) -> bool {
        matches!(self.platform.compiler, Compiler::Msvc | Compiler::ClangCl)
    }

    /// What the compiler writes for header tracking.
    pub fn depfile_format(&self) -> DepFormat {
        DepFormat::of(self.platform.compiler)
    }

    /// Reads the manifest and configures everything for this machine, then
    /// fetches and finds the dependencies that are used here (spec 11 step 7).
    pub fn load(
        manifest: &Path,
        inv: &Invocation,
        exec: &dyn Executor,
    ) -> Result<Project, ConfigError> {
        Self::load_inner(manifest, inv, exec, true, Surroundings::of_this_process()).map(|l| l.1)
    }

    /// [`Project::load`], seeing `surroundings` instead of this process's own.
    #[cfg(test)]
    pub(crate) fn load_in(
        manifest: &Path,
        inv: &Invocation,
        exec: &dyn Executor,
        surroundings: Surroundings,
    ) -> Result<Project, ConfigError> {
        Self::load_inner(manifest, inv, exec, true, surroundings).map(|l| l.1)
    }

    /// Like `load`, but no dependency is fetched, found or built. For commands
    /// that only need the platform, profile and build layout, such as `clean`.
    pub fn load_unprepared(
        manifest: &Path,
        inv: &Invocation,
        exec: &dyn Executor,
    ) -> Result<Project, ConfigError> {
        Self::load_declared(manifest, inv, exec, false).map(|l| l.1)
    }

    /// [`Project::load`], or without `prepare` [`Project::load_unprepared`],
    /// with the manifest as it was read for this, for what the project does
    /// not keep of it.
    pub fn load_declared(
        manifest: &Path,
        inv: &Invocation,
        exec: &dyn Executor,
        prepare: bool,
    ) -> Result<(Manifest, Project), ConfigError> {
        Self::load_inner(
            manifest,
            inv,
            exec,
            prepare,
            Surroundings::of_this_process(),
        )
    }

    fn load_inner(
        manifest: &Path,
        inv: &Invocation,
        exec: &dyn Executor,
        prepare: bool,
        surroundings: Surroundings,
    ) -> Result<(Manifest, Project), ConfigError> {
        let manifest_dir = match manifest.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let root = manifest_dir
            .canonicalize()
            .map_err(|source| ConfigError::Io {
                path: manifest.to_path_buf(),
                source,
            })?;
        let m = config::load(manifest)?;
        let mut probes =
            ProbeCache::load(root.join(BUILD_ROOT).join(probe_cache::FILE), surroundings);
        probes.interrupt = inv.interrupt.clone();
        match Self::configure_manifest(&m, root, inv, exec, prepare, probes) {
            Ok(project) => Ok((m, project)),
            // Whatever went wrong once Ctrl-C was pressed is its doing, a
            // probe that was not run for it included.
            Err(_) if inv.interrupt.is_set() => Err(ConfigError::Interrupted),
            Err(e) => Err(m.locations.locate(e)),
        }
    }

    fn configure_manifest(
        m: &Manifest,
        root: PathBuf,
        inv: &Invocation,
        exec: &dyn Executor,
        prepare: bool,
        probes: ProbeCache,
    ) -> Result<Project, ConfigError> {
        // The platform: `--target` names it, otherwise the host is the target.
        let (os, arch) = match inv.target.as_deref() {
            Some(t) => parse_target(t).map_err(|m| ConfigError::invalid("--target", m))?,
            None => host_os_arch()?,
        };
        let toolchains = load_toolchains(inv.toolchain.as_deref())?;

        // Configure needs the compiler to evaluate conditions, and sources are
        // only found while configuring, so the compiler is detected up front:
        // the C++ program first, the C program if that cannot be run.
        let cached = probes.through(exec);
        let (compiler, cxx_failure, c_known) =
            match detect_compiler(&cached, &toolchains.cxx, &root) {
                Ok(compiler) => (compiler, None, false),
                Err(e) => match detect_compiler(&cached, &toolchains.c, &root) {
                    Ok(compiler) => (compiler, Some(e), true),
                    Err(_) => return Err(e),
                },
            };
        let mut platform = Platform { os, arch, compiler };
        check_platform(&platform)?;

        let cache = load_cache(&cache_path(
            &root,
            inv.target.is_some().then_some((os, arch)),
        ))?;
        let mut configured = configure(m, &root, inv, platform, &cache)?;

        // A C source needs the C program to agree with the platform compiler.
        // (`sources` dependencies are checked once their files are found.)
        let mut c_checked = c_known;
        if any_source(&configured, Lang::C) && !c_known {
            c_checked = true;
            let c = detect_compiler(&cached, &toolchains.c, &root)?;
            if c != compiler {
                if any_source(&configured, Lang::Cxx) {
                    return Err(family_mismatch(&toolchains, c, compiler));
                }
                // Only C is built, so the C compiler is the one that counts.
                platform.compiler = c;
                check_platform(&platform)?;
                configured = configure(m, &root, inv, platform, &cache)?;
            }
        }
        // The C program stood in for the platform, but C++ sources need theirs.
        if any_source(&configured, Lang::Cxx)
            && let Some(e) = cxx_failure
        {
            return Err(e);
        }

        check_standards(&configured)?;

        let lto = configured.profile_scalars.lto;
        let archiver = flags::archiver(
            platform.compiler,
            platform.os,
            lto,
            toolchains.ar.as_deref(),
        )
        .map_err(|m| ConfigError::invalid("archiver", m))?;

        let mut diagnostics = std::mem::take(&mut configured.diagnostics);
        configured.sysroot = toolchains.sysroot.clone();
        if configured.sysroot.is_some()
            && matches!(platform.compiler, Compiler::Msvc | Compiler::ClangCl)
        {
            diagnostics.warn(format!(
                "the toolchain's sysroot is ignored: {} has no --sysroot option",
                platform.compiler.as_str()
            ));
        }
        if let Some(target) = inv.target.as_deref()
            && host_os_arch().is_ok_and(|host| host != (platform.os, platform.arch))
            && let Some(warning) = cross_compile_warning(
                target,
                platform.compiler,
                inv.toolchain.is_some(),
                &toolchains,
            )
        {
            diagnostics.warn(warning);
        }
        let mut project = Project {
            root,
            profile: configured.profile.clone(),
            platform,
            target_override: inv.target.is_some(),
            watched_env: EnvSnapshot::capture(&toolchains.env),
            toolchains,
            archiver,
            configured,
            targets: Vec::new(),
            prepared: BTreeMap::new(),
            diagnostics,
            locations: m.locations.clone(),
            log: inv
                .log
                .clone()
                .unwrap_or_else(|| Arc::new(RunLog::disabled())),
            refresh_deps: inv.refresh_deps,
            verbose: inv.verbose,
            interrupt: inv.interrupt.clone(),
            probes,
        };
        project.find_clang_targets(exec);
        if prepare {
            project.note_unused_dependencies();
            if let Err(e) = prepare_all(&mut project, Phase::Configure, exec, 1) {
                // The caller has no project to attach the log with, and what
                // the probes recorded would be lost with this error.
                project.attach_log();
                return Err(e);
            }
            project.check_dependency_languages(exec, c_checked, cxx_failure)?;
            // The sources of the dependencies are known now.
            project.find_clang_targets(exec);
        }
        project.rebuild_targets()?;
        // Saved for the commands that build nothing. None of those makes the
        // build directory just for this: a command that builds saves once it
        // knows what it runs.
        if project.root.join(BUILD_ROOT).is_dir() {
            project.probes.save();
        }
        Ok(project)
    }

    /// What `build.log` says about the run before its first entry: the
    /// command line, the profile and the platform.
    pub fn run_header(&self) -> RunHeader {
        let platform = format!(
            "{}-{}",
            self.platform.arch.as_str(),
            self.platform.os.as_str()
        );
        RunHeader::new(command_line_from_args(), &self.profile, platform)
    }

    /// Attaches the run log to this project's build directory, which writes
    /// what was recorded so far. Does nothing for a log that is off or already
    /// attached.
    pub fn attach_log(&self) {
        let build_dir = self.root.join(self.build_dir());
        self.log.attach(&build_dir, self.run_header());
    }

    /// One info line for each dependency that no lib or bin reaches on this
    /// platform: it is not prepared (see `deps::reached`).
    fn note_unused_dependencies(&mut self) {
        let used = reached(&self.configured);
        let target = format!(
            "{}-{}",
            self.platform.arch.as_str(),
            self.platform.os.as_str()
        );
        for (index, unit) in self.configured.units.iter().enumerate() {
            if matches!(unit.kind, UnitKind::Dep(_)) && !used.contains(&index) {
                self.diagnostics.info(format!(
                    "dependency {} is not used on {target}; skipped",
                    unit.name
                ));
            }
        }
    }

    /// The language checks of `load` again for the files of `sources`
    /// dependencies, which are only known once they are prepared. A C file
    /// needs a C program of the platform compiler's family; a C++ file needs
    /// a C++ program that runs. There is no reconfiguring here: a mismatch
    /// found only in dependency sources is an error.
    fn check_dependency_languages(
        &self,
        exec: &dyn Executor,
        c_checked: bool,
        cxx_failure: Option<ConfigError>,
    ) -> Result<(), ConfigError> {
        let has = |lang| {
            self.configured
                .units
                .iter()
                .filter(|u| u.kind == UnitKind::Dep(DepKind::Sources))
                .flat_map(|u| &u.sources)
                .any(|s| Lang::from_path(s) == Some(lang))
        };
        if has(Lang::C) && !c_checked {
            let cached = self.probes.through(exec);
            let c = detect_compiler(&cached, &self.toolchains.c, &self.root)?;
            if c != self.platform.compiler {
                return Err(family_mismatch(&self.toolchains, c, self.platform.compiler));
            }
        }
        if has(Lang::Cxx)
            && let Some(e) = cxx_failure
        {
            return Err(e);
        }
        Ok(())
    }

    /// Asks the clang of each language in use on Windows whether it targets
    /// MinGW. A cross build names the target itself (`flags::target_arg`).
    fn find_clang_targets(&mut self, exec: &dyn Executor) {
        let c = &self.configured;
        if c.platform.compiler != Compiler::Clang
            || c.platform.os != Os::Windows
            || c.cross_triple.is_some()
        {
            return;
        }
        let used = |lang| {
            let units = c.units.iter().flat_map(|u| &u.sources);
            units
                .chain(c.tests.iter().flat_map(test_files))
                .any(|s| Lang::from_path(s) == Some(lang))
        };
        let cached = self.probes.through(exec);
        let programs = [
            (Lang::C, &self.toolchains.c),
            (Lang::Cxx, &self.toolchains.cxx),
        ];
        let mingw = programs
            .into_iter()
            .filter(|(lang, program)| {
                used(*lang) && clang_defaults_to_mingw(&cached, program, &self.root)
            })
            .map(|(lang, _)| lang)
            .collect();
        self.configured.clang_mingw = mingw;
    }

    /// Builds `targets` again from the configured units and what the
    /// dependencies prepared.
    pub fn rebuild_targets(&mut self) -> Result<(), ConfigError> {
        self.targets = self.build_targets().map_err(|e| self.locations.locate(e))?;
        Ok(())
    }

    /// One target per lib, bin and `sources` dependency, in unit order, with
    /// arguments filled in.
    fn build_targets(&self) -> Result<Vec<BuildTarget>, ConfigError> {
        let c = &self.configured;
        let used = reached(c);
        let mut targets: Vec<BuildTarget> = Vec::new();
        for (index, unit) in c.units.iter().enumerate() {
            let kind = match unit.kind {
                UnitKind::Lib => BuildTargetKind::StaticLibrary,
                UnitKind::SharedLib => BuildTargetKind::SharedLibrary,
                UnitKind::Bin => BuildTargetKind::Binary,
                UnitKind::InterfaceLib => BuildTargetKind::Interface,
                UnitKind::Dep(DepKind::Sources) if used.contains(&index) => {
                    BuildTargetKind::StaticLibrary
                }
                UnitKind::Dep(_) => continue,
            };
            targets.push(BuildTarget {
                name: unit.name.clone(),
                kind,
                unit: index,
                sources: unit.sources.clone(),
                compile_c: Vec::new(),
                compile_cxx: Vec::new(),
                link: Vec::new(),
                link_inputs: Vec::new(),
                deps: effective(c, index)
                    .link_units
                    .into_iter()
                    .map(|u| c.units[u].name.clone())
                    .collect(),
                test: None,
            });
        }
        let test_effectives: Vec<TestEffective> =
            c.tests.iter().map(|t| test_effective(c, t)).collect();
        for (index, test) in c.tests.iter().enumerate() {
            let eff = &test_effectives[index];
            let mut sources: Vec<PathBuf> = test.unit.sources.clone();
            sources.extend(test.programs.iter().filter_map(|p| p.entry.clone()));
            sources.sort();
            sources.dedup();
            targets.push(BuildTarget {
                name: test.name.clone(),
                kind: BuildTargetKind::Test,
                unit: NO_UNIT,
                sources,
                compile_c: Vec::new(),
                compile_cxx: Vec::new(),
                link: Vec::new(),
                link_inputs: Vec::new(),
                deps: eff
                    .link_units
                    .iter()
                    .map(|&u| c.units[u].name.clone())
                    .collect(),
                test: Some(TestTarget {
                    index,
                    lib_objects: eff.link_objects,
                    shared_sources: test.unit.sources.clone(),
                    programs: test
                        .programs
                        .iter()
                        .map(|p| ProgramTarget {
                            name: p.name.clone(),
                            entry: p.entry.clone(),
                            output: self.program_output_path(&p.name),
                            link: Vec::new(),
                        })
                        .collect(),
                    runtime_dlls: self.runtime_dlls(eff),
                }),
            });
        }

        // Output paths only depend on names, so the link arguments can ask for
        // any library's file while the targets are being filled in. It is the
        // file a link names: for a shared library on Windows the import library.
        let artifact = |unit: usize| {
            targets
                .iter()
                .find(|t| t.unit == unit)
                .map(|t| self.target_link_path(t))
                .unwrap_or_else(|| PathBuf::from(&c.units[unit].name))
        };
        let mut filled = Vec::new();
        for target in &targets {
            let test = target
                .test
                .as_ref()
                .map(|t| (&c.tests[t.index], &test_effectives[t.index]));
            let has_lang = |lang| {
                target
                    .sources
                    .iter()
                    .any(|s| Lang::from_path(s) == Some(lang))
            };
            let compile = |lang| match test {
                Some((t, eff)) => flags::test_compile_args(c, t, eff, lang),
                None => flags::compile_args(c, target.unit, lang),
            };
            let compile_c = if has_lang(Lang::C) {
                compile(Lang::C)?
            } else {
                Vec::new()
            };
            let compile_cxx = if has_lang(Lang::Cxx) {
                compile(Lang::Cxx)?
            } else {
                Vec::new()
            };
            let linked = matches!(
                target.kind,
                BuildTargetKind::Binary | BuildTargetKind::SharedLibrary
            );
            let external = match test {
                Some((_, eff)) => self.external_libs_of(&eff.reach),
                None if linked => self.external_libs_of(&link_reach(c, target.unit)),
                None => Vec::new(),
            };
            let link = if linked {
                flags::link_args(c, target.unit, &artifact, &external)
            } else {
                Vec::new()
            };
            // Every program has its own run path, as its directory has its
            // own depth below the build directory.
            let program_links: Vec<Vec<String>> = match (test, &target.test) {
                (Some((t, eff)), Some(tt)) => tt
                    .programs
                    .iter()
                    .map(|p| {
                        let own = tt.shared_sources.iter().chain(&p.entry);
                        let lib = eff.link_objects.iter().flat_map(|&u| &c.units[u].sources);
                        flags::test_link_args(
                            c,
                            eff,
                            t.unit.subsystem,
                            &artifact,
                            &external,
                            p.name.split('/').count(),
                            link_lang(c, own.chain(lib), &eff.link_units),
                        )
                    })
                    .collect(),
                _ => Vec::new(),
            };
            filled.push((compile_c, compile_cxx, link, external, program_links));
        }
        for (target, (compile_c, compile_cxx, link, external, program_links)) in
            targets.iter_mut().zip(filled)
        {
            target.compile_c = compile_c;
            target.compile_cxx = compile_cxx;
            target.link = link;
            target.link_inputs = external;
            if let Some(test) = target.test.as_mut() {
                for (program, link) in test.programs.iter_mut().zip(program_links) {
                    program.link = link;
                }
            }
        }
        Ok(targets)
    }

    /// The shared libraries a test's programs load at run time on Windows,
    /// which finds a DLL only next to the program or on `PATH`: the ones the
    /// link names and the ones those load in turn.
    fn runtime_dlls(&self, eff: &TestEffective) -> Vec<usize> {
        if self.platform.os != Os::Windows {
            return Vec::new();
        }
        let c = &self.configured;
        let mut dlls: Vec<usize> = Vec::new();
        let mut todo: Vec<usize> = eff.link_units.clone();
        while let Some(unit) = todo.pop() {
            if c.units[unit].kind != UnitKind::SharedLib || dlls.contains(&unit) {
                continue;
            }
            dlls.push(unit);
            todo.extend(effective(c, unit).link_units);
        }
        dlls.sort_by_key(|u| c.link_order.iter().position(|x| x == u));
        dlls
    }

    /// The library files of every prebuilt dependency among `reach` (the units
    /// a link takes in), consumers first and each once. They are linked, not
    /// built here.
    fn external_libs_of(&self, reach: &[usize]) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        for dep in reach {
            for file in self.prepared.get(dep).map_or(&[][..], |p| &p.lib_files) {
                if !files.contains(file) {
                    files.push(file.clone());
                }
            }
        }
        files
    }

    // ---- build layout (relative to `root`): one place defines it ----

    /// Everything forge builds lives below this directory.
    pub fn build_root(&self) -> PathBuf {
        PathBuf::from(BUILD_ROOT)
    }

    /// `build/<profile>`, or `build/<arch>-<os>/<profile>` when `--target`
    /// was given, so builds for different platforms never mix.
    pub fn build_dir(&self) -> PathBuf {
        let root = self.build_root();
        if self.target_override {
            let target = format!(
                "{}-{}",
                self.platform.arch.as_str(),
                self.platform.os.as_str()
            );
            root.join(target).join(&self.profile)
        } else {
            root.join(&self.profile)
        }
    }

    /// The part of an object or depfile name that comes from the source path.
    /// A source inside the project keeps its root-relative path. One that is
    /// absolute or climbs out of the root (a `path` dependency such as
    /// `../c-library`) is named relative to its unit's base directory, so no
    /// build file lands outside `build/`.
    fn output_stem(&self, target: &str, src: &Path) -> PathBuf {
        let normal = |c: Component| matches!(c, Component::Normal(_));
        if src.components().all(normal) {
            return src.to_path_buf();
        }
        let test = target.strip_prefix("test/").and_then(|name| {
            self.configured
                .tests
                .iter()
                .find(|t| t.name == name)
                .map(|t| t.unit.base_dir.as_path())
        });
        let base = test.or_else(|| {
            self.configured
                .units
                .iter()
                .find(|u| u.name == target)
                .map(|u| u.base_dir.as_path())
        });
        if let Some(base) = base
            && let Ok(rel) = self.root.join(src).strip_prefix(base)
            && rel.components().all(normal)
        {
            return rel.to_path_buf();
        }
        src.components().filter(|c| normal(*c)).collect()
    }

    /// Where the objects of `group` (`BuildTarget::group`) go.
    pub fn target_object_dir(&self, group: &str) -> PathBuf {
        slashed(self.build_dir().join("obj"), group)
    }

    pub fn target_object_path(&self, target: &str, src: &Path) -> PathBuf {
        let mut name = self.output_stem(target, src).into_os_string();
        name.push(if self.uses_msvc() { ".obj" } else { ".o" });
        self.target_object_dir(target).join(name)
    }

    pub fn target_depfile_path(&self, target: &str, src: &Path) -> PathBuf {
        let mut name = self.output_stem(target, src).into_os_string();
        name.push(if self.uses_msvc() { ".obj." } else { ".o." });
        name.push(self.depfile_format().extension());
        slashed(self.build_dir().join("dep"), target).join(name)
    }

    /// A test program: `build/<profile>/test/<program name>` and the
    /// platform's executable suffix.
    pub fn program_output_path(&self, program: &str) -> PathBuf {
        let name =
            if self.platform.os == Os::Windows && !program.to_ascii_lowercase().ends_with(".exe") {
                format!("{program}.exe")
            } else {
                program.to_string()
            };
        slashed(self.build_dir().join("test"), &name)
    }

    /// The file a target is known by: for a test table, where a program named
    /// like the table goes (only a table without `programs` has a file there;
    /// see `TestTarget::programs` for the others).
    pub fn target_output_path(&self, target: &BuildTarget) -> PathBuf {
        if target.kind == BuildTargetKind::Test {
            return self.program_output_path(&target.name);
        }
        let output = &self.configured.units[target.unit].output;
        match target.kind {
            BuildTargetKind::Binary => {
                let name = if self.platform.os == Os::Windows
                    && !output.to_ascii_lowercase().ends_with(".exe")
                {
                    format!("{output}.exe")
                } else {
                    output.clone()
                };
                self.build_dir().join("bin").join(name)
            }
            // The import library on Windows is `import_library_path`.
            BuildTargetKind::SharedLibrary => {
                let (dir, name) = match self.platform.os {
                    Os::Windows => ("bin", format!("{output}.dll")),
                    Os::Macos => ("lib", format!("lib{output}.dylib")),
                    Os::Linux | Os::Bsd => ("lib", format!("lib{output}.so")),
                };
                self.build_dir().join(dir).join(name)
            }
            // An interface library has no file; this is where its archive would be.
            BuildTargetKind::Test => unreachable!("handled above"),
            BuildTargetKind::StaticLibrary | BuildTargetKind::Interface => {
                self.build_dir().join("lib").join(if self.uses_msvc() {
                    format!("{output}.lib")
                } else {
                    format!("lib{output}.a")
                })
            }
        }
    }

    /// The extra file the link of a shared library writes: its import library,
    /// on Windows only (spec 6.5).
    pub fn import_library_path(&self, target: &BuildTarget) -> Option<PathBuf> {
        (target.kind == BuildTargetKind::SharedLibrary && self.platform.os == Os::Windows).then(
            || {
                let output = &self.configured.units[target.unit].output;
                self.build_dir().join("lib").join(format!("{output}.lib"))
            },
        )
    }

    /// The file a consumer's link line names: the import library of a shared
    /// library on Windows, otherwise the output.
    pub fn target_link_path(&self, target: &BuildTarget) -> PathBuf {
        self.import_library_path(target)
            .unwrap_or_else(|| self.target_output_path(target))
    }
}

/// `base` with the `/`-separated `rel` below it, one path component each.
fn slashed(base: PathBuf, rel: &str) -> PathBuf {
    rel.split('/').fold(base, |path, part| path.join(part))
}

fn family_mismatch(toolchains: &Toolchains, c: Compiler, platform: Compiler) -> ConfigError {
    ConfigError::invalid(
        "compiler",
        format!(
            "C compiler `{}` is {} but C++ compiler `{}` is {}; use one compiler family",
            toolchains.c,
            c.as_str(),
            toolchains.cxx,
            platform.as_str()
        ),
    )
}

fn check_platform(platform: &Platform) -> Result<(), ConfigError> {
    check_combination(platform).map_err(|m| ConfigError::invalid("compiler", m))
}

/// Whether any lib, bin or test has a source of this language.
fn any_source(c: &Configured, lang: Lang) -> bool {
    let units = c
        .units
        .iter()
        .filter(|u| matches!(u.kind, UnitKind::Lib | UnitKind::SharedLib | UnitKind::Bin))
        .flat_map(|u| &u.sources);
    let tests = c.tests.iter().flat_map(test_files);
    units.chain(tests).any(|s| Lang::from_path(s) == Some(lang))
}

/// Every file a test table compiles: its `sources` and its programs' files.
fn test_files(t: &TestUnit) -> impl Iterator<Item = &PathBuf> {
    t.unit
        .sources
        .iter()
        .chain(t.programs.iter().filter_map(|p| p.entry.as_ref()))
}

/// A language that appears in the sources needs its standard.
fn check_standards(c: &Configured) -> Result<(), ConfigError> {
    for unit in c
        .units
        .iter()
        .filter(|u| matches!(u.kind, UnitKind::Lib | UnitKind::SharedLib | UnitKind::Bin))
    {
        for (lang, key, std) in [(Lang::C, "c", &c.c_std), (Lang::Cxx, "cxx", &c.cxx_std)] {
            let Some(src) = unit
                .sources
                .iter()
                .find(|s| Lang::from_path(s) == Some(lang))
            else {
                continue;
            };
            if std.is_none() {
                return Err(ConfigError::invalid(
                    format!("workspace.{key}"),
                    format!(
                        "{} source `{}` found, but no {} standard is set; set `{key}` in [workspace]",
                        lang.name(),
                        src.display(),
                        lang.name()
                    ),
                ));
            }
        }
    }
    for test in &c.tests {
        for (lang, key, std) in [(Lang::C, "c", &c.c_std), (Lang::Cxx, "cxx", &c.cxx_std)] {
            if let Some(src) = test_files(test).find(|s| Lang::from_path(s) == Some(lang))
                && std.is_none()
            {
                return Err(ConfigError::invalid(
                    format!("workspace.{key}"),
                    format!(
                        "{} source `{}` found, but no {} standard is set; set `{key}` in [workspace]",
                        lang.name(),
                        src.display(),
                        lang.name()
                    ),
                ));
            }
        }
    }
    Ok(())
}
