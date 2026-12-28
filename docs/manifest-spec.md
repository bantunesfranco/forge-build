# Manifest Spec (draft 0.5)

A declarative build manifest for native C/C++ projects. It targets multiple
operating systems, compilers and architectures without conditionals,
expressions, or scripting.

## Changes from 0.4

| Area       | Change                                                                                                     |
| ---------- | ---------------------------------------------------------------------------------------------------------- |
| Tests      | `[test.<name>]` and `[lib.<lib>.test.<name>]` tables declare test programs run by `forge test`. `test` is reserved in `lib` tables (6.6) |
| Validation | Rows for test tables (12)                                                                                  |

## Changes from 0.3 to 0.4

| Area             | Change                                                                                                     |
| ---------------- | ---------------------------------------------------------------------------------------------------------- |
| Shared libraries | `lib` accepts `kind = "static" \| "shared"` (default `static`). Outputs, exports, linking and run-time lookup are defined in 6.5 |
| Removal          | `remove.*` in `workspace` or a profile skips targets that do not have the value (4.4)                      |
| Validation       | Rows for `kind` and for a static library linked both directly and through a shared library (12)            |
| Deferred         | Shared dependencies (`cmake` shared targets, prebuilt shared libraries) and library versioning (15) |

## 1. Goals and non-goals

### Goals

- A target's full configuration is readable top to bottom in one table.
- Platform differences are data, not control flow.
- Intent is expressed with abstract settings (`warnings = "high"`), and raw
  flags are the exception.
- One consistent shape for every key: visibility, conditions, merging.
- Reproducible builds by default (lockfile).
- Interoperable with existing layouts. Naming differences between ecosystems
  are handled by data (aliases), not by the manifest author writing branches.

### Non-goals

- No `if` / `else`, boolean expressions, variables, functions or includes.
- No arbitrary scripting hooks in the manifest.
- No attempt to be a general-purpose build language. Anything that cannot be
  expressed declaratively belongs in a build plugin, outside the manifest.

## 2. File layout

| File           | Purpose                                                       |
| -------------- | ------------------------------------------------------------- |
| `project.toml` | The manifest (this spec)                                      |
| `project.lock` | Resolved dependency commits and hashes (generated, committed) |

The manifest is TOML. Top-level tables, in conventional order:
`workspace`, `option.*`, `feature.*`, `profile.*`, `dependency.*`,
`lib.*`, `bin.*`, `test.*`. Tests of a library are written under it, as
`lib.<name>.test.*` (6.6).

Unknown tables, unknown keys and unknown condition names are **errors**, never
silently ignored.

## 3. Core model

| Concept       | Meaning                                                                       |
| ------------- | ----------------------------------------------------------------------------- |
| `workspace`   | Project metadata and defaults inherited by every `lib` and `bin`              |
| `lib` / `bin` | A buildable target (static or shared library / executable)                    |
| `test`        | One or more test programs, built only for `forge test` (6.6)                  |
| `dependency`  | External code, fetched and exposed to targets                                 |
| `option`      | A typed, user-selectable setting (CLI or cache)                               |
| `feature`     | A named bundle of defines, flags and libs, applied to targets or dependencies |
| `profile`     | Per-build-type settings (`debug`, `release`, ...)                             |

## 4. Key grammar

Every configuration key has the form:

```md
key[.visibility][.condition]
```

Both parts are optional, and the order is fixed (visibility, then condition).

```toml
defines                 = ["A"]        # private, unconditional
defines.public          = ["B"]        # public, unconditional
defines.windows         = ["C"]        # private, only on Windows
defines.public.macos    = ["D"]        # public, only on macOS
```

A dotted key inside a table body is read as one flat name: `defines.public.macos`
is a single key, and `defines` may sit next to `defines.public` in the same
table. The file is therefore only lexically TOML. Forge reads it with its own
reader, and generic TOML tools, editors and linters may flag these tables.

### 4.1 Visibility

| Value     | Meaning                                                  |
| --------- | -------------------------------------------------------- |
| `private` | Applies to this target only (**default**)                |
| `public`  | Applies to this target and everything that depends on it |

Visibility applies to: `defines`, `include`, `flags`, `link_flags`, `system`,
`deps`. It does not apply to `sources`, `features` or scalar keys.

Anything that changes type layout or code generation (SIMD defines and flags,
ABI-affecting macros) must be `public`, so that consumers compile identically.
The tool warns when a `private` flag in a library is known to be
ABI-affecting.

### 4.2 Conditions

A condition is **one name** drawn from a fixed vocabulary. The three axes have
disjoint names, so the axis is inferred from the name.

| Axis       | Values                                                                                                                               |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `os`       | `windows`, `linux`, `macos`, `bsd`                                                                                                   |
| `compiler` | `msvc`, `gcc`, `clang`, `apple_clang`, `clang_cl`, plus groups `gcc_like` (gcc, clang, apple_clang) and `msvc_like` (msvc, clang_cl) |
| `arch`     | `x86_64`, `x86`, `arm64`, `arm`                                                                                                      |

Rules:

- Exactly **one** condition per key. There is no `windows.x86_64`.
  Combined cases use a `when` table on a feature (7.3).
- Conditions never nest and never negate (`not`, `!=` do not exist).
- A group (`gcc_like`) and a member (`clang`) may both match. See merging.
- `os` and `arch` describe the **target** platform, never the host (11.1).
- Conditions always use the vocabulary above. Aliases (4.6) never affect them.

### 4.3 Merging and precedence

Values come from three layers, applied in this order:

1. `workspace`
2. the active `profile`
3. the target's own table

Inside each layer, keys are resolved in this order:

1. Unconditional key
2. `os` conditions
3. `compiler` conditions (groups first, then specific members)
4. `arch` conditions

Then:

- **Lists append** in layer order, then in condition order. Lists that name
  things (`include`, `defines`, `system`, `deps`, `sources`, ...) drop
  duplicates (first occurrence wins).
