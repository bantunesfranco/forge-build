//! What keys, values, conditions and tables mean, for someone who knows C++
//! but not forge. From `docs/manifest-spec.md`, and where that says nothing or
//! something else, from what forge does. Each is Markdown; completion shows
//! the first sentence.

use super::schema::TableKind;

pub struct KeyText {
    pub what: &'static str,
    /// What a table that does not write the key gets.
    pub default: std::option::Option<&'static str>,
}

/// The names that `${...}` takes besides `option.<name>`.
pub const LOOKUPS: &[&str] = &["os", "arch", "compiler", "profile", "triplet"];

/// `remove.` in front of a key.
pub const REMOVE: &str = "Takes entries out of a list after everything is merged: \
     `remove.defines = [\"NOMINMAX\"]` drops what `workspace` or a profile added. In a target's \
     own table, removing what is not there is an error.";

macro_rules! text {
    ($what:expr) => {
        &KeyText {
            what: $what,
            default: None,
        }
    };
    ($what:expr, $default:expr) => {
        &KeyText {
            what: $what,
            default: Some($default),
        }
    };
}

/// The key `key`, without its suffixes, in a table of `kind`; `None` if such a
/// table does not take it.
pub fn key(kind: TableKind, key: &str) -> std::option::Option<&'static KeyText> {
    use TableKind::{Bin, Dependency, Feature, Lib, Profile, Test, Workspace};
    kind.rules().rule(key)?;
    Some(match (kind, key) {
        (Dependency, "include") => text!(
            "Folders with its headers, relative to its source folder (`/I`, `-I`). What \
             `include.public` names is what the targets that use it search."
        ),
        (_, "include") => text!(
            "Folders searched for `#include` (`/I`, `-I`). `include.public` passes them on to \
             what depends on the target."
        ),
        (Profile, "defines") => text!(
            "Preprocessor macros, as `NAME` or `NAME=VALUE` (`/D`, `-D`). The dependencies that \
             forge builds get them too."
        ),
        (_, "defines") => text!("Preprocessor macros, as `NAME` or `NAME=VALUE` (`/D`, `-D`)."),
        (Profile, "flags") => text!(
            "Extra arguments for the compiler, one per entry, passed as written. The \
             dependencies that forge builds get them too."
        ),
        (_, "flags") => text!(
            "Extra arguments for the compiler, one per entry, passed as written. Those that \
             forge sets itself, such as `-o` and `-c`, are refused."
        ),
        (Lib, "link_flags") => text!(
            "Extra arguments for the linker, one per entry, passed as written. A static library \
             is not linked by itself: they are used where it is linked."
        ),
        (_, "link_flags") => {
            text!("Extra arguments for the linker, one per entry, passed as written.")
        }
        (_, "system") => text!(
            "Libraries of the operating system, by names that forge translates for each \
             platform, such as `threads`. With a condition, as in `system.windows`, an entry is \
             the name of the library itself (`winmm`)."
        ),
        (Workspace, "deps") => text!(
            "Libraries and dependencies of this manifest that every target uses. `deps.public` \
             passes them on to what depends on the target."
        ),
        (Feature, "deps") => text!(
            "Libraries and dependencies that whatever lists this feature uses too. `deps.public` \
             passes them on to what depends on it."
        ),
        (Dependency, "deps") => text!(
            "Libraries and dependencies of this manifest that this dependency needs. \
             `deps.public` passes them on to the targets that use it."
        ),
        (_, "deps") => text!(
            "Libraries and dependencies of this manifest that this target uses. `deps.public` \
             passes them on to what depends on it."
        ),
        (Workspace, "sources") => text!(
            "C and C++ files that every target compiles, as patterns such as `src/**/*.cpp`, \
             relative to the manifest's folder."
        ),
        (Lib, "sources") => text!(
            "The C and C++ files of the library, as patterns such as `src/**/*.cpp`, relative \
             to `root`. A library without them is header-only, and needs `include`."
        ),
        (Test, "sources") => text!(
            "C and C++ files of the test, as patterns, relative to `root`. Without `programs` \
             they make one program; with it they are linked into each of them."
        ),
        (_, "sources") => text!(
            "The C and C++ files of the program, as patterns such as `src/**/*.cpp`, relative \
             to `root`. A program needs some."
        ),
        (Workspace, "features") => {
            text!("Features applied to every target, each declared in a `[feature.<name>]` table.")
        }
        (Dependency, "features") => text!(
            "Features applied to this dependency, each declared in a `[feature.<name>]` table. \
             Their public settings reach every target that uses it."
        ),
        (_, "features") => {
            text!("Features to apply, each declared in a `[feature.<name>]` table.")
        }
        (Workspace, "warnings") => text!(
            "How many warnings the compiler gives for the code of every target. Dependencies \
             are not affected.",
            "what the compiler does by itself"
        ),
        (Profile, "warnings") => text!(
            "How many warnings the compiler gives in this profile for your own targets. \
             Dependencies are not affected, and a target's own `warnings` wins.",
            "what the compiler does by itself"
        ),
        (_, "warnings") => text!(
            "How many warnings the compiler gives for this target's own code. Dependencies are \
             not affected.",
            "what the compiler does by itself"
        ),
        (Workspace | Profile, "warnings_as_errors") => text!(
            "Whether a warning in a target's own code stops the build. Dependencies are not \
             affected.",
            "`false`"
        ),
        (_, "warnings_as_errors") => {
            text!(
                "Whether a warning in this target's own code stops the build.",
                "`false`"
            )
        }
        (Workspace, "opt") => text!(
            "Has no effect here: every profile has an `opt` of its own, which wins. Set it in a \
             `[profile.<name>]` table or in a target."
        ),
        (Profile, "opt") => text!(
            "How much the compiler optimizes in this profile, dependencies too. A target's own \
             `opt` wins.",
            "`none` in `debug` and in profiles of your own, `max` in `release`, `speed` in \
             `relwithdebinfo`"
        ),
        (_, "opt") => text!(
            "How much the compiler optimizes this target's own code, in place of the profile's \
             `opt`. Code in headers follows the file that includes it.",
            "the profile's"
        ),
        (Lib, "output") => text!(
            "The file name of the library, without `lib` or the extension. A name, not a path.",
            "the name of the library"
        ),
        (_, "output") => text!(
            "The file name of the program, without the extension. A name, not a path.",
            "the name of the program"
        ),
        (_, "subsystem") => text!(
            "Whether the program is a console program on Windows; ignored elsewhere.",
            "`console`"
        ),
        (Dependency, "root") => text!(
            "A folder inside the dependency's source that `files`, `include` and `lib_dir` \
             start from.",
            "the source folder itself"
        ),
        (Lib, "root") => text!(
            "The folder that `sources` and `include` of this table start from, relative to the \
             manifest's folder.",
            "the manifest's folder"
        ),
        (Test, "root") => text!(
            "The folder that `sources`, `programs` and `include` of this table start from, \
             relative to the manifest's folder.",
            "the manifest's folder"
        ),
        (Bin, "root") => text!(
            "The folder that `sources` and `include` of this table start from, relative to the \
             manifest's folder.",
            "the manifest's folder"
        ),
        (Lib, "kind") => text!("Whether the library is static or shared.", "`static`"),
        (_, "kind") => text!("How the dependency is built. It has to be written."),
        (_, "name") => text!(
            "The name of the project. `forge install` writes it into the package files of \
             installed libraries."
        ),
        (_, "version") => text!(
            "The version of the project. `forge install` writes it into the package files of \
             installed libraries."
        ),
        (_, "c") => text!("The C standard for all C files. It has to be set if there are any."),
        (_, "cxx") => {
            text!("The C++ standard for all C++ files. It has to be set if there are any.")
        }
        (_, "requires") => text!(
            "The oldest version of forge that builds this project, as in `{ tool = \">=0.4\" }`.",
            "any version"
        ),
        (_, "programs") => text!(
            "Patterns for files that are each a test program of their own, linked with all of \
             `sources`."
        ),
        (_, "labels") => text!(
            "Names to select tests by, as in `forge test -l unit`. A label cannot contain `:`."
        ),
        (_, "args") => text!(
            "Arguments for every program of this table, before the ones given to `forge test` \
             after `--`."
        ),
        (_, "timeout") => text!(
            "How long each program may run before it counts as failed, as a number and a unit: \
             `\"500ms\"`, `\"30s\"`, `\"2m\"` or `\"1h\"`.",
            "no limit"
        ),
        (_, "debug_info") => text!(
            "Whether the compiler writes information for a debugger, for dependencies too.",
            "`true` in `debug` and `relwithdebinfo`, `false` in `release`; a profile of your own \
             starts as `debug`"
        ),
        (_, "asserts") => text!(
            "Whether `assert` checks anything. `false` defines `NDEBUG`, for dependencies too.",
            "`true` in `debug`, `false` in `release` and `relwithdebinfo`; a profile of your own \
             starts as `debug`"
        ),
        (_, "lto") => text!(
            "Link-time optimization: the compiler also optimizes across files when linking. For \
             dependencies too.",
            "`true` in `release`, `false` in `debug` and `relwithdebinfo`; a profile of your own \
             starts as `debug`"
        ),
        (_, "when") => text!(
            "Limits the feature to some platforms, as in `{ os = \"windows\", compiler = \
             \"msvc\" }`, all of which must match. If an option picks a table whose `when` does \
             not match, forge stops with an error.",
            "every platform"
        ),
        (_, "files") => text!(
            "The files to compile, as patterns relative to the source folder. For `kind = \
             \"sources\"`, which needs them."
        ),
        (_, "libs") => text!(
            "Names of the libraries to link, without `lib` or extension: `\"foo\"` finds \
             `foo.lib` or `libfoo.a`. For `kind = \"prebuilt\"`."
        ),
        (_, "lib_dir") => text!(
            "The folder with the libraries, relative to the source folder. For `kind = \
             \"prebuilt\"`; lookups such as `${arch}` pick the folder of the platform.",
            "the source folder"
        ),
        (_, "options") => text!(
            "CMake cache variables, as `-D` would set them: `{ BUILD_TESTS = false }`. For \
             `kind = \"cmake\"`; those of `options.linux` are added for Linux."
        ),
        (_, "expose") => text!(
            "What to link from the dependency, as in `{ target = \"glfw\" }`; a list takes \
             several. CMake targets for `kind = \"cmake\"`, library names for `prebuilt`."
        ),
        (_, "find") => text!(
            "The name of an installed package, as pkg-config or CMake knows it, such as \
             `OpenGL`. Needed for `kind = \"system\"`, and only used by it."
        ),
        (_, "alias") => text!(
            "Other names for `${os}`, `${arch}` and `${compiler}` inside this dependency, to \
             match how its folders are named: `{ arch = { x86_64 = \"x64\" } }`. Conditions are \
             not affected."
        ),
        (_, "system_headers") => text!(
            "Whether its headers are system headers, whose warnings the compiler leaves out.",
            "`true`"
        ),
        (_, "git") => text!(
            "The git repository to fetch the source from. It needs `rev`; write `git` or \
             `path`, not both."
        ),
        (_, "rev") => text!(
            "The tag, branch or commit of `git` to use. `project.lock` keeps the exact commit \
             until `forge update`."
        ),
        (_, "path") => text!(
            "A folder with the source of the dependency, relative to the manifest's folder. \
             Write it in place of `git`."
        ),
        (_, "type") => text!("The kind of value the option holds. It has to be written."),
        (_, "values") => text!("The values of an `enum` option, which needs them."),
        (_, "default") => text!(
            "The value when none is given with `--opt`. With a condition, as in \
             `default.arm64`, it is the value for those builds.",
            "none: then `--opt name=value` is needed"
        ),
        (_, "doc") => text!("What the option is for, for those who set it."),
        // A key without a text of its own; the test finds it.
        _ => return None,
    })
}

