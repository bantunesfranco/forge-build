//! Value types that appear in the manifest: macros and the closed enums.

use std::{fmt, str::FromStr, time::Duration};

use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::ConfigError;

// ---------------------------------------------------------------- Define

/// A preprocessor macro: `NAME` (`-DNAME`) or `NAME=value` (`-DNAME=value`).
/// `NAME=` (empty value) is different from `NAME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Define {
    pub name: String,
    pub value: Option<String>,
}

impl FromStr for Define {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (name, value) = match s.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (s, None),
        };
        let valid = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(format!("invalid macro name `{name}` in define `{s}`"));
        }
        Ok(Define {
            name: name.to_string(),
            value,
        })
    }
}

impl fmt::Display for Define {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.value {
            None => write!(f, "-D{}", self.name),
            Some(v) => write!(f, "-D{}={}", self.name, v),
        }
    }
}

/// Written as it is read: `NAME` or `NAME=value`.
impl Serialize for Define {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.value {
            None => s.serialize_str(&self.name),
            Some(v) => s.serialize_str(&format!("{}={v}", self.name)),
        }
    }
}

impl<'de> Deserialize<'de> for Define {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(de::Error::custom)
    }
}

// ---------------------------------------------------------------- manifest 0.3 enums

/// Declares a closed enum of manifest spellings with `FromStr`, `as_str` and `ALL`.
macro_rules! spelled_enum {
    ($name:ident, $what:literal, { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The manifest spelling.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }
        }

        impl FromStr for $name {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(format!(
                        concat!("invalid ", $what, " `{}`; expected one of: {}"),
                        s,
                        Self::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ")
                    )),
                }
            }
        }
    };
}

spelled_enum!(Opt, "opt", {
    None => "none",
    Size => "size",
    Speed => "speed",
    Max => "max",
});

spelled_enum!(Warnings, "warnings", {
    Off => "off",
    Default => "default",
    High => "high",
    All => "all",
});

spelled_enum!(Subsystem, "subsystem", {
    Console => "console",
    Windows => "windows",
});

spelled_enum!(LibKind, "lib kind", {
    Static => "static",
    Shared => "shared",
});

spelled_enum!(DepKind, "dependency kind", {
    HeaderOnly => "header-only",
    Sources => "sources",
    Cmake => "cmake",
    Prebuilt => "prebuilt",
    System => "system",
});