- **Argument lists** (`flags`, `link_flags`, and a test's `args`) are
  concatenated in the same order. Their entries are never compared one by one,
  because a flag may take the next entry as its value (`-isystem`, `dir`): a
  list is kept whole, repeats included.
- A command takes each list of `flags` or `link_flags` **once**, however many
  ways it reaches it. A list is what one key of one table writes (`flags` of
  `workspace`, `link_flags.linux` of a profile, `flags.public` of a feature or a
  dependency), or what `pkg-config` or CMake answers for one dependency. So the
  `link_flags` of `workspace` are on a link line once, not once for every `lib`
  in it, and the public `flags` of a feature that reach a target directly and
  through a dependency are there once. Two lists that write the same entries
  both count. Where a unit's copy of a list has other entries (a `remove.*`, or
  a lookup that an `alias` renames), it counts as another list.
- **Scalars** (`warnings`, `opt`, ...): the last matching value wins. Across
  layers this means **target > profile > workspace**. Within a layer, more
  specific conditions beat less specific ones.
- Lists never replace. To drop an inherited value, use a `remove.*` key (4.4).

### 4.4 Removal

Rare, but needed when inheriting from `workspace` or a profile:

```toml
remove.defines = ["NOMINMAX"]      # same visibility/condition suffixes allowed
remove.flags   = ["-Wshadow", ["-isystem", "third_party/old"]]
```

`remove.*` is applied after merging, to the merged list of the same key and
visibility, private where the key names none. `remove.flags` and
`remove.link_flags` are the exception: without `.private` or `.public` they
search both lists, each on its own, so a sequence never spans the two; with one
of them they search only that list. No removal reaches what a dependency passes
on. Each entry of the list is one removal:

- A **string** removes every entry equal to it, wherever it appears: removing
  `-isystem` removes every `-isystem`. From a test's `args` it removes only the
  first.
- An **array of strings** is a sequence, and only `remove.flags` and
  `remove.link_flags` take one. It removes those entries only where they are
  next to each other in that order in the merged list, so
  `["-isystem", "third_party/old"]` leaves `-isystem third_party/new` alone.
  Every occurrence is removed, from left to right and without overlap. The
  entries of an occurrence may come from several tables: what counts is that the
  command would see them next to each other.

An array in any other `remove.*` key, an empty array and an array with an entry
that is not a string are errors.

In a target's own table a removal may only name a value or sequence that is
present (in any of the lists it searches), and removing one that is not is an
error. In `workspace` or a profile, a removal applies to every target, so a
target that does not have it is skipped instead; one that no target has is
warned about.

### 4.5 Lookups

Lookups are the only interpolation in the format. Each is a pure, read-only
string substitution with no defaults and no operators.

| Lookup             | Value                                                                                  |
| ------------------ | -------------------------------------------------------------------------------------- |
| `${option.<name>}` | The resolved value of an option (7.1)                                                  |
| `${os}`            | Target os name from the 4.2 vocabulary                                                 |
| `${arch}`          | Target arch name from the 4.2 vocabulary                                               |
| `${compiler}`      | Concrete compiler name from the 4.2 vocabulary (never a group)                         |
| `${profile}`       | Active profile name (`debug`, `release`, ...)                                          |
| `${triplet}`       | `<arch>-<os>-<compiler>`, for example `x86_64-windows-msvc`, `arm64-macos-apple_clang` |

Rules:

- A lookup may appear anywhere a **value** is expected: strings, list items,
  scalar values. It may not appear in keys or table names.
- Lookups are evaluated after option resolution and are not recursive.
- Composition beyond plain substitution inside a string (`lib/${os}-${arch}`)
  is allowed, since it is still substitution.
- An unknown lookup is an error.
- Inside a dependency that declares `alias` (4.6), `${os}`, `${arch}` and
  `${compiler}` yield the aliased names, and `${triplet}` is built from the
  aliased components. Everywhere else they yield vocabulary names.
- `${option.*}` and `${profile}` are never aliased.

### 4.6 Aliases

Ecosystems name the same platform differently (`x64`, `amd64`, `x86_64`;
`macos`, `darwin`, `osx`). An `alias` table renames the components of
`${os}`, `${arch}` and `${compiler}` for the lookups inside **one dependency**,
so a vendored layout can be consumed as-is.

```toml
alias = { arch = { x86_64 = "x64", arm64 = "aarch64" },
          os   = { macos = "darwin" } }
```

Rules:

- `alias` is an inline table. Its keys are `os`, `arch` and `compiler`. Each
  value maps vocabulary names to replacement strings.
- Source names must be concrete values from 4.2. Groups (`gcc_like`) are not
  allowed as sources.
- Names not listed pass through unchanged.
- Aliases are static data. They rewrite lookups **only**. They never affect
  conditions, `when` guards, option values or the lockfile.
- Aliases apply to the keys of the dependency that declares them, and to
  nothing else. There is no workspace-level or global alias.
- `alias` takes no visibility or condition suffixes.
- The naming belongs to the vendor's layout, so it belongs to the dependency.

## 5. `workspace`

Defaults for every `lib` and `bin`. Any key that both take may appear here,
except `root`, `output` and `opt`. Values merge with each target's own values
using the rules in 4.3. Workspace values are not applied to `dependency` entries.

`opt` is an error here: every profile sets its own (section 8), which would
always win. Set it in a profile or in a target.

```toml
[workspace]
name     = "ft_vox"
version  = "1.0.0"
c        = "11"
cxx      = "20"
requires = { tool = ">=0.1" }

warnings = "high"
defines.public.windows = ["NOMINMAX", "WIN32_LEAN_AND_MEAN"]
```

The workspace **may set public keys**. A `defines.public.*` entry here is
public on every target, so a single line replaces repeating it per target.
A key without `.public` is private on each target.

## 6. Targets (`lib`, `bin`) and tests