/// What the value `value` of the key `key` means.
pub fn value(key: &str, value: &str) -> std::option::Option<&'static str> {
    Some(match (key, value) {
        ("opt", "none") => "No optimization: `/Od` with MSVC, `-O0` with gcc and clang.",
        ("opt", "size") => "Optimizes for small code: `/O1` with MSVC, `-Os` with gcc and clang.",
        ("opt", "speed") => "Optimizes for speed: `/O2` with MSVC, `-O2` with gcc and clang.",
        ("opt", "max") => "Optimizes the most: `/O2 /Ob3` with MSVC, `-O3` with gcc and clang.",
        ("warnings", "off") => "No warnings: `/W0` with MSVC, `-w` with gcc and clang.",
        ("warnings", "default") => "`/W3` with MSVC; nothing is added for gcc and clang.",
        ("warnings", "high") => {
            "Many warnings: `/W4` with MSVC, `-Wall -Wextra` with gcc and clang."
        }
        ("warnings", "all") => {
            "The most warnings: `/Wall` with MSVC, `-Wall -Wextra -Wpedantic` with gcc and clang."
        }
        ("subsystem", "console") => "A console program, which is what the linker makes by itself.",
        ("subsystem", "windows") => {
            "No console window on Windows: `/SUBSYSTEM:WINDOWS` (`-mwindows` with gcc), and \
             `main` is still where it starts. Ignored elsewhere."
        }
        ("kind", "static") => {
            "A static library (`.lib`, `.a`), copied into what links it. This is the default."
        }
        ("kind", "shared") => {
            "A shared library (`.dll`, `.so`, `.dylib`). Only what you mark is exported: forge \
             defines `<NAME>_SHARED` and `<NAME>_BUILDING` for your export macro."
        }
        ("kind", "header-only") => {
            "Only headers: nothing is compiled, and its `include` folders are searched."
        }
        ("kind", "sources") => "The files in `files` are compiled into a static library.",
        ("kind", "cmake") => "Configured and built with CMake; `expose` names the targets to link.",
        ("kind", "prebuilt") => {
            "Libraries that are built already: `libs` names them and `lib_dir` says where they \
             are."
        }
        ("kind", "system") => {
            "A package installed on this computer, which `find` names. It is looked up with \
             pkg-config, then with CMake."
        }
        ("type", "bool") => "`true` or `false`.",
        ("type", "enum") => "One of the strings in `values`.",
        ("type", "string") => "Any text.",
        ("type", "int") => "A whole number.",
        ("c", "89") => "C89: `-std=c89`. Not available with MSVC, which starts at C11.",
        ("c", "99") => "C99: `-std=c99`. Not available with MSVC, which starts at C11.",
        ("c", "11") => "C11: `/std:c11` with MSVC, `-std=c11` with gcc and clang.",
        ("c", "17") => "C17: `/std:c17` with MSVC, `-std=c17` with gcc and clang.",
        ("c", "23") => "C23: `/std:clatest` with MSVC, `-std=c23` with gcc and clang.",
        ("cxx", "11") => "C++11: `-std=c++11`. Not available with MSVC, which starts at C++14.",
        ("cxx", "14") => "C++14: `/std:c++14` with MSVC, `-std=c++14` with gcc and clang.",
        ("cxx", "17") => "C++17: `/std:c++17` with MSVC, `-std=c++17` with gcc and clang.",
        ("cxx", "20") => "C++20: `/std:c++20` with MSVC, `-std=c++20` with gcc and clang.",
        ("cxx", "23") => "C++23: `/std:c++latest` with MSVC, `-std=c++23` with gcc and clang.",
        ("system", "opengl") => {
            "OpenGL: `opengl32` on Windows, `GL` on Linux and BSD, the `OpenGL` framework on \
             macOS."
        }
        ("system", "threads") => "Threads: `pthread` on Linux and BSD; nothing to link elsewhere.",
        ("system", "dl") => {
            "Loading shared libraries at run time: `dl` on Linux; nothing to link elsewhere."
        }
        ("system", "sockets") => "Sockets: `ws2_32` on Windows; nothing to link elsewhere.",
        ("system", "math") => {
            "The C math functions: `m` on Linux and BSD; nothing to link elsewhere."
        }
        ("system", "window") => {
            "What a window needs: `gdi32`, `user32` and `shell32` on Windows, `Cocoa`, `IOKit` \
             and `CoreVideo` on macOS; nothing on Linux and BSD."
        }
        ("warnings_as_errors", "true") => {
            "A warning stops the build: `/WX` with MSVC, `-Werror` with gcc and clang."
        }
        ("warnings_as_errors", "false") => "Warnings do not stop the build.",
        ("debug_info", "true") => {
            "Writes debug information: `/Zi` and `/DEBUG` with MSVC, `-g` with gcc and clang."
        }
        ("debug_info", "false") => "No debug information.",
        ("asserts", "true") => "`assert` checks: forge does not define `NDEBUG`.",
        ("asserts", "false") => "`assert` does nothing: forge defines `NDEBUG`.",
        ("lto", "true") => {
            "Link-time optimization: `/GL` and `/LTCG` with MSVC, `-flto` with gcc, \
             `-flto=thin` with clang."
        }
        ("lto", "false") => "No link-time optimization.",
        ("system_headers", "true") => {
            "Warnings in its headers are not shown (`/external:I`, `-isystem`)."
        }
        ("system_headers", "false") => "Its headers are warned about like your own.",
        _ => return None,
    })
}