/// Raw flags are passed to the compiler verbatim, one argument per entry, so
/// they are checked when the manifest loads: no empty or whitespace-containing
/// entries (there is no shell to split them), and nothing Forge controls itself.
pub fn check_flag(field: &str, flag: &str) -> Result<(), ConfigError> {
    if flag.is_empty() {
        return Err(ConfigError::invalid(field, "empty entry"));
    }
    if flag.chars().any(char::is_whitespace) {
        return Err(ConfigError::invalid(
            field,
            format!(
                "`{flag}` contains whitespace; every entry is exactly one argument, so split it into separate entries"
            ),
        ));
    }
    if flag.starts_with("-M") || flag.starts_with("-o") || matches!(flag, "-c" | "-E" | "-S") {
        return Err(ConfigError::invalid(
            field,
            format!(
                "`{flag}` is controlled by Forge (output, dependency files, compile-only) and cannot be set here"
            ),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- duration

const DURATION_UNITS: &str = "ms, s, m or h";

/// The longest duration a manifest may write: a year. A larger one is a
/// mistake, and could not be added to the current time anyway.
const MAX_DURATION: Duration = Duration::from_secs(365 * 24 * 3600);

/// A duration such as `"500ms"`, `"30s"`, `"2m"` or `"1h"`: a whole number and
/// a unit, written together, greater than zero and at most a year.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let example = "e.g. \"30s\", \"2m\"";
    if s.is_empty() {
        return Err(format!(
            "empty duration; write a number and a unit, {example}"
        ));
    }
    if s.chars().any(char::is_whitespace) {
        return Err(format!(
            "`{s}` contains whitespace; write the number and the unit together, {example}"
        ));
    }
    if s.starts_with('-') {
        return Err(format!("`{s}`: a duration cannot be negative"));
    }
    let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (number, unit) = s.split_at(digits);
    if number.is_empty() {
        return Err(format!(
            "`{s}` has no number before the unit; write a number and a unit, {example}"
        ));
    }
    if unit.is_empty() {
        return Err(format!(
            "`{s}` has no unit (one of {DURATION_UNITS}), {example}"
        ));
    }
    if unit.starts_with('.') {
        return Err(format!(
            "`{s}`: a duration is a whole number and a unit; use a smaller unit instead (`1500ms`, not `1.5s`)"
        ));
    }
    let too_large = || format!("`{s}` is too large a duration (at most 1 year)");
    let n: u64 = number.parse().map_err(|_| too_large())?;
    if n == 0 {
        return Err(format!("`{s}`: a duration must be greater than zero"));
    }
    let d = match unit {
        "ms" => Some(Duration::from_millis(n)),
        "s" => Some(Duration::from_secs(n)),
        "m" => n.checked_mul(60).map(Duration::from_secs),
        "h" => n.checked_mul(3600).map(Duration::from_secs),
        other => {
            return Err(format!(
                "unknown unit `{other}` in `{s}` (expected {DURATION_UNITS})"
            ));
        }
    };
    d.filter(|d| *d <= MAX_DURATION).ok_or_else(too_large)
}

// ------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_enums_use_spec_spellings() {
        assert_eq!("max".parse::<Opt>(), Ok(Opt::Max));
        assert_eq!("default".parse::<Warnings>(), Ok(Warnings::Default));
        assert_eq!("windows".parse::<Subsystem>(), Ok(Subsystem::Windows));
        assert_eq!("header-only".parse::<DepKind>(), Ok(DepKind::HeaderOnly));
        let e = "headeronly".parse::<DepKind>().unwrap_err();
        assert!(e.contains("header-only") && e.contains("system"), "{e}");
        assert!("3".parse::<Opt>().is_err());
    }

    #[test]
    fn check_flag_rules() {
        assert!(check_flag("f", "-Wall").is_ok());
        assert!(check_flag("f", "").is_err());
        assert!(check_flag("f", "-O2 -g").is_err());
        assert!(check_flag("f", "-MD").is_err());
    }

    #[test]
    fn durations_have_a_whole_number_and_a_unit() {
        use std::time::Duration;
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert_eq!(parse_duration("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("1h"), Ok(Duration::from_secs(3600)));
        assert_eq!(parse_duration("007s"), Ok(Duration::from_secs(7)));
        assert_eq!(parse_duration("8760h"), Ok(Duration::from_secs(31_536_000)));
    }

    #[test]
    fn bad_durations_say_why() {
        let why = |s: &str| parse_duration(s).unwrap_err();
        assert!(why("0s").contains("greater than zero"), "{}", why("0s"));
        assert!(why("0ms").contains("greater than zero"));
        assert!(why("-5s").contains("negative"), "{}", why("-5s"));
        assert!(why("30").contains("no unit"), "{}", why("30"));
        assert!(why("30").contains("ms, s, m or h"));
        let e = why("2d");
        assert!(
            e.contains("unknown unit `d`") && e.contains("ms, s, m or h"),
            "{e}"
        );
        assert!(why("").contains("empty"));
        assert!(why("s").contains("number"), "{}", why("s"));
        assert!(why("1.5s").contains("whole number"), "{}", why("1.5s"));
        assert!(why("30 s").contains("whitespace"), "{}", why("30 s"));
        assert!(why("99999999999999999999s").contains("too large"));
        assert!(why(&format!("{}h", u64::MAX)).contains("too large"));
        assert!(why("18446744073709551615s").contains("too large"));
        assert!(why("8761h").contains("at most 1 year"));
        assert!(why("31536001s").contains("too large"));
        assert!(why("525601m").contains("too large"));
        assert!(why("31536000001ms").contains("too large"));
    }

    #[test]
    fn define_forms() {
        assert_eq!("NDEBUG".parse::<Define>().unwrap().to_string(), "-DNDEBUG");
        assert_eq!("LOL=1".parse::<Define>().unwrap().to_string(), "-DLOL=1");
        assert_eq!("E=".parse::<Define>().unwrap().value, Some(String::new()));
        assert_eq!("A=b=c".parse::<Define>().unwrap().value, Some("b=c".into()));
        assert!("".parse::<Define>().is_err());
        assert!("1X".parse::<Define>().is_err());
        assert!("A B".parse::<Define>().is_err());
    }
}
