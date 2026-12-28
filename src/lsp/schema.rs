//! What goes where in a manifest, from the tables that forge checks it with.

use crate::config::schema::{self as forge, OPTION_TYPES, Rules};
use crate::config::types::{DepKind, LibKind, Opt, Subsystem, Warnings};
use crate::configure::system_libs::LOGICAL;
use crate::configure::{C_STANDARDS, CXX_STANDARDS};

/// What a table header declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    Workspace,
    Option,
    Feature,
    Profile,
    Dependency,
    Lib,
    Bin,
    Test,
}

impl TableKind {
    /// `None` for a path that is no table with keys of its own.
    pub fn of(path: &[String]) -> std::option::Option<TableKind> {
        // None has more, and a header being typed may have very many.
        if path.len() > 4 {
            return None;
        }
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        Some(match path[..] {
            ["workspace"] => Self::Workspace,
            ["option", _] => Self::Option,
            ["feature", _] | ["feature", _, _] => Self::Feature,
            ["profile", _] => Self::Profile,
            ["dependency", _] => Self::Dependency,
            ["lib", _] => Self::Lib,
            ["bin", _] => Self::Bin,
            ["test", _] | ["lib", _, "test", _] => Self::Test,
            _ => return None,
        })
    }

    /// The keys that forge takes in such a table.
    pub(crate) fn rules(self) -> &'static Rules {
        match self {
            Self::Workspace => &forge::WORKSPACE_RULES,
            Self::Option => &forge::OPTION_RULES,
            Self::Feature => &forge::FEATURE_RULES,
            Self::Profile => &forge::PROFILE_RULES,
            Self::Dependency => &forge::DEPENDENCY_RULES,
            Self::Lib => &forge::LIB_RULES,
            Self::Bin => &forge::BIN_RULES,
            Self::Test => &forge::TEST_RULES,
        }
    }
}

/// The kind of table that a header is for, also of one that is not finished,
/// such as `[lib]`.
pub fn of_header(path: &[String]) -> std::option::Option<TableKind> {
    match path {
        [section] => Some(match section.as_str() {
            "workspace" => TableKind::Workspace,
            "option" => TableKind::Option,
            "feature" => TableKind::Feature,
            "profile" => TableKind::Profile,
            "dependency" => TableKind::Dependency,
            "lib" => TableKind::Lib,
            "bin" => TableKind::Bin,
            "test" => TableKind::Test,
            _ => return None,
        }),
        [lib, _, test] if lib == "lib" && test == "test" => Some(TableKind::Test),
        _ => TableKind::of(path),
    }
}

/// What the value of a key, or an entry of it, may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    Fixed(Vec<&'static str>),
    Bool,
    Names(NameKind),
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    /// What `deps` lists: libraries and dependencies.
    Dependencies,
    Features,
}

/// The values of the key `name`, without its suffixes, in a table of `kind`.
pub fn values(kind: TableKind, name: &str) -> Values {
    use TableKind::{Dependency, Lib, Workspace};
    if kind.rules().rule(name).is_none() {
        return Values::Free;
    }
    let fixed = |values: Vec<&'static str>| Values::Fixed(values);
    match (kind, name) {
        (Lib, "kind") => fixed(LibKind::ALL.iter().map(|v| v.as_str()).collect()),
        (Dependency, "kind") => fixed(DepKind::ALL.iter().map(|v| v.as_str()).collect()),
        (TableKind::Option, "type") => fixed(OPTION_TYPES.iter().map(|&(name, _)| name).collect()),
        (Workspace, "c") => fixed(C_STANDARDS.to_vec()),
        (Workspace, "cxx") => fixed(CXX_STANDARDS.to_vec()),
        (_, "opt") => fixed(Opt::ALL.iter().map(|v| v.as_str()).collect()),
        (_, "warnings") => fixed(Warnings::ALL.iter().map(|v| v.as_str()).collect()),
        (_, "subsystem") => fixed(Subsystem::ALL.iter().map(|v| v.as_str()).collect()),
        (_, "system") => fixed(LOGICAL.to_vec()),
        (_, "warnings_as_errors" | "debug_info" | "asserts" | "lto" | "system_headers") => {
            Values::Bool
        }
        (_, "deps") => Values::Names(NameKind::Dependencies),
        (_, "features") => Values::Names(NameKind::Features),
        _ => Values::Free,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(dotted: &str) -> std::option::Option<TableKind> {
        let path: Vec<String> = dotted.split('.').map(str::to_owned).collect();
        TableKind::of(&path)
    }

    #[test]
    fn the_kind_of_a_table() {
        use TableKind::*;
        for (path, kind) in [
            ("workspace", Workspace),
            ("option.simd", Option),
            ("feature.f", Feature),
            ("feature.simd.avx2", Feature),
            ("profile.release", Profile),
            ("dependency.glm", Dependency),
            ("lib.a", Lib),
            ("lib.a.test.unit", Test),
            ("bin.a", Bin),
            ("test.t", Test),
        ] {
            assert_eq!(of(path), Some(kind), "{path}");
        }
        for path in [
            "",
            "lib",
            "feature",
            "workspace.requires",
            "lib.a.test",
            "lib.a.b",
            "bin.a.test.t",
            "dependency.d.alias",
            "other.a",
        ] {
            assert_eq!(of(path), None, "{path}");
        }
        assert_eq!(TableKind::of(&[]), None);
    }

    #[test]
    fn values_of_a_key() {
        use TableKind::*;
        let fixed = |v: &[&'static str]| Values::Fixed(v.to_vec());
        assert_eq!(values(Lib, "opt"), fixed(&["none", "size", "speed", "max"]));
        assert_eq!(values(Lib, "kind"), fixed(&["static", "shared"]));
        assert_eq!(
            values(Dependency, "kind"),
            fixed(&["header-only", "sources", "cmake", "prebuilt", "system"])
        );
        assert_eq!(
            values(Option, "type"),
            fixed(&["bool", "enum", "string", "int"])
        );
        assert_eq!(values(Bin, "subsystem"), fixed(&["console", "windows"]));
        assert_eq!(
            values(Workspace, "c"),
            fixed(&["89", "99", "11", "17", "23"])
        );
        assert_eq!(values(Profile, "lto"), Values::Bool);
        assert_eq!(values(Dependency, "system_headers"), Values::Bool);
        assert_eq!(values(Test, "deps"), Values::Names(NameKind::Dependencies));
        assert_eq!(
            values(Workspace, "features"),
            Values::Names(NameKind::Features)
        );
        assert_eq!(values(Lib, "output"), Values::Free);
        // A key that the table does not take has no values.
        assert_eq!(values(Lib, "subsystem"), Values::Free);
        assert_eq!(values(Profile, "deps"), Values::Free);
    }
}