/// When a key with the condition `name` applies.
pub fn condition(name: &str) -> std::option::Option<&'static str> {
    Some(match name {
        "windows" => "Only in builds for Windows.",
        "linux" => "Only in builds for Linux.",
        "macos" => "Only in builds for macOS.",
        "bsd" => "Only in builds for a BSD system.",
        "msvc" => "Only with Microsoft's compiler, `cl`.",
        "gcc" => "Only with gcc.",
        "clang" => "Only with clang, which here is neither Apple clang nor clang-cl.",
        "apple_clang" => "Only with Apple clang, the compiler of Xcode.",
        "clang_cl" => "Only with clang-cl, the clang that takes MSVC's flags.",
        "gcc_like" => "Only with gcc, clang or Apple clang, which take flags such as `-Wall`.",
        "msvc_like" => "Only with MSVC or clang-cl, which take flags such as `/W4`.",
        "x86_64" => "Only in builds for 64-bit x86 processors.",
        "x86" => "Only in builds for 32-bit x86 processors.",
        "arm64" => "Only in builds for 64-bit ARM processors.",
        "arm" => "Only in builds for 32-bit ARM processors.",
        _ => return None,
    })
}

/// `public` or `private` after a key.
pub fn visibility(name: &str) -> std::option::Option<&'static str> {
    Some(match name {
        "public" => "Applies to this target and to everything that depends on it.",
        "private" => {
            "Applies to this target's own compile only, which is the default. The `system` and \
             `link_flags` of a static library still reach what links it."
        }
        _ => return None,
    })
}