```toml
[lib.engine]
root           = "engine"
sources        = ["srcs/**/*.cpp"]
include.public = ["incs"]
deps.public    = ["glad", "glfw", "glm", "stb"]
system.public  = ["opengl", "threads"]
defines.public = ["GLM_FORCE_INLINE", "GLM_ENABLE_EXPERIMENTAL"]
```

### 6.1 Keys

| Key                  | Type        | Visibility | Description                                                               |
| -------------------- | ----------- | ---------- | ------------------------------------------------------------------------- |
| `root`               | path        | no         | Base directory for every path in this table (default: manifest directory) |
| `sources`            | glob list   | no         | Source files. Globs re-evaluated on every build                           |
| `include`            | path list   | yes        | Include directories                                                       |
| `defines`            | string list | yes        | Preprocessor definitions (`NAME` or `NAME=VALUE`)                         |
| `flags`              | string list | yes        | Raw compiler flags (escape hatch)                                         |
| `link_flags`         | string list | yes        | Raw linker flags (escape hatch)                                           |
| `system`             | name list   | yes        | Logical system libraries (section 9)                                      |
| `deps`               | name list   | yes        | Other targets or dependencies                                             |
| `features`           | name list   | no         | Feature bundles to apply (section 7)                                      |
| `warnings`           | enum        | no         | `off`, `default`, `high`, `all`                                           |
| `warnings_as_errors` | bool        | no         | Treat warnings as errors                                                  |
| `opt`                | enum        | no         | Overrides the profile's optimization level for this target's own sources  |
| `output`             | string      | no         | Output name (default: target name)                                        |

`lib` additionally accepts `kind = "static" | "shared"` (default `static`, no
visibility or condition suffix, lookups allowed: `kind = "${option.lib_kind}"`).
See 6.5.

`bin` additionally accepts `subsystem = "console" | "windows"` (Windows only,
ignored elsewhere).

### 6.2 Paths and `root`

- Every path in the manifest is relative to **the directory containing the
  manifest file**, unless a rule below says otherwise.
- In a `lib` or `bin`, `root` is a plain path prefix. It applies to `sources`,
  `include` and any other path key in the same table, including condition
  variants. `root` itself is relative to the manifest directory.
- `root` is not inherited from the workspace and is not a default for anything
  else.
- For dependencies, see 10.2.

### 6.3 No implicit defaults

There are no `[lib.*]` or `[bin.*]` default tables and no conventional default
for `sources`. Omitting `sources` is an error for a target that is not header-only.
Everything a target does is visible in its own table plus the workspace.

### 6.4 Abstract settings

Abstract settings map to compiler specifics inside the tool, so they do not
appear in the manifest.

| Setting                     | MSVC           | gcc / clang                  |
| --------------------------- | -------------- | ---------------------------- |
| `warnings = "default"`      | `/W3`          | (none)                       |
| `warnings = "high"`         | `/W4`          | `-Wall -Wextra`              |
| `warnings = "all"`          | `/Wall`        | `-Wall -Wextra -Wpedantic`   |
| `warnings_as_errors = true` | `/WX`          | `-Werror`                    |
| conformance (always on)     | `/permissive-` | `-std=c++NN` (no extensions) |

`warnings` and `warnings_as_errors` apply to **the target's own sources only**
and never propagate to consumers or dependencies.

### 6.5 Shared libraries

```toml
[lib.engine]
kind           = "shared"
sources        = ["srcs/**/*.cpp"]
include.public = ["incs"]
```

**Outputs.** `<name>` is `output`, or the target name.

| Target OS | Library                    | Also produced                          | Directory      |
| --------- | -------------------------- | -------------------------------------- | -------------- |
| Windows   | `<name>.dll`               | import library `<name>.lib` (in `lib/`) | `bin/`         |
| Linux/BSD | `lib<name>.so`             | (soname `lib<name>.so`)                | `lib/`         |
| macOS     | `lib<name>.dylib`          | (install name `@rpath/lib<name>.dylib`) | `lib/`         |

**Exports.** Symbols are not exported automatically. The tool defines two
macros from the target name, upper-cased with every character that is not a
letter or digit replaced by `_` (`my-lib` gives `MY_LIB`):

| Macro            | Defined                                                       |
| ---------------- | ------------------------------------------------------------- |
| `<NAME>_SHARED`  | Public: for the library's own sources and every consumer      |
| `<NAME>_BUILDING`| Private: only for the library's own sources                   |

The library's header defines its export macro from them, for example:

```c
#if defined(ENGINE_SHARED) && defined(_WIN32)
#  if defined(ENGINE_BUILDING)
#    define ENGINE_API __declspec(dllexport)
#  else
#    define ENGINE_API __declspec(dllimport)
#  endif
#elif defined(ENGINE_SHARED)
#  define ENGINE_API __attribute__((visibility("default")))
#else
#  define ENGINE_API
#endif
```

Neither macro is defined for a static library, so the same header builds both
kinds.

**Linking.**

- A shared library is linked like a `bin`: its own objects, every static
  library and `sources` dependency it reaches, their libraries, `system`
  libraries and `link_flags`.
- A consumer links the shared library (the import library on Windows) and not
  the static code inside it. The shared library's public compile interface
  (`include`, `defines`, `flags`, public `deps`) still reaches the consumer.
- Link-side keys of what is inside a shared library (`system`, `link_flags`,
  library files) stop at the shared library.
- A static library that a `bin` reaches both directly and through a shared
  library is linked into both. Its global state then exists twice: a warning.

**Position-independent code.** On targets other than Windows, every static
library and `sources` dependency whose code is linked into a shared library is
compiled position-independent (`-fPIC`). A `cmake` dependency linked into a
shared library is configured with `CMAKE_POSITION_INDEPENDENT_CODE=ON`. A
`prebuilt` static library must already be position-independent.

**Finding libraries at run time.** A program built by the tool runs from the
build directory without setup:

| Target OS | Mechanism                                                                         |
| --------- | --------------------------------------------------------------------------------- |
| Windows   | Shared libraries are written to `bin/`, next to the executables                   |
| Linux/BSD | Executables and shared libraries get the run path `$ORIGIN/../lib` and `$ORIGIN`  |
| macOS     | Run path `@loader_path/../lib` and `@loader_path`; install names use `@rpath`     |

### 6.6 Tests

A test is a program. The tool builds the test programs, runs them and reports
one result per program; what happens inside a program (plain `assert`s,
doctest, Catch2, GoogleTest) is up to the author. A program passes if it exits
with code 0. Any other exit code, a crash or signal, or running past its
`timeout` is a failure. Each program runs with the manifest directory as its
working directory.

There are two kinds of test table, and each test has exactly one place to live:

- `[lib.<lib>.test.<name>]` is a **scoped** test of that library. It has full
  access to the library (below), and this is the only way to get it.
- `[test.<name>]` is a **top-level** test. Like a `bin`, it sees libraries only
  through `deps`, that is, their public API.

```toml
[lib.engine]
root           = "engine"
sources        = ["src/**/*.cpp"]
include.public = ["include"]
include        = ["src"]                      # private
defines        = ["ENGINE_INTERNAL_CHECKS"]   # private

# A scoped test: full access to lib.engine. Programs engine/unit/pool, engine/unit/vec.
[lib.engine.test.unit]
programs = ["engine/tests/*.cpp"]
sources  = ["engine/tests/support/*.cpp"]     # compiled once, linked into each
labels   = ["unit"]
deps     = ["doctest"]

# A top-level test: public API only. Name: scenes.
[test.scenes]
sources         = ["tests/scenes/*.cpp"]      # one program from many files
deps            = ["engine", "renderer"]
labels          = ["integration", "slow"]
args            = ["--data", "tests/data"]
timeout         = "2m"
timeout.windows = "4m"
```

**Keys.** A test table accepts every `bin` key (6.1) except `output` (program names come from the table and its files, so `output` is an error on a test) and these:

| Key        | Type                 | Visibility | Description                                                                                                   |
| ---------- | -------------------- | ---------- | ------------------------------------------------------------------------------------------------------------- |
| `programs` | glob list            | no         | Each matching file becomes its own test program                                                               |
| `labels`   | name list            | no         | Labels for selecting and filtering (`unit`, `slow`, ...). A label cannot contain `:`                          |
| `args`     | string list          | no         | Arguments passed to every program of this table, before the ones given on the command line                    |
| `timeout`  | duration             | no         | Per program: a number and a unit, `ms`, `s`, `m` or `h` (`"500ms"`, `"30s"`, `"2m"`). Default: none. At most 1 year. A literal, not a lookup |

Conditions work on these keys as on any other (`timeout.windows`). Visibility
suffixes mean nothing on a test, since nothing depends on a test, and are
handled as on a `bin`. Nothing may list a test in `deps`.

**Programs and names.**

- Without `programs`, all `sources` link into one program, named after the
  table.
- With `programs`, each matching file is its own program, linked with every file
  of `sources`. Files in `sources` are compiled once per table, not once per
  program. A file may not match both globs, and two `programs` files with the
  same stem in one table are an error.
- A table needs `sources` or `programs` that match at least one file, and `programs` that is set must match a file (a table with only `sources` is one program). On Windows, program names that differ only in case are the same file and an error.
- A top-level table is named `<name>` (`scenes`) and its programs
  `<name>/<stem>` (`scenes/loader`). A scoped table is `<lib>/<name>`
  (`engine/unit`) and its programs `<lib>/<name>/<stem>` (`engine/unit/pool`),
  so two libraries can each have a `unit` table.
- A top-level name cannot contain `/` or `:`, and cannot equal the name of a
  `lib`, `bin` or dependency, because `forge build <name>` would be ambiguous.

**Rules for scoped tables.**

1. `[lib.X.test.N]` is otherwise identical to a top-level table: same keys, same
   behavior.
2. There is no inheritance. None of the library's keys (`root`, `sources`,
   `defines`, ...) become keys of the test table; full access comes only through
   the mechanism below. Paths in a scoped table are relative to the manifest
   directory, and the library's `root` does not apply.
3. `test` is reserved inside `lib` tables, which can only hold test sub-tables:
   `test = ...`, `test.public` or `test.windows` on a `lib` is an error.
   Condition suffixes go on the keys inside the test table.
4. Only `lib` tables take tests. `test` inside a `bin` table is an error that
   points to top-level `[test.*]`.

**Full access.** All of a scoped table's own files, its `programs` files and its
shared `sources` alike, are compiled with one set of settings that includes the
library's: everything the library's own sources are compiled with (its private
and public `include`, `defines` and `flags`, including `<NAME>_BUILDING`), but
not its `warnings` or `warnings_as_errors`. On top of that the test gets what a
normal dependent of the library gets.

The test links the library's **object files**, together with whatever the
library itself links, and not the finished archive or shared library. A shared
library exports only its public symbols, so its internal functions would be out
of reach through it. The objects are the ones the library is built from, so
nothing is compiled twice. The library's link inputs and the test's own `deps`
are merged like a `bin`'s, so a dependency reached both ways is linked once,
and each list of `flags` and `link_flags` is taken once (4.3).

- A scoped test that lists its own library in `deps` is an error.
- If another dependency of the test links the tested library (for example a
  shared `renderer` that depends on `engine`, in a test scoped under `engine`),
  the program would contain `engine` twice. That is a configure error that names
  the path through which `engine` is reached.
- A `lib` has no `main`. If a test's sources define a symbol the library also
  defines, the link fails as for any program.

**Overlap check.** A source file that is compiled into a test and also into a
`lib` or `bin`, as a source or as a test's `programs` file, is a configure error
that names the file and both tables. For example, `[lib.engine] sources =
["src/**/*.cpp"]` picks up `src/pool_test.cpp`, which a test also lists; without
the check, test code (and possibly a second `main`) would end up in the library.
The same file in two test tables is allowed, as a shared helper.

