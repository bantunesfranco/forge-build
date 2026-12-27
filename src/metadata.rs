//! `forge metadata`: the project as JSON, for editors, which then need no copy
//! of the manifest's rules.

use std::path::Path;

use serde::Serialize;

use crate::{
    compdb,
    config::{
        ConfigError, Level,
        schema::{Manifest, OptionType},
    },
    configure::{
        model::{TestUnit, UnitKind},
        options::{OptionSource, default_value},
        profile_names,
    },
    project::Project,
};

/// Goes up when a change would break a reader.
const FORMAT: u32 = 1;

/// The whole document. Its field names are the format.
#[derive(Debug, Serialize)]
pub struct Metadata {
    format: u32,
    forge: &'static str,
    manifest: String,
    root: String,
    /// `None` when the manifest cannot be loaded; `diagnostics` says why.
    project: Option<ProjectInfo>,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Serialize)]
struct ProjectInfo {
    name: String,
    version: String,
    profile: String,
    profiles: Vec<String>,
    platform: PlatformInfo,
    options: Vec<OptionInfo>,
    /// The libs and bins, not the dependencies.
    targets: Vec<Target>,
    tests: Vec<TestTable>,
}

#[derive(Debug, Serialize)]
struct PlatformInfo {
    os: &'static str,
    arch: &'static str,
    compiler: &'static str,
}

#[derive(Debug, Serialize)]
struct OptionInfo {
    name: String,
    #[serde(rename = "type")]
    ty: &'static str,
    values: Vec<String>,
    /// In the form `--opt` takes.
    value: String,
    /// The manifest's, in the same form; `None` without one on this platform.
    /// `source` cannot say this: a saved value may equal it.
    default: Option<String>,
    source: &'static str,
    doc: Option<String>,
    line: Option<usize>,
}

#[derive(Debug, Serialize)]
struct Target {
    name: String,
    kind: &'static str,
    line: Option<usize>,
}

#[derive(Debug, Serialize)]
struct TestTable {
    table: String,
    lib: Option<String>,
    labels: Vec<String>,
    line: Option<usize>,
    /// The files that every program of the table is built from, which a path
    /// word of `forge test` picks them all by.
    sources: Vec<String>,
    programs: Vec<Program>,
}

#[derive(Debug, Serialize)]
struct Program {
    name: String,
    file: String,
}

#[derive(Debug, Serialize)]
struct Diagnostic {
    severity: &'static str,
    message: String,
    /// Both `None` when the message is about no place in the manifest.
    file: Option<String>,
    line: Option<usize>,
}

/// A loaded project: `manifest` is what declares it and `project` what forge
/// makes of that for this platform, profile and option values. Targets, options
/// and tests are in the order the manifest writes them.
pub fn success(manifest: &Manifest, project: &Project) -> Metadata {
    let path = manifest.locations.file();
    let file = root_and_manifest(path).1;
    let diagnostics = project
        .diagnostics
        .with_lines(&project.locations)
        .into_iter()
        .map(|(level, message, line)| Diagnostic {
            severity: match level {
                Level::Warning => "warning",
                Level::Info => "info",
            },
            message: message.to_owned(),
            file: line.map(|_| file.clone()),
            line,
        })
        .collect();
    let info = ProjectInfo {
        name: project.configured.workspace_name.clone(),
        version: project.configured.workspace_version.clone(),
        profile: project.profile.clone(),
        profiles: profile_names(manifest)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        platform: PlatformInfo {
            os: project.platform.os.as_str(),
            arch: project.platform.arch.as_str(),
            compiler: project.platform.compiler.as_str(),
        },
        options: options(manifest, project),
        targets: targets(manifest, project),
        tests: tests(manifest, project),
    };
    document(path, Some(info), diagnostics)
}