/// The key `name` in the table that is the value of `key`.
pub fn inner(key: &str, name: &str) -> std::option::Option<&'static str> {
    Some(match (key, name) {
        ("when", "os") => "The operating system the build has to be for.",
        ("when", "compiler") => "The compiler the build has to use; `gcc_like` and such do too.",
        ("when", "arch") => "The processor the build has to be for.",
        ("alias", "os") => "Other names for operating systems in `${os}`.",
        ("alias", "compiler") => "Other names for compilers in `${compiler}`.",
        ("alias", "arch") => "Other names for processors in `${arch}`.",
        ("requires", "tool") => "The oldest version of forge, written `\">=0.4\"`.",
        ("expose", "target") => "The CMake target or library to link, or a list of them.",
        _ => return None,
    })
}

/// What `${name}` stands for.
pub fn lookup(name: &str) -> std::option::Option<&'static str> {
    Some(match name {
        "os" => {
            "The operating system the build is for: `windows`, `linux`, `macos` or `bsd`, or \
             its `alias` in a dependency."
        }
        "arch" => {
            "The processor the build is for: `x86_64`, `x86`, `arm64` or `arm`, or its `alias` \
             in a dependency."
        }
        "compiler" => {
            "The compiler: `msvc`, `gcc`, `clang`, `apple_clang` or `clang_cl`, or its `alias` \
             in a dependency."
        }
        "profile" => "The name of the profile being built, such as `debug`.",
        "triplet" => "Processor, system and compiler together, such as `x86_64-windows-msvc`.",
        _ => return None,
    })
}