**Building.**

- `forge build` with no target builds `lib` and `bin` targets only.
  `forge build <name>` builds a test table (all its programs) like any target.
- `forge test` builds exactly the selected programs and their dependency
  closure, then runs them. If the build fails, nothing runs.
- Test programs are written to `build/<profile>/test/<program name>`, for
  example `build/debug/test/engine/unit/pool`.
- `forge explain` shows test tables with the other targets, including the
  settings a scoped test takes from its library. `compile_commands.json`
  includes test sources.
- Programs run from the build tree without setup, as `bin`s do (6.5).

**Selection.** `forge test [WORD...] [-l LABEL]... [--skip WORD]... [--list]`.
Words select programs, and all matches of all words add up; no words selects
every program.

1. A word starting with `./`, `../` or `/` is a path: it selects every program
   built from a file at or under that path (its `programs` file or any of its
   `sources`).
2. Any other word matches what the manifest defines, all at once: test table
   names (`scenes`, `engine/unit`), labels, and library names (a library name
   selects every test scoped under it).
3. Only if step 2 matched nothing: program names (`engine/unit/pool`), then the
   word read as a path relative to the manifest directory.
4. A word that matches nothing is an error that lists the table names, labels
   and libraries with tests.

A `:` in a word that is not a path is an error: it is reserved. `-l LABEL`
keeps only programs with one of the given labels, and an unknown label is an
error. `--skip WORD` removes what the word would select, by the same rules,
and a word that matches nothing is an error. An empty result is an error, not a
pass. `--list` prints the selected programs with their table, library, labels
and files, and builds and runs nothing.

## 7. Options and features

### 7.1 Options

Typed, user-selectable values. Set with `--opt name=value` or the cache.

```toml
[option.simd]
type    = "enum"
values  = ["none", "sse42", "avx", "avx2", "neon"]
default = "avx2"
default.arm64 = "neon"          # same suffix grammar as everywhere else
doc     = "SIMD level for math code. Use `none` for the widest compatibility."

[option.werror]
type    = "bool"
default = true
```

Types: `bool`, `enum`, `string`, `int`. An enum option needs `values`.
`default` accepts condition suffixes. An explicit user value always wins.

An option is read with `${option.name}` (4.5):

```toml
[bin.ft_vox]
warnings_as_errors = "${option.werror}"
```

### 7.2 Features

A feature is a named bundle of target keys. It is applied to every `lib`, `bin`
or `dependency` that lists it in `features`.

A feature that has **the same name as an option** is a variant switch. It has
one sub-table per option value, and only the selected one applies.

```toml
[feature.simd.avx2]
when           = { arch = "x86_64" }
defines.public = ["GLM_FORCE_AVX2"]
flags.public.msvc_like = ["/arch:AVX2"]
flags.public.gcc_like  = ["-mavx2", "-mfma"]

[feature.simd.avx]
when           = { arch = "x86_64" }
defines.public = ["GLM_FORCE_AVX"]
flags.public.msvc_like = ["/arch:AVX"]
flags.public.gcc_like  = ["-mavx"]

[feature.simd.neon]
when = { arch = "arm64" }

[feature.simd.none]
```

A feature with no matching option is an always-on bundle:

```toml
[feature.opengl_deprecation]
defines.public.macos = ["GL_SILENCE_DEPRECATION"]
```

If several targets or dependencies list the same feature, its values are merged
once (4.3).

### 7.3 `when` guards

`when` is an optional table of equalities, one per axis, **all of which must
match** (implicit AND). It is the only place where axes combine.

```toml
when = { os = "windows", compiler = "clang_cl" }
```

Rules:

- Keys are `os`, `compiler`, `arch`. Values are single names from the
  vocabulary in 4.2 (groups allowed).
- No lists, no OR, no negation, no nested tables.
- If the user selects a variant whose guard does not match the current
  platform, the configure step **fails** with a clear message. Defaults never
  trip this, since `default.<arch>` exists to avoid it.

## 8. Profiles

Per-build-type settings. `debug`, `release` and `relwithdebinfo` are built in
and may be redefined. Profile names are a closed set defined by the manifest
and are **not** a condition axis (see 15).

```toml
[profile.debug]
opt        = "speed"           # none | size | speed | max
debug_info = true
asserts    = true
lto        = false

[profile.release]
opt        = "max"
debug_info = false
asserts    = false
lto        = true
defines    = ["NDEBUG"]

[profile.relwithdebinfo]
opt        = "speed"
debug_info = true
lto        = true
```

| `opt`   | MSVC       | gcc / clang |
| ------- | ---------- | ----------- |
| `none`  | `/Od`      | `-O0`       |
| `size`  | `/O1`      | `-Os`       |
| `speed` | `/O2`      | `-O2`       |
| `max`   | `/O2 /Ob3` | `-O3`       |

The tool is responsible for making combinations valid. For example, on MSVC an
optimized debug profile drops `/RTC1` and `/ZI` (edit-and-continue) rather than
making the user do it.

A target's own `opt` beats the profile's (4.3). Header-only code is compiled
inside the consumer's translation units, so it follows the **consumer's**
resolved `opt`, not the `opt` of the target that defines it.

### 8.1 What crosses into dependencies

| Key                                   | Applies to dependencies built in this profile                                        |
| ------------------------------------- | ------------------------------------------------------------------------------------ |
| `opt`, `debug_info`, `lto`, `asserts` | Yes. Mapped to the dependency's build (for `cmake` kind, through its compiler flags) |
| `defines`, `flags`                    | Yes                                                                                  |
| `warnings`, `warnings_as_errors`      | **No.** Dependencies keep their own defaults (10.4)                                  |
| Workspace keys                        | No (section 5)                                                                       |

Profile `defines`, `flags` and the rest follow the same key grammar.