/// The manifest at `path` could not be loaded because of `error`.
pub fn failure(path: &Path, error: &ConfigError) -> Metadata {
    let diagnostics = error
        .each()
        .into_iter()
        .map(|error| {
            let (message, at) = error.split();
            Diagnostic {
                severity: "error",
                // a TOML error ends in a newline
                message: message.trim_end().to_owned(),
                file: at.map(|at| root_and_manifest(&at.path).1),
                line: at.map(|at| at.line),
            }
        })
        .collect();
    document(path, None, diagnostics)
}

fn document(path: &Path, project: Option<ProjectInfo>, diagnostics: Vec<Diagnostic>) -> Metadata {
    let (root, manifest) = root_and_manifest(path);
    Metadata {
        format: FORMAT,
        forge: env!("CARGO_PKG_VERSION"),
        manifest,
        root,
        project,
        diagnostics,
    }
}

/// The directory of the manifest at `path`, and the manifest, as the document
/// gives paths.
fn root_and_manifest(path: &Path) -> (String, String) {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    // the directory `Project::load` works in
    let root = dir
        .canonicalize()
        .or_else(|_| std::path::absolute(dir))
        .unwrap_or_else(|_| dir.to_path_buf());
    let name = path.file_name().unwrap_or_default();
    (
        compdb::absolute(&root, Path::new("")),
        compdb::absolute(&root, Path::new(name)),
    )
}

fn options(manifest: &Manifest, project: &Project) -> Vec<OptionInfo> {
    let mut options: Vec<OptionInfo> = project
        .configured
        .options
        .iter()
        .filter_map(|(name, resolved)| {
            let declared = manifest.options.get(name)?;
            Some(OptionInfo {
                name: name.clone(),
                ty: match declared.ty {
                    OptionType::Bool => "bool",
                    OptionType::Enum => "enum",
                    OptionType::String => "string",
                    OptionType::Int => "int",
                },
                values: declared.values.clone(),
                value: resolved.value.to_string(),
                default: default_value(name, declared, &project.platform).map(|v| v.to_string()),
                source: match resolved.source {
                    OptionSource::Cli => "cli",
                    OptionSource::Cache => "cache",
                    OptionSource::Default => "default",
                },
                doc: declared.doc.clone(),
                line: manifest.locations.table(&format!("option.{name}")),
            })
        })
        .collect();
    options.sort_by_key(|o| o.line);
    options
}

fn targets(manifest: &Manifest, project: &Project) -> Vec<Target> {
    let mut targets: Vec<Target> = project
        .configured
        .units
        .iter()
        .filter_map(|unit| {
            let (table, kind) = match unit.kind {
                UnitKind::Lib => ("lib", "static"),
                UnitKind::SharedLib => ("lib", "shared"),
                UnitKind::InterfaceLib => ("lib", "interface"),
                UnitKind::Bin => ("bin", "bin"),
                UnitKind::Dep(_) => return None,
            };
            Some(Target {
                name: unit.name.clone(),
                kind,
                line: manifest.locations.table(&format!("{table}.{}", unit.name)),
            })
        })
        .collect();
    targets.sort_by_key(|t| t.line);
    targets
}

fn tests(manifest: &Manifest, project: &Project) -> Vec<TestTable> {
    let file = |test: &TestUnit, entry: Option<&Path>| {
        // a table without `programs` is one program of all its `sources`
        let source = entry.or_else(|| test.unit.sources.first().map(|s| s.as_path()));
        compdb::absolute(&project.root, source.unwrap_or(Path::new("")))
    };
    let mut tests: Vec<TestTable> = project
        .configured
        .tests
        .iter()
        .map(|test| TestTable {
            table: test.name.clone(),
            lib: test.lib.clone(),
            labels: test.labels.clone(),
            line: manifest.locations.table(&test.origin),
            sources: test
                .unit
                .sources
                .iter()
                .map(|source| compdb::absolute(&project.root, source))
                .collect(),
            programs: test
                .programs
                .iter()
                .map(|program| Program {
                    name: program.name.clone(),
                    file: file(test, program.entry.as_deref()),
                })
                .collect(),
        })
        .collect();
    tests.sort_by_key(|t| t.line);
    tests
}