/// What a table of `kind` is for.
pub fn table(kind: TableKind) -> &'static str {
    match kind {
        TableKind::Workspace => {
            "Settings for the whole project. Every library, program and test gets them; \
             dependencies do not."
        }
        TableKind::Option => {
            "A setting for whoever builds to choose, with `--opt name=value`. The manifest reads \
             it as `${option.name}`."
        }
        TableKind::Feature => {
            "Settings with a name, applied to the targets and dependencies that list it in \
             `features`. A feature with the name of an option has one table per value, and the \
             chosen one applies."
        }
        TableKind::Profile => {
            "Settings for one kind of build, chosen with `-p`. `debug` (the default), `release` \
             and `relwithdebinfo` exist already, and a profile of your own starts as `debug`."
        }
        TableKind::Dependency => {
            "Code from elsewhere: a git repository, a folder or an installed package. Targets \
             use it by naming it in `deps`."
        }
        TableKind::Lib => "A library, static or shared.",
        TableKind::Bin => "A program.",
        TableKind::Test => {
            "Test programs, built and run by `forge test`. A `[lib.<lib>.test.<name>]` sees \
             all that the library's own code sees; a `[test.<name>]` sees what its `deps` give \
             it."
        }
    }
}

/// The first sentence of `text`, as plain text on one line.
pub fn summary(text: &str) -> String {
    let end = text.find(". ").map_or(text.len(), |i| i + 1);
    text[..end].replace('`', "")
}

#[cfg(test)]
mod tests;