## 9. Logical system libraries

`system` lists logical names. The tool resolves each name per platform, so
manifests need no platform tables for them.

| Name      | Windows                | Linux           | macOS                   |
| --------- | ---------------------- | --------------- | ----------------------- |
| `opengl`  | `opengl32`             | `GL` (via find) | `-framework OpenGL`     |
| `threads` | (none)                 | `pthread`       | (none)                  |
| `dl`      | (none)                 | `dl`            | (none)                  |
| `sockets` | `ws2_32`               | (none)          | (none)                  |
| `math`    | (none)                 | `m`             | (none)                  |
| `window`  | `gdi32 user32 shell32` | (none)          | Cocoa, IOKit, CoreVideo |

Rules:

- An unknown name is an error.
- If the name resolves to nothing on a platform, it is simply a no-op.
- The table is part of the tool, not the manifest. A raw escape hatch exists as
  `system.windows = ["winmm"]`, treated as a literal library name.
- A plain name in `system` is logical. A name in `system.<os>` is literal.
  This distinction is deliberate and documented in tool errors.
- Logical system names go in `system`, never in `deps`. A name in `deps` that
  is a logical system name is an error with a hint.

## 10. Dependencies

One shape for all dependencies: a `kind` field.

```toml
[dependency.glm]
git      = "https://github.com/g-truc/glm"
rev      = "1.0.2"
kind     = "header-only"
features = ["simd"]

[dependency.stb]
git  = "https://github.com/nothings/stb"
rev  = "master"                      # allowed: the lockfile pins the commit
kind = "header-only"

[dependency.glad]
path           = "engine/vendor/glad"
kind           = "sources"
files          = ["src/glad.c"]
include.public = ["include"]
system         = ["dl"]

[dependency.glfw]
git     = "https://github.com/glfw/glfw"
rev     = "3.4"
kind    = "cmake"
options = { GLFW_BUILD_EXAMPLES = false, GLFW_BUILD_TESTS = false,
            GLFW_BUILD_DOCS = false, GLFW_INSTALL = false,
            BUILD_SHARED_LIBS = false }
options.linux = { GLFW_BUILD_X11 = true, GLFW_BUILD_WAYLAND = false }
expose = { target = "glfw" }

[dependency.imgui]
git            = "https://github.com/ocornut/imgui"
rev            = "v1.93.0"
kind           = "sources"
files          = ["imgui.cpp", "imgui_draw.cpp", "imgui_tables.cpp",
                  "imgui_widgets.cpp", "imgui_demo.cpp",
                  "backends/imgui_impl_glfw.cpp",
                  "backends/imgui_impl_opengl3.cpp"]
include.public = [".", "backends"]
deps.public    = ["glfw"]
system.public  = ["opengl"]

[dependency.foo]                      # vendored prebuilt, vcpkg-style layout
path    = "vendor/foo"
kind    = "prebuilt"
lib_dir = "lib/${arch}-${os}/${profile}"
libs    = ["foo"]
alias   = { arch = { x86_64 = "x64" }, os = { macos = "osx" } }
```

### 10.1 Kinds

| Kind          | Behavior                                                   |
| ------------- | ---------------------------------------------------------- |
| `header-only` | Only exposes include dirs                                  |
| `sources`     | Compiles listed files into a static library                |
| `cmake`       | Configures and builds with CMake, exposes the built target |
| `prebuilt`    | Links existing libs (`libs`, `lib_dir` keys)               |
| `system`      | Finds a host package by name (`find = "OpenGL"`)           |

### 10.2 Source, pinning and paths

- Exactly one of `git` or `path`.
- `path` is always relative to **the directory containing the manifest file**.
- A dependency's **source directory** is its `path`, or its fetched checkout
  for `git`.
- `files`, `include` and `lib_dir` are relative to the source directory. A
  `root` on a dependency adds a subdirectory under the source directory and
  changes the base for those keys only. It never changes `path`.
- `rev` accepts a tag, a branch or a commit hash.
- The lockfile records the **resolved commit hash** and, for archives, a
  content hash. Builds use the lockfile unless `update` is run.
- A moving ref (`master`, a branch) is allowed in the manifest and is safe
  because of the lockfile.

### 10.3 Keys

Dependencies accept the same keys as targets (`include`, `defines`, `system`,
`deps`, `flags`, `features`, `root`) with the same visibility and condition
grammar, plus:

| Key              | Applies to          | Description                                                            |
| ---------------- | ------------------- | ---------------------------------------------------------------------- |
| `options`        | `cmake`             | Cache variables. Condition suffixes allowed                            |
| `files`          | `sources`           | Files to compile, relative to the source directory                     |
| `expose`         | `cmake`, `prebuilt` | Targets or libs the dependency provides                                |
| `libs`           | `prebuilt`          | Library names to link                                                  |
| `lib_dir`        | `prebuilt`          | Library directory. Lookups and condition suffixes allowed              |
| `find`           | `system`            | Host package name                                                      |
| `alias`          | all                 | Renames `os`, `arch`, `compiler` lookups inside this dependency (4.6)  |
| `system_headers` | all                 | Default `true`: include dirs are system includes (warnings suppressed) |

`options` on a `header-only` dependency produces a configure-time warning
rather than being silently accepted.

### 10.4 Warnings isolation

Dependency include directories are marked as **system includes** by default
(`-isystem`, `-external:I`), and dependencies are compiled with warnings at
their own defaults, never with the dependent target's `warnings_as_errors`.

### 10.5 Features on dependencies

A dependency may list `features`. The feature's **public** parts (defines,
flags, include, system, deps) attach to the dependency and therefore travel to
every consumer. This is the intended way to keep ABI-affecting settings (SIMD
for a math library) with the code they affect, so no consumer can forget them.

How each part is applied depends on the dependency kind:

| Kind          | Public parts of a feature | Private parts of a feature                        |
| ------------- | ------------------------- | ------------------------------------------------- |
| `header-only` | Propagate to consumers    | Warning, nothing to compile                       |
| `sources`     | Propagate to consumers    | Applied to the dependency's own compile           |
| `cmake`       | Propagate to consumers    | Warning. Build-side settings go through `options` |
| `prebuilt`    | Propagate to consumers    | Warning, nothing to compile                       |

The tool never injects flags into a foreign `cmake` build, and it says so with
a warning instead of ignoring the private part.

## 11. Resolution and configure

1. Read `project.toml`, validate the schema, and reject unknown keys.
2. Determine the target platform (11.1) and the compiler.
3. Resolve options (CLI > cache > default with conditions).
4. Select feature variants and validate their `when` guards.
5. For each target, apply `workspace`, the profile, then the target's keys,
   merging with 4.3. For each dependency, apply the profile (8.1) and its own
   keys, including features.
6. Evaluate lookups (4.5), applying each dependency's `alias` (4.6) to the
   lookups in that dependency's keys, and resolve logical `system` names to
   concrete libs and frameworks.
7. Resolve dependencies from the lockfile, fetching if needed. Check that
   `prebuilt` library directories exist.
8. Emit the build graph.

The tool provides `explain <target>`, which prints the fully merged result for
the current platform, showing which table each value came from. For
dependencies it also prints resolved lookups, including the final `lib_dir`
after aliasing. A `removed:` block lists what `remove.*` keys took out, each
entry as its key writes it, with its table and key. This replaces the need to
mentally assemble the manifest.

### 11.1 Target platform and cross-compilation

- `os` and `arch` describe the **target** machine. `--target <arch>-<os>` sets
  both together. Individual override of only one is not supported.
- The **compiler** is separate: it comes from detection or from a toolchain
  file passed to the tool.
- Every condition (4.2), `when` guard and lookup (4.5) is evaluated against the
  target, never the host.
- Combinations that cannot exist (for example `msvc` targeting `macos`) are a
  configure error.
- Host-side tools such as code generators that must run on the build machine are
  out of scope for this revision.

## 12. Validation rules

| Situation                                                                              | Result                                      |
| -------------------------------------------------------------------------------------- | ------------------------------------------- |
| Unknown key, table, condition name or lookup                                           | Error                                       |
| Two conditions in one key (`defines.windows.x86_64`)                                   | Error                                       |
| Visibility on a key that doesn't accept it                                             | Error                                       |
| `remove.*` in a target table of a value that isn't present                             | Error                                       |
| An array in a `remove.*` list that is empty, holds a non-string, or is not in `remove.flags` or `remove.link_flags` | Error            |
| Variant guard not matching selected option value                                       | Error                                       |
| Unknown logical `system` name                                                          | Error                                       |
| Logical system name placed in `deps`                                                   | Error                                       |
| Non-header-only target without `sources`                                               | Error                                       |
| `kind` other than `static` / `shared`, or `kind` on a header-only `lib`                | Error                                       |
| Impossible `--target` and compiler combination                                         | Error                                       |
| `test` in a `lib` table other than a sub-table (`test = ...`, `test.public`), or `test` in a `bin` table | Error                                       |
| Test name with `/` or `:`, or equal to a `lib`, `bin` or dependency name               | Error                                       |
| Test table with no `sources` and no `programs`, or whose globs match no file           | Error                                       |
| A file matching both `programs` and `sources`, or two `programs` files with one stem   | Error                                       |
| A scoped test that lists its own library in `deps`, or reaches it through another dependency | Error                                  |
| A source file compiled into a test and into a `lib` or `bin`                           | Error. The message names the file and both tables |
| A test in some target's `deps`                                                         | Error                                       |
| `alias` key other than `os`, `arch`, `compiler`                                        | Error                                       |
| `alias` source name outside the 4.2 vocabulary (typo such as `x86-64`) or a group name | Error                                       |
| `alias` with visibility or condition suffix                                            | Error                                       |
| `prebuilt` library directory does not exist after lookups and aliasing                 | Error. The message prints the resolved path |
| `options` on a `header-only` dependency                                                | Warning                                     |
| Private feature part on a `header-only`, `cmake` or `prebuilt` dependency              | Warning                                     |
| `private` ABI-affecting flag on a library                                              | Warning                                     |
| `alias` declared but no lookup in the dependency uses it                               | Warning                                     |
| A static library linked into a `bin` both directly and through a shared library        | Warning                                     |
| `master` / branch ref without a lockfile entry                                         | Info (will pin)                             |

## 13. Full example

```toml
[workspace]
name     = "ft_vox"
version  = "1.0.0"
c        = "11"
cxx      = "20"
warnings = "high"
defines.public.windows = ["NOMINMAX", "WIN32_LEAN_AND_MEAN"]

[option.simd]
type          = "enum"
values        = ["none", "sse42", "avx", "avx2", "neon"]
default       = "avx2"
default.arm64 = "neon"

[option.werror]
type    = "bool"
default = true

[feature.simd.avx2]
when           = { arch = "x86_64" }
defines.public = ["GLM_FORCE_AVX2"]
flags.public.msvc_like = ["/arch:AVX2"]
flags.public.gcc_like  = ["-mavx2", "-mfma"]

[feature.simd.neon]
when = { arch = "arm64" }

[feature.simd.none]

[feature.opengl_deprecation]
defines.public.macos = ["GL_SILENCE_DEPRECATION"]

[profile.debug]
opt        = "speed"
debug_info = true

[profile.release]
opt        = "max"
lto        = true
defines    = ["NDEBUG"]

[lib.engine]
root           = "engine"
sources        = ["srcs/**/*.cpp"]
include.public = ["incs"]
deps.public    = ["glad", "glfw", "glm", "stb"]
system.public  = ["opengl", "threads"]
defines.public = ["GLM_FORCE_INLINE", "GLM_ENABLE_EXPERIMENTAL"]
features       = ["opengl_deprecation"]

[lib.net]
root           = "server"
sources        = ["srcs/**/*.cpp"]
include.public = ["incs"]
system.public  = ["threads", "sockets"]
defines.public.windows = ["_WIN32_WINNT=0x0A00"]

[bin.ft_vox]
sources            = ["srcs/**/*.cpp"]
include            = ["incs"]
deps               = ["engine", "net", "imgui"]
warnings_as_errors = "${option.werror}"
defines.windows    = ["_CRT_SECURE_NO_WARNINGS"]

[dependency.glm]
git      = "https://github.com/g-truc/glm"
rev      = "1.0.2"
kind     = "header-only"
features = ["simd"]

[dependency.stb]
git  = "https://github.com/nothings/stb"
rev  = "master"
kind = "header-only"

[dependency.glad]
path           = "engine/vendor/glad"
kind           = "sources"
files          = ["src/glad.c"]
include.public = ["include"]
system         = ["dl"]

[dependency.glfw]
git     = "https://github.com/glfw/glfw"
rev     = "3.4"
kind    = "cmake"
options = { GLFW_BUILD_EXAMPLES = false, GLFW_BUILD_TESTS = false,
            GLFW_BUILD_DOCS = false, GLFW_INSTALL = false,
            BUILD_SHARED_LIBS = false }
options.linux = { GLFW_BUILD_X11 = true, GLFW_BUILD_WAYLAND = false }
expose  = { target = "glfw" }

[dependency.imgui]
git            = "https://github.com/ocornut/imgui"
rev            = "v1.93.0"
kind           = "sources"
files          = ["imgui.cpp", "imgui_draw.cpp", "imgui_tables.cpp",
                  "imgui_widgets.cpp", "imgui_demo.cpp",
                  "backends/imgui_impl_glfw.cpp",
                  "backends/imgui_impl_opengl3.cpp"]
include.public = [".", "backends"]
deps.public    = ["glfw"]
system.public  = ["opengl"]

# Example of a prebuilt dependency with aliases (vcpkg-style layout):
#   vendor/foo/lib/x64-windows/release/foo.lib
#   vendor/foo/lib/aarch64-osx/debug/libfoo.a
#
# [dependency.foo]
# path    = "vendor/foo"
# kind    = "prebuilt"
# lib_dir = "lib/${arch}-${os}/${profile}"
# libs    = ["foo"]
# alias   = { arch = { x86_64 = "x64", arm64 = "aarch64" },
#             os   = { macos = "osx" } }
#
# Go-style layout (vendor/bar/windows_amd64):
#
# [dependency.bar]
# path    = "vendor/bar"
# kind    = "prebuilt"
# lib_dir = "${os}_${arch}"
# alias   = { arch = { x86_64 = "amd64" } }
```

## 14. Design guardrails

These are the rules that keep the format from growing into a scripting language.
Any proposal that breaks one of them needs a new spec revision, not a patch.

1. **One condition per key.** Combined cases use a feature's `when`.
2. **No nesting of conditions.** Not in keys, not in `when`.
3. **No negation, no OR, no expressions.** Add a group name to the vocabulary
   instead (as with `gcc_like`).
4. **Fixed condition vocabulary.** Users cannot define their own conditions,
   and profile names are not conditions.
5. **Lookups are substitution only.** The set is fixed: `${option.*}`, `${os}`,
   `${arch}`, `${compiler}`, `${profile}`, `${triplet}`. No defaults, no
   operators, no user-defined lookups.
6. **Intent over flags.** If the same raw flag pair shows up for several
   compilers more than twice, it deserves an abstract setting.
7. **Logical names over platform tables.** If a system library differs per OS,
   it belongs in the tool's name table.
8. **Same shape everywhere.** Every list key takes visibility and conditions.
   Every dependency has a `kind`. Targets and dependencies accept the same keys.
9. **Additive merging.** Lists never replace. Use `remove.*` explicitly.
10. **Unknown means error.** Typos fail loudly.
11. **Explicit over implicit.** No inherited target defaults, no default
    `sources`. A target's behavior is its own table plus the workspace and profile.
12. **Conditions describe the target.** Never the host.
13. **Aliases are data, scoped to one dependency.** A static name mapping for
    lookups only. They never touch conditions, never apply globally, and never
    take logic.

## 15. Deferred

Deliberate omissions. None of them blocks implementation. They are listed so
they are not reopened by accident.

- **Profile as a condition axis.** A per-profile override on a single target
  (for example `opt = "max"` on `engine` in debug only) would need `profile`
  as a fourth axis. Deferred because it adds a dimension and profile names are
  user-defined. The profile-wide `opt` and the per-target `opt` cover the
  common cases.
- **Host tools.** Build-time code generators that run on the build machine need
  a host/target split that this revision does not define.
- **Alias presets.** Built-in mappings such as `alias.preset = "vcpkg"` or
  `"llvm"` would save retyping common renamings. They would be data tables
  shipped with the tool, overridden by explicit `alias` entries. Add them once
  real manifests show which mappings repeat.
- **Shared dependencies.** `cmake` dependencies that expose a shared target and
  `prebuilt` shared libraries need their run-time files copied or found
  (6.5). Until then a shared `cmake` target is an error and a `prebuilt`
  dependency links static libraries.
- **Full access to a `bin`, or to two libraries from one test.** A `bin`'s code
  includes its `main`, so "its objects" has no clean meaning; test a program's
  behavior with a top-level test. A scoped test links one library's objects.
- **`library:label` selection.** `engine:unit` as a shorthand for
  `engine -l unit`. The `:` is reserved in selection words so it can be added
  without changing what any accepted command means.
- **Library versioning.** Versioned file names (`libfoo.so.1`), soname
  versions and macOS compatibility versions.
- **`${profile}` aliasing.** Prebuilt layouts that capitalize `Debug` and
  `Release` cannot be matched by aliases today. Add a `profile` alias key if
  real layouts need it.
