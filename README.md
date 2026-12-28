# Forge

[![CI](https://github.com/bantunesfranco/forge-build/actions/workflows/ci.yml/badge.svg)](https://github.com/bantunesfranco/forge-build/actions/workflows/ci.yml)

**Forge** is a small incremental C/C++ build system written in Rust. It explores
dependency tracking, reliable rebuild decisions, parallel task scheduling, and
explainable build plans.

It is a learning project, not a replacement for Make, Ninja or CMake. The point is
to implement the core ideas of an incremental build engine and make its decisions
visible: every rebuild comes with a reason, and `forge explain` shows the
plan without running anything.

## Features

- A declarative `project.toml` manifest ([spec 0.5](docs/manifest-spec.md)): no conditionals or scripting, one key grammar for platforms, compilers and architectures.
- Typed options (`--opt name=value`) and features that bundle defines, flags and libraries.
- C and C++ in one project, static and shared libraries and executables, and dependencies from a local path, git, CMake or the system.
- `project.lock` pins git dependencies to a commit.
- Header dependencies from the compiler itself, not from guessing.
- Rebuild decisions from **file contents**, not timestamps.
- Parallel compilation (`-j N`) that never links before its objects exist.
- `forge install`: copies programs, libraries, public headers and a `pkg-config` file per library to a prefix.
- `forge test`: tests are declared in the manifest, a library's tests get full access to it, and you select by name, library, label or path.
- A persistent, versioned, atomically written build database, one per profile and target platform.
- `explain`: the merged configuration of a target with the origin of every value, and the planner's decision and reason for every task.
- Failures never look like successes: a failed task is never recorded as up to date.

## Install

Download the archive for your platform from the [releases page](https://github.com/bantunesfranco/forge-build/releases), unpack it and put its programs in a folder on your `PATH`. Or build it from source with a Rust toolchain (1.89 or newer):

```text
cargo install --git https://github.com/bantunesfranco/forge-build
```

Both install these programs (archives of releases up to 0.4.0 have no `forge-lsp`):

- `forge`, the build system.
- `forge-build`, the same program under a second name. Use it if another `forge` (for example Foundry's) is already on your `PATH`.
- `forge-lsp`, the language server for `project.toml`, which editors start (see [Editor support](#editor-support)).

The 0.x releases are test releases: the manifest format may still change. See [CHANGELOG.md](CHANGELOG.md).

### Verifying a download

Each archive on the releases page comes with a `.sha256` checksum file. Archives of releases after 0.3.0 also have a build provenance attestation, which shows that this repository's release workflow built them. Check it with the [GitHub CLI](https://cli.github.com):

```text
gh attestation verify forge-<version>-<target>.tar.gz --repo bantunesfranco/forge-build
```

Check the checksum with the `.sha256` file in the same directory:

```text
sha256sum -c forge-<version>-<target>.tar.gz.sha256        # Linux
shasum -a 256 -c forge-<version>-<target>.tar.gz.sha256    # macOS
Get-FileHash forge-<version>-<target>.zip                  # Windows PowerShell; compare with the .sha256 file
```

## Quick start

Requirements: forge and a C/C++ compiler (`gcc`, `clang`, Apple clang, MSVC `cl` or `clang-cl`).

```text
cd examples/cpp-profiles
forge build
./build/debug/bin/cpp-profiles
```

```text
$ forge build
Compiling src/main.cpp
Compiling src/greeting.cpp
Linking build/debug/bin/cpp-profiles
Build successful

$ forge build
Build is up to date
Build successful
```

To start a new project, run `forge init my-app`, then `cd my-app && forge run`. It also adds a starter test: `forge test`.

`forge explain` shows what a rebuild would do and why, without running anything.
The `examples/` directory has more projects. `examples/features` uses an option, a
variant feature, a `${option.*}` lookup, `remove.*` and logical system libraries.
`examples/shared-library` is a shared library that links a static one;
`forge --opt lib_kind=static build` builds the same project all static.
`examples/testing` is a library with a scoped test and a top-level test, for `forge test`.

## Commands

| Command | What it does |
| --- | --- |
| `forge build [NAME] [-j N] [-v] [--refresh-deps]` | Build all libraries and bins, or the named target and its dependency closure. Test programs are built only when named. `-v` prints each command and why it runs. |
| `forge test [WORD...] [-l LABEL]... [--skip WORD]... [--list] [-j N] [-v] [--refresh-deps] [--message-format text\|json] [-- ARGS...]` | Build the selected test programs and run them in parallel. See Tests below. |
| `forge run [NAME] [-j N] [-v] [--refresh-deps] [-- ARGS...]` | Build the bin (and its dependency closure, like `forge build NAME`), then run it. Without a name, the manifest's only bin; with several bins you must name one. Arguments after `--` go to the program unchanged. It runs in the directory you started `forge` from, with your environment and standard streams. On Unix `forge` becomes the program, so the exit status is the program's own, death by a signal included (a shell shows 128 plus the signal number); on Windows `forge` waits for it and exits with its exit code. A `Running <path>` line and the build progress (`Compiling ...`, `Build is up to date`) go to stderr, so stdout holds only the program's output. If the build fails the program is not run. With `--target` for another platform it builds but refuses to run. |
| `forge install [TARGET...] [--prefix DIR] [--destdir DIR] [-j N] [-v] [--refresh-deps]` | Build the libraries and bins (or the named ones) in the `release` profile and copy them, their public headers and a `pkg-config` file per library to a prefix. See Installing below. |
| `forge init [DIR] [--name NAME] [--lang c\|cxx]` | Create a project in `DIR` (default: the current directory, created if missing); it needs no existing `project.toml` and ignores any in a parent directory. In an empty directory (or one without C/C++ sources) it writes `project.toml`, `src/main.cpp` (or `src/main.c`) that prints `Hello from <name>`, and adds `build/` to `.gitignore` (created, or appended to without touching other lines); it does not run `git init`. If sources already exist (outside `build/` and hidden directories) it writes only `project.toml`, with `sources` globs for the directories that hold them (`src/**/*.cpp`, or `**/*.cpp` at the top level) and `include` for an existing `include/`, `inc/` or `incs/`, and prints what it found. `--name` defaults to the directory name made valid (`My Game` becomes `My_Game`); `--lang` defaults to what the sources use, else `cxx`. The manifest sets `cxx = "20"` and/or `c = "17"` for the languages present and `warnings = "high"`. A new project also gets `tests/smoke.cpp` (or `.c`), a test with plain asserts, and a `[test.smoke]` table for it; for existing sources it does so only when there is no `tests/` directory and the generated globs would not match the file. It refuses if `project.toml` already exists in `DIR`, and touches nothing then. |
| `forge compdb` | Write `compile_commands.json` for editors without building anything (see Editor support). |
| `forge metadata` | Print the project as one line of JSON, for editors: its profiles, options, libraries, bins and tests, and errors and warnings with their manifest line. Fetches and builds nothing. Exits with 1 if the project cannot be loaded, and then the JSON says why. `forge --help` leaves it out. |
| `forge explain [NAME\|PATH]` | With a lib, bin or dependency name: its merged configuration and where every value came from (a `removed:` block lists what `remove.*` keys took out), then why its archive or link task would rebuild. With a path: why that file is rebuilt. With nothing: one line per task. |
| `forge graph [NAME] [--dot]` | Print all tasks or a target's dependency closure; `--dot` emits Graphviz (`... \| dot -Tpng -o graph.png`). |
| `forge clean [--all]` | Remove the selected profile's build directory, or all of `build/`. |
| `forge update [DEP]` | Resolve git dependencies again and rewrite `project.lock`. Builds nothing. |
| `forge --list` | Every command with a short description, those that `forge --help` leaves out too. `forge COMMAND --help` says more about one. Needs no `project.toml`. |

`build`, `run`, `test` and `install` take `--refresh-deps`: probe and build the
dependencies again instead of reusing the results of the last build (see Dependency
cache below). They also write a log of the build (see Build logs below).

Global options:

| Option | Meaning |
| --- | --- |
| `-p, --profile NAME` | Build profile: `debug` (default), `release`, `relwithdebinfo` or one the manifest declares. |
| `--opt NAME=VALUE` | Set an option declared in the manifest. Repeatable. The value is saved in `options.toml` in the build directory (`build/options.toml`, or `build/<arch>-<os>/options.toml` with `--target`), so later runs of the same build reuse it (command line, then cache, then the option's default). |
| `--target ARCH-OS` | Build for another platform, for example `arm64-macos`. Output goes to `build/<arch>-<os>/<profile>`. See Cross builds below. |
| `--toolchain FILE` | A file with a `[toolchain]` table naming `c`, `cxx` and `ar`, for cross builds `pkg_config` and `sysroot` (see Cross builds below), and `env`, further variables to watch (see Environment variables). Precedence: this file, then `CC`/`CXX`/`AR` from the environment, then the user toolchain file, then the default compilers; the `env` lists of this file and the user toolchain file are added together. |
| `-m, --manifest PATH` | A `project.toml`, or a directory containing one. |

Without `-m`, Forge looks for `project.toml` in the current directory and then in each
parent; the nearest wins, and the search stops at a directory containing `.git`.
The directory holding the manifest is the project root. Every relative path means
the same thing wherever you run the command, and compilers run with the root as
their working directory.

### Ctrl-C and signals

Stopping `build`, `test`, `run` or `install` with Ctrl-C keeps the work already done.
On Linux and macOS `SIGTERM` and `SIGHUP` stop them the same way, and `forge` passes
the signal it got on to the processes it started, also when it was sent to `forge`
alone (`kill <forge pid>`, as some IDEs and CI runners do). Nothing new starts, and
the tasks that finished are recorded, so the next build redoes only the rest. They
are saved as soon as the signal arrives, and again at the end, so they are not lost
if a `SIGKILL` follows. `forge` prints what it kept, for example `Build interrupted:
kept 12 finished task(s)`, and exits with 128 plus the number of the first signal:
130 for Ctrl-C (`SIGINT`), 143 for `SIGTERM` and 129 for `SIGHUP`. Messages and logs
say `interrupted` for all of them.

- **`forge test`** starts no further test and kills the running ones, with every
  process they started. The summary is `Test run interrupted: P passed, F failed, N
  not run`.
- **`forge install`** stops like a build while it is building. While it is copying, it
  stops after the current file and says how many it installed.
- **`forge run`** stops like a build while it is building, and the program is not run.
  Once the program runs, Ctrl-C is the program's business. On Unix `forge` replaces
  itself with the program (as `cargo run` does), so it keeps forge's process id, and
  `kill -INT <pid>` and other signals reach it directly. On Windows `forge` waits,
  leaves Ctrl-C and Ctrl-Break to the program, and exits with its code.
- **A second Ctrl-C** ends `forge` at once, with the same exit code, and saves nothing
  more: a task that finished after the first signal may not be recorded. On Linux and
  macOS it also kills the compiles, tools and tests that are running. Use it if
  something ignores the first one. A second `SIGTERM` or `SIGHUP` is ignored, as one
  request to stop often arrives as two signals; after either of them it takes two
  Ctrl-Cs.
- **A signal sent to `forge` alone** reaches what `forge` started, not what those
  started in turn: a compiler's own passes or linker, or the `make` or `ninja` under
  `cmake`, run to the end, and `forge` waits for them. That can take seconds, or as
  long as the build of a CMake dependency. A signal to the whole process group
  (`kill -- -<pgid>`, and what a terminal's Ctrl-C sends) stops everything at once.
- A signal that was ignored when `forge` started stays ignored, for example `SIGINT`
  for `forge build &` in a script, or `SIGHUP` under `nohup`.

On Windows, Ctrl-Break does the same as Ctrl-C. Closing the console window, or a
shutdown that Windows reports to `forge`, saves the finished work too, within the few
seconds that Windows allows. A logoff is not handled.

## Editor support

`forge build` writes a JSON compilation database for the whole project, so clangd,
CLion and VS Code understand it without CMake. It goes to
`build/<profile>/compile_commands.json` (`build/<arch>-<os>/<profile>/` with
`--target`), and a copy at `build/compile_commands.json` holds the one written
last. Both are only rewritten when their content changes, so editors do not
reindex on every build. It lists every file of every target, whichever target you
build, with the commands `forge build` runs (minus the dependency-file options).

- **clangd** (VS Code with the clangd extension, Neovim, Emacs and others) finds
  `build/compile_commands.json` on its own.
- **CLion**: File, Open, choose `build/compile_commands.json`, and open it
  "as project".

`forge compdb` writes the database without compiling anything, for a fresh
checkout. It uses a CMake dependency that an earlier `forge build` built; one that is
not built yet contributes only the include directories declared in the manifest (and
`forge compdb` says so) until you run `forge build` once.

### Language server for project.toml

`forge-lsp` helps with writing a manifest, in any editor that speaks the Language
Server Protocol. It completes tables, keys, values and names, explains them on
hover, goes from a name to the table that declares it, and shows the manifest's
mistakes while you type, in forge's words. It only works on the text that the
editor sends: it reads and writes no file, runs no program and uses no network. So
what only a build can know, such as whether the sources are there, is left to forge.

An editor starts it as `forge-lsp`, without arguments (`--stdio` is accepted too),
and talks to it over its standard input and output. Set it up for files named
`project.toml` only: it takes any file it is given for a forge manifest.

On Windows a running program cannot be replaced, so close such an editor before
you update forge. Otherwise `cargo install` fails with "Access is denied" and
updates none of the programs.

### VS Code extension

The extension in `editors/vscode` highlights `project.toml` and shows forge's errors
in it, has a sidebar for the profile, target, libraries, programs and options, builds,
runs and tests the project, and says why a file rebuilds. It needs forge 0.5.0 or
newer. The extension is not published yet, so build it from `editors/vscode`; its
[README](editors/vscode/README.md) says how, and what it does.

## Configuration

The manifest is `project.toml`. The [manifest specification](docs/manifest-spec.md)
is the reference for every key, the condition and lookup vocabulary, profiles,
options, features and dependencies. A minimal project:

```toml
[workspace]
name = "hello"
version = "1.0.0"
cxx  = "20"

[bin.hello]
sources = ["src/**/*.cpp"]
include = ["include"]
defines.windows = ["NOMINMAX"]
```

Any key can take a visibility and a condition suffix (`defines.public.macos`).
Targets are `[lib.<name>]` (a static library by default, or a shared one with
`kind = "shared"`) and `[bin.<name>]` (an executable, `build/<profile>/bin/`). Unknown tables, keys and
conditions are errors that name the key and the file. Tests are `[test.<name>]` and
`[lib.<lib>.test.<name>]` (see Tests).

`remove.*` drops values that a target inherits from `[workspace]` or a profile. A
string removes every entry equal to it. In `remove.flags` and `remove.link_flags`,
an array removes those entries only where they appear together in that order. These
two keys search both the private and the public list unless they name one
(`remove.flags.private`, `remove.flags.public`); other keys search one list, the
private one unless they say `.public`.

```toml
[workspace]
flags.gcc_like = ["-Wshadow", "-isystem", "vendor/old", "-isystem", "vendor/new"]

[bin.hello]
# -Wshadow goes, and so does "-isystem vendor/old"; "-isystem vendor/new" stays.
remove.flags.gcc_like = ["-Wshadow", ["-isystem", "vendor/old"]]
```

The dotted-key grammar is only lexically TOML: Forge has its own reader, and generic
TOML tools or editors may flag `project.toml` files.

### Shared libraries

`kind = "static" | "shared"` on a `[lib.<name>]` (default `static`; it may be a
lookup such as `"${option.lib_kind}"`):

```toml
[lib.engine]
kind           = "shared"
sources        = ["src/**/*.cpp"]
include.public = ["include"]

[bin.game]
sources = ["src/main.cpp"]
deps    = ["engine"]
```

- **Export macros.** Symbols are not exported automatically. forge defines
  `<NAME>_SHARED` for the library's sources and every consumer, and `<NAME>_BUILDING`
  for the library's own sources only, where `<NAME>` is the target name in upper
  case with every character that is not a letter or digit replaced by `_`
  (`engine` gives `ENGINE_SHARED` and `ENGINE_BUILDING`). The library's header turns
  them into `__declspec(dllexport)` or `dllimport` on Windows and
  `visibility("default")` elsewhere. Neither macro is defined for a static
  library, so the same header builds both kinds. The pattern is in section 6.5 of
  the specification and in `examples/shared-library`.
- **Outputs.** Windows: `bin/<name>.dll`, next to the executables, and the import
  library `lib/<name>.lib`. Linux and BSD: `lib/lib<name>.so`. macOS:
  `lib/lib<name>.dylib`. `<name>` is `output`, or the target name.
- **Linking.** A shared library links the static libraries and `sources` dependencies
  it reaches, and a consumer links only the shared library (its import library on
  Windows), not the static code inside it. Its public `include`, `defines`, `flags`
  and public `deps` still reach the consumer; `system`, `link_flags` and library
  files of what is inside it stop at the library. Static libraries that go into a
  shared one are compiled `-fPIC` on Linux and macOS, and a `cmake` dependency is
  configured position-independent.
- **Running.** A program built by forge runs from the build directory without
  setup: on Windows the DLLs are next to the executables, and on Linux and macOS
  the executables and shared libraries get a run path relative to their own
  location (`$ORIGIN/../lib` and `$ORIGIN`, or `@loader_path/../lib` and
  `@loader_path`). To put them in a prefix, see Installing below.

### Tests

A test is a program that exits with 0 when it passes. forge builds the test programs,
runs them and reports one result per program, whatever is inside (plain `assert`s,
doctest, Catch2, GoogleTest). There are two kinds of table:

```toml
[lib.engine]
sources        = ["src/**/*.cpp"]
include.public = ["include"]
include        = ["src"]                  # private

# A test of engine, with full access to it: its private headers, defines and
# internal functions. Each file in `programs` is a program of its own
# (engine/unit/pool, engine/unit/vec); `sources` are linked into every one.
[lib.engine.test.unit]
programs = ["tests/unit/*.cpp"]
sources  = ["tests/support/*.cpp"]
labels   = ["unit"]

# A test of public APIs only, like a bin. Name: scenes.
[test.scenes]
sources = ["tests/scenes/*.cpp"]
deps    = ["engine"]
labels  = ["integration", "slow"]
args    = ["--data", "tests/data"]
timeout = "2m"
```

A scoped test links the library's object files, so it reaches internal functions even
when the library is shared. Both kinds take every `bin` key except `output`, and `programs`, `labels`,
`args` and `timeout`. `forge build` skips tests unless you name one. Programs are
written to `build/<profile>/test/<name>`. A file that is both a test source and a
`lib` or `bin` source is an error. The [specification](docs/manifest-spec.md) (6.6) has
the rules.

`forge test` words select by table name, library, label or path, and add up; with no
words everything runs. A word that matches nothing is an error, so a typo never runs
zero tests.

| Command | Runs |
| --- | --- |
| `forge test` | everything |
| `forge test engine` | every test scoped under `lib.engine` |
| `forge test engine/unit` | that table's programs |
| `forge test unit` | everything labelled `unit` |
| `forge test engine -l unit` | `engine`'s tests labelled `unit` |
| `forge test ./tests/unit` | programs built from files under that path |
| `forge test engine/unit/pool` | that one program |
| `forge test --skip slow` | everything except `slow` |
| `forge test -- --gtest_filter=Pool.*` | everything, with these arguments for every program |
| `forge test --list` | lists the programs; builds and runs nothing |

```text
$ forge test
PASS engine/unit/vec (0.01s)
FAIL engine/unit/pool (exit 1)
tests/unit/pool.cpp:12: check failed: pool.size() == 3
PASS scenes (1.20s)

2 passed, 1 failed
Failed:
  engine/unit/pool
```

Build progress goes to stderr, so stdout holds only the report. A failed program's
output follows its line; `-v` shows it for passing programs too. The exit code is 0 if
every selected program passed and 1 if any failed or anything went wrong before
running. A program that runs past its `timeout` fails (`FAIL scenes (timed out after
2m)`), and it is killed with every process it started. Programs run in the manifest
directory. `--target` must be the host's platform, except with `--list`. At most 256
programs run at once, whatever `-j` says.

For editors, `--message-format json` puts one JSON object per line on stdout instead
of the report (the default is `text`), each as soon as it happens:

```json
{"event":"started","name":"textkit/unit/trim"}
{"event":"finished","name":"textkit/unit/trim","result":"failed","reason":"exit 1","duration_ms":12,"output":"..."}
{"event":"summary","passed":2,"failed":1,"not_run":0}
```

`result` is `passed` or `failed`, `reason` is `null` for a program that passed, and
`output` is its stdout, then its stderr, with or without `-v`. A program that Ctrl-C
stops, or keeps from starting, has no `finished` event; `not_run` counts those. Build
progress and errors stay on stderr, and if the selection or the build fails there are
no events. The exit codes are the same. It cannot be used with `--list`: `forge
metadata` lists the tests.

### Installing

`forge install` builds what it installs (in the `release` profile unless `-p` says
otherwise), then copies it to a prefix. Without names it installs every `lib` and `bin`;
with names, those targets and the libraries of the manifest they need. A name that is
a test or a dependency is an error. If the build fails, nothing is installed.

| What | Linux and BSD | macOS | Windows |
| --- | --- | --- | --- |
| `bin` | `bin/<name>` | `bin/<name>` | `bin/<name>.exe` |
| shared `lib` | `lib/lib<name>.so` | `lib/lib<name>.dylib` | `bin/<name>.dll` and `lib/<name>.lib` |
| static `lib` | `lib/lib<name>.a` | `lib/lib<name>.a` | `lib/<name>.lib` (`lib<name>.a` with MinGW or clang-GNU) |
| public headers | `include/...` | `include/...` | `include/...` |
| `pkg-config` file | `lib/pkgconfig/<name>.pc` | same | same |

`<name>` is the target's `output`, or its name. `--prefix DIR` is an absolute path
(default `/usr/local`; required when the target is Windows). `--destdir DIR` writes
everything under `<destdir>/<prefix>` for packaging, while the paths written into
installed files still use the real prefix. `--target` installs a cross build; nothing
is run. Output is one `Installing <path>` line per file, relative to the prefix, then
`Installed to <prefix>`. Files that exist are overwritten.

Programs run from the prefix: their run paths are already relative (see Shared
libraries), and on Windows the DLLs sit next to the executables. Installing a `bin`
also installs the shared libraries of the manifest that it loads.

Headers come from each installed library's `include.public` directories, below the
directory (`include.public = ["engine/include"]` puts `engine/include/engine/world.hpp`
at `include/engine/world.hpp`). Only header files are copied (`.h`, `.hh`, `.hpp`,
`.hxx`, `.h++`, `.inl`, `.ipp`, `.tpp`, `.tcc`), never the build directory, hidden
directories or `project.toml`, so `include.public = ["."]` is fine. Private `include`
directories are not installed, and neither are extension-less headers. Two libraries
that install different files at the same path are an error.

Each installed library gets a `.pc` file. Its `Cflags` carry the library's own public
`defines` and `flags` and `<NAME>_SHARED` for a shared library; other installed
libraries of the project come through `Requires`, and `system` dependencies found
through `pkg-config` through `Requires` or `Requires.private`. `Version` is the
workspace version. The paths use the real prefix:

```text
prefix=/usr/local
exec_prefix=${prefix}
libdir=${exec_prefix}/lib
includedir=${prefix}/include

Name: geometry
Description: geometry (forge project shared-library)
Version: 0.1.0
Cflags: -I${includedir} -DGEOMETRY_SHARED
Libs: -L${libdir} -lgeometry
```

A consumer then uses `pkg-config --cflags --libs geometry`.

Not installed: tests, dependencies' own files, documentation and data files, versioned
library names and sonames, and CMake config files. There is no uninstall; the
`Installing` lines say what was written. Limits of this first version, each an error
that names the library and the dependency: a public `header-only` dependency
(consumers would need its headers), and a `sources`, `cmake` or `prebuilt` dependency
that an installed static library needs, or that is public in an installed library.
Those that go into a shared library privately are inside it, which is fine. A static
library that is also installed on its own and linked into an installed shared one puts
its code in a consumer twice if the consumer uses both.

### Dependencies and `project.lock`

`[dependency.<name>]` has a `kind`: `header-only`, `sources`, `prebuilt` (from a
`path` or a `git` checkout), `cmake` (built through CMake, with `expose.target`)
or `system` (`find`, tried with `pkg-config` and then CMake's `find-package`; for a
cross build see Cross builds below).
Git dependencies are checked out under `build/deps/` and removed by
`forge clean --all`. Their submodules are fetched recursively. forge manages these
checkouts: edits made in one can be overwritten when the locked commit changes. A
checkout left by forge 0.3.0 or older is checked once. One with uncommitted changes, or that
git cannot read, is moved to `build/deps/<name>.old-<time>` with a warning, and the
dependency is cloned again, which needs the network. `forge clean --all` removes these
backups too.

`project.lock` sits next to `project.toml` and records the commit each git
dependency resolved to. Commit it. Builds use the pinned commit; `forge update`
(or `forge update <dep>`) resolves again and rewrites it.

Only dependencies that a lib or bin reaches on the current platform (through `deps`,
of any visibility, or through other dependencies) are fetched, found or built; the
others are skipped with an `info:` line, so a dependency that only one platform uses
does not have to exist on the others. Their `project.lock` entries are kept.
`forge clean` fetches and builds nothing. A relative `git` URL (`./repo`,
`../repo`) is taken from the manifest directory.

forge detects the system libraries that the exposed targets need (`gdi32`, `m`,
`-framework Cocoa`, ...) through a probe executable that CMake never builds, so they
reach the link of every bin without `system` keys; this needs CMake 3.19 or newer
(with an older one forge warns, and the keys are needed). Only static libraries can be exposed: a
`SHARED_LIBRARY` target is an error (set `BUILD_SHARED_LIBS=OFF` or expose a static
target). forge picks the CMake generator so that the dependency is built with its own
compiler: `CMAKE_GENERATOR` if set, otherwise Ninja if it is installed, otherwise on
Windows the Visual Studio default for `cl` (plus `-T ClangCL` for `clang-cl`) or
`MinGW Makefiles` for `gcc`; `clang` on Windows needs Ninja. `llvm-ar` and `llvm-lib`
are passed on as `CMAKE_AR`, so LTO builds archive the same way as forge's own
libraries. A changed `options` entry or generator configures from a clean cache.

#### Dependency cache

Probing a `system` dependency and building a `cmake` dependency take time, so forge
records their results in `deps.db` in the build directory (`build/<profile>/deps.db`,
or `build/<arch>-<os>/<profile>/deps.db` with `--target`) and reuses them when nothing they depend on has changed. A missing, corrupt or older
`deps.db` is ignored, and only successful results are recorded. Nothing is printed
for a reused result unless you pass `--verbose`.

- **`system`.** The recorded probe is used when the dependency's settings, the target
  platform, the compiler, the `pkg-config` program that would run, the toolchain's
  `sysroot` and these environment variables are the same as before: `PKG_CONFIG_PATH`,
  `PKG_CONFIG_LIBDIR`, `PKG_CONFIG_SYSROOT_DIR`, `CMAKE_PREFIX_PATH`,
  `CMAKE_MODULE_PATH`, `CMAKE_FRAMEWORK_PATH`, `CMAKE_APPBUNDLE_PATH` and `PATH`. The
  files the probe reported must also still have their size and modification time: the
  libraries, the include directories, and, when `pkg-config` is on the machine, the
  `.pc` file of the package and of every package it requires (the private ones too for
  a static library) and the directories `pkg-config` looks in for `.pc` files
  (`PKG_CONFIG_PATH`, and `PKG_CONFIG_LIBDIR` or the program's own search path), so a
  `.pc` file installed later is noticed even when CMake found the package. An upgraded
  package changes them, so it is probed again. A dependency that is not found is not
  cached, so installing it is noticed on the next build, and neither is a result that
  names no file to check or whose `.pc` files and search directories cannot be listed.
- **`cmake` from `git`.** The configure step is skipped when its settings are the
  same, as before. `cmake --build` is skipped as well when the configuration, the
  compiler and the state of the checkout (what `git status` lists and the content of
  the changes and of the untracked files, so a file edited, added or deleted in
  `build/deps/<name>/source` builds again) are the same and the
  files forge read after the last build (CMake's File API reply and the exposed
  libraries) still have the same content. forge still reads the reply, so the exposed
  targets are the same as after a full build. Files changed or deleted by hand inside
  a dependency's checkout or CMake build directory under the build directory are not
  all noticed (an edited git checkout is): use `--refresh-deps` after such a change.
- **`cmake` from `path`.** Always runs `cmake --build`: its sources may have been
  edited, and only CMake knows which files it depends on. When nothing changed this is
  quick.

`--refresh-deps` ignores the cache for one command: probes and builds run, and their
results are recorded again. `forge clean` removes `deps.db` with the build directory.
`--verbose` says what happened to each dependency:

```text
$ forge build -v
Using cached glfw (configuration, compiler and 2 files unchanged)
Using cached zlib (inputs and 4 files unchanged)
...
$ forge build -v
Building glfw: compiler changed
Probing zlib: PKG_CONFIG_PATH changed
```

### Cross builds

With `--target`, `clang`, Apple clang and `clang-cl` are given `--target=<triple>`
for compiling and linking, when the platform differs from the host's. `gcc` and MSVC
choose their target by which compiler runs, so they get nothing added: name their
cross compilers in a `--toolchain` file (or `CC`/`CXX`). Without one, forge prints
`warning: --target <t>: <compiler> cannot cross-compile by flag` and builds for the
host. `cmake`
dependencies also get `CMAKE_SYSTEM_NAME` and `CMAKE_SYSTEM_PROCESSOR`, plus
`CMAKE_<LANG>_COMPILER_TARGET` for clang.

For cross builds the `[toolchain]` table of a toolchain file takes two more keys, both optional:
`pkg_config` (a program name or path) and `sysroot` (a directory; a relative path is
taken from the toolchain file's directory). `sysroot` is passed to gcc, clang and
Apple clang as `--sysroot=<dir>` when compiling and linking, cross build or not; MSVC
and `clang-cl` have no such option, so forge warns and ignores it.

`system` dependencies are looked up for the target, not the host, so a cross build
never uses the host's packages. forge runs the `pkg_config` of the toolchain file, else
`<gnu-triple>-pkg-config` (for example `aarch64-linux-gnu-pkg-config`) if it runs, else
plain `pkg-config` when the toolchain has a `sysroot` or `PKG_CONFIG_LIBDIR` or
`PKG_CONFIG_SYSROOT_DIR` is already set. With a `sysroot` it sets
`PKG_CONFIG_SYSROOT_DIR` to it and `PKG_CONFIG_LIBDIR` to its `usr/lib/pkgconfig`,
`usr/share/pkgconfig` and `usr/lib/<gnu-triple>/pkgconfig`, except for a variable
that your environment already sets. There is no CMake fallback when cross-compiling;
without a usable `pkg-config` the dependency is an error that says what to set.

### Build logs

`build`, `run`, `test` and `install` write a log of the command to a new directory
named after its start time in UTC, `build/<profile>/logs/20261223T190512Z/`. The five
newest are kept and older ones are deleted; a second run in the same second gets
`-2`, `-3`, ... after the name. A build with nothing to do still writes one. Commands
that build nothing (`explain`, `compdb`, `graph`, `clean`, `test --list`) write none,
and neither does one that stops before the build starts, for example on an error in
the manifest.

```text
build/<profile>/logs/20261223T190512Z/
  build.log
  timings.tsv
  deps/glfw-configure.log     CMake output, per dependency
  deps/glfw-build.log
  deps/zlib-probe.log         what a system probe ran and printed
  test.log                    forge test only
```

- **`build.log`** starts with the forge version, the command line, the profile, the
  target platform and the start time. Then come the finished tasks in the order they
  finished: `== Compiling <output> (1.23s, ok)` (or `Archiving`, `Linking`, `Copying`;
  `FAILED (exit 1)` for a failed one, `interrupted` for one that Ctrl-C stopped), the command that ran after a `$`, and its full
  stdout and stderr. A task skipped by early cutoff is `== Skipped <output> (rebuilt
  inputs are unchanged)`. A dependency step is one line, for example
  `== cmake build glfw (0.19s, ok) -> deps/glfw-build.log`, or `(cached)` when its
  result was reused. A build with nothing to do says `Build is up to date`. The last
  line is `== done (<seconds>s, ok)`, `== done (<seconds>s, FAILED: <error>)` or, after
  Ctrl-C, `== done (<seconds>s, interrupted)` (`interrupted, FAILED: <what failed>` if
  something had failed before). Tasks that were up to date are not listed.
- **`timings.tsv`** has one tab-separated row per task or dependency step that was
  considered, written as it finishes, after the header
  `start_ms	duration_ms	kind	name	result`. `start_ms` counts from the start of the
  command. `kind` is `compile`, `archive`, `link`, `copy`, `cmake-configure`,
  `cmake-build`, `probe` or `test`; `name` is the output path, or the name of the
  dependency or test program; `result` is `ok`, `failed`, `cutoff` (skipped by early
  cutoff), `cached` (a dependency result that was reused) or `interrupted` (stopped by
  Ctrl-C).
- **`deps/`** holds the complete output of each CMake configure and build and of each
  system probe, which a failure message only excerpts.
- **`test.log`** (`forge test`) has each program's `PASS` or `FAIL` line and its full
  output, passing programs too, then the summary. A program that Ctrl-C stopped is
  listed as `INTERRUPTED`. Each program is also a `test` row in
  `timings.tsv`.

`forge run` logs its build; the program's own output is not logged.

When a command fails, its last line on stderr is `note: full output in <path>`, the
`build.log` of that run, or the log of the dependency step that failed, or `test.log`
when test programs failed. With `--verbose`, a successful command ends with
`Logs: <run directory>`. A log that cannot be written (disk full, no permission) is
one warning, and the build goes on.

### Migrating from the old format

Earlier versions read `Forge.toml` with `[project]`, `[build]`, `[package]`,
`[lang]`, `[tools]`, `[dependencies.*]` and profile `inherits`. That format is no
longer read, and any of those tables is reported as an unknown table. Write a
`project.toml` as described in the specification. The make, meson, autotools,
`steps` and `self` dependency backends and url/tar sources were removed as well.

## How it works

Planning and executing are separate. The planner is a pure function that never
touches a process, so it is unit-tested without a compiler, and `explain` is exactly
the plan that `build` is about to run.

```text
project.toml -> config (shape) -> configure (options, features, merge)
                                   |
                                   v
                     project (paths, sources, toolchains, deps)
                                   |                |
                                   v                v
                     graph (tasks, edges)    flags (settings -> arguments)
 PLAN TIME                         |
   snapshot (hash files) + saved records -> planner -> dirty tasks + reasons
 ----------------------------------------------------------------------------
 EXECUTE TIME            (`explain` stops above this line)
   scheduler (-j N) -> executor -> compiler / linker
        '-> on success: read the depfile, hash inputs and outputs, record
        '-> forge.db, written atomically
```

Before the graph is built, the dependencies are prepared: git ones are fetched, `system`
ones probed and `cmake` ones configured and built. `deps.db` lets a build reuse a
probe or a CMake build whose inputs have not changed (see Dependency cache). From the
start of a command that builds, everything it does is also written to a run
directory under `logs/` (see Build logs).

**Graph.** Tasks declare input and output files, and edges are derived by matching
outputs to inputs, as Ninja does. Compile tasks produce an object and a depfile; the
link task consumes the objects. Cycles and duplicate outputs are rejected.

**Why a task is rebuilt.** The planner visits tasks dependencies-first and reports
the first reason that applies:

| Reason | Meaning |
| --- | --- |
| `no previous build record` | Never built, or the last attempt left no trustworthy record. |
| `<path> was rebuilt (skipped if it comes out unchanged)` | An upstream task is running, so this one must too, unless its output turns out identical (see early cutoff). |
| `<VARIABLE> changed (was <old>, now <new>)` | A watched environment variable differs from what the task ran with (see Environment variables). |
| `command or compiler changed` | Flags, defines, standard, or the compiler's identity changed (`--version`, or the `cl` banner, which names its host and target architecture). |
| `output missing: <path>` / `output modified: <path>` | The object, depfile or executable is gone or was tampered with. |
| `list of inputs changed` | A source was added or removed. |
| `<path> changed` | A source, a header, or a linked library differs from what was recorded. |

**Compiler identity.** Forge asks each compiler and the archiver what it is
(`--version`, or `cl /Bv`) and keeps the answer in `build/tools.db`, so that it need
not start them again. Only the answer of a successful run is kept (`cl /Bv` ends with
an error for want of a source file, so its answer counts if it names the compiler's
passes). A program that fails is asked on every build: Apple's `ar`, and some BSD
ones, reject `--version`, so there even a build with nothing to do starts `ar`.

A program is asked again when:

- the name is found by another path, or leads to another file;
- that file, or another one the answer depends on, is changed or replaced. Size,
  modification and change times and the file's identity (device and inode, on
  Windows also the creation time) are compared, so a replacement with the same size
  and modification time is noticed. The other files are, for clang, the driver in
  its `InstalledDir` and the configuration files it names or could read beside its
  binary, present or not, and for `cl` the programs and DLLs that `/Bv` names;
- `CLANG_NO_DEFAULT_CONFIG` or `CCC_OVERRIDE_OPTIONS` changes;
- on macOS, the selected Xcode, `DEVELOPER_DIR` or `TOOLCHAINS` changes.

Scripts (`#!`, `.bat`, `.cmd`) and known launchers are asked on every build:
`ccache`, `sccache`, `distcc`, `icecc`, `buildcache`, the MPI wrappers `mpicc`,
`mpicxx` and `mpic++`, `snap`, `mise`, `swiftly` and, on Windows, Scoop and
Chocolatey shims. A compiled launcher under another name that runs a compiler
elsewhere is not seen through; after upgrading the compiler behind one, run
`forge clean --all`. That (or deleting `build/tools.db`) forces a re-check, which a new
clang configuration file in a system or user configuration directory needs too;
`forge clean` without `--all` keeps the file.

The locale is not compared. `LANG` and `LC_MESSAGES` (`VSLANG` for `cl`) translate
part of what a compiler prints, so a kept answer can be in the language of an earlier
build, and when the program is next asked, its new answer can rebuild everything it
compiled.

**Content, not timestamps.** Files are compared by BLAKE3 hash of their bytes, so
touching a file does nothing and a restored older file is noticed.

**Early cutoff.** An archive or link planned only because an upstream task is being
rebuilt is skipped if the rebuilt files come out byte-identical to the recorded ones
(`--verbose` prints `Skipping <output> (rebuilt inputs are unchanged)`). Editing a
comment recompiles one file and stops there. This relies on deterministic tool output,
so Forge asks for it: `/Brepro` for `cl` and `clang-cl` compiles, MSVC `lib` archives
and links, `-mno-incremental-linker-compatible` and `-Wl,/Brepro` for `clang` targeting
MSVC, `-Wl,--no-insert-timestamp` for MinGW links, and `ZERO_AR_DATE=1` for
archives and links targeting macOS. Debug builds are cut off less often: debug info can
embed source checksums, so an edited comment changes the object.

**Headers.** Compiles write a dependency file: `-MD -MF` for gcc and clang,
`/clang:-MD` for `clang-cl` and `/sourceDependencies` (JSON) for `cl`. After a
successful compile it is parsed and the header list is stored with the task, so
editing a header rebuilds exactly the files that include it. System and dependency
headers are tracked too. The `headers:` line of `forge explain` lists only those
in the project directory or in an include directory of the compile.

**Archives.** A static library's archive is deleted before it is archived again, so
a removed or renamed source never stays in it.

**Debug info.** With MSVC-like compilers, `/Zi` writes its PDB into
`build/<profile>/obj/<target>/` (one per target), never into the project directory.

**Libraries.** Static libraries of the project and of its dependencies are inputs of
the link, so rebuilding one relinks the program. Logical system libraries
(`system = ["threads", "math"]`) are mapped to linker arguments for the platform
and are left to the linker.

**Correctness rules.** When state is missing or uncertain, rebuild.

- Only successful tasks are recorded. A failed task never looks up to date.
- Inputs are hashed before a task launches, so an edit during a compile is seen next time.
- A source or header modified at or after a task's launch is not recorded, so the task
  runs again. Files are stamped by a clock that can lag by a few milliseconds, so a build
  with something to do first waits for its next tick: what was saved before counts as older.
- A missing, corrupt or wrong-version database means a full rebuild, with a warning
  (a `forge.db` of an earlier version is converted instead).
- The database is written to a temporary file and renamed, so an interrupted write
  cannot corrupt it.

**Scheduler.** Worker threads run commands and report back over a channel; the main
thread owns all state, including the database. After the first failure nothing new
is launched, running tasks finish, and every failure is reported. Output is printed
per task, in one piece, so parallel builds stay readable.

**Layout.**

```text
build/<profile>/obj/<target>/<source>.o  objects, grouped by target
build/<profile>/dep/<target>/<source>.o.d depfiles
build/<profile>/bin/<target>             executable targets
build/<profile>/test/<program>           test programs (`forge test`)
build/<profile>/lib/lib<target>.a        static library targets
build/<profile>/lib/lib<target>.so       shared library targets (Linux; `.dylib` on macOS)
build/<profile>/bin/<target>.dll         shared library targets (Windows), import library in lib/
build/<profile>/forge.db                 records, header states and watched variables of this profile
build/<profile>/deps.db                  cached probes and CMake builds of dependencies
build/<profile>/logs/<UTC time>/         build.log, timings.tsv, deps/, test.log; newest 5
build/<profile>/compile_commands.json    compilation database for editors
build/tools.db                           cached compiler and archiver versions
build/compile_commands.json              copy of the one written last
build/options.toml                       cached --opt values (host builds)
build/<arch>-<os>/options.toml           cached --opt values (--target builds)
build/deps/<name>/                       fetched and built dependencies
```

Object and library names follow the platform (`.obj` and `.lib` with MSVC; a static library from `clang` or `gcc` on Windows is still `lib<target>.a`). With
`--target`, `<profile>` is `<arch>-<os>/<profile>`. Profiles do not share anything,
so switching between them never rebuilds. `forge.db` (version 3) holds each distinct
header state once, in a table that the records share.

### Environment variables

Compilers and linkers inherit forge's environment, and some variables change what
they produce. Those below are part of each task's fingerprint: a value that is
changed, added or removed rebuilds the tasks it applies to (an empty value differs
from an unset one). The compiler and the target platform, not the host, decide the
list:

| Compiler | Compiles | Links |
| --- | --- | --- |
| `gcc` (MinGW too) | `CPATH`, `C_INCLUDE_PATH`, `CPLUS_INCLUDE_PATH`, `GCC_EXEC_PREFIX`, `COMPILER_PATH`, `SOURCE_DATE_EPOCH` | `LIBRARY_PATH`, `LD_RUN_PATH`, `GCC_EXEC_PREFIX`, `COMPILER_PATH` |
| `clang` (MinGW too), Apple clang | those of `gcc`, and `CCC_OVERRIDE_OPTIONS` | those of `gcc`, and `CCC_OVERRIDE_OPTIONS` |
| `clang` targeting MSVC | those of `clang`, and `INCLUDE`, `EXTERNAL_INCLUDE` | `LIB`, `LINK`, `_LINK_`, `CCC_OVERRIDE_OPTIONS` |
| `cl` | `INCLUDE`, `EXTERNAL_INCLUDE`, `CL`, `_CL_` | `LIB`, `LINK`, `_LINK_`, `CL`, `_CL_` |
| `clang-cl` | those of `cl`, and `CPATH`, `C_INCLUDE_PATH`, `CPLUS_INCLUDE_PATH`, `CCC_OVERRIDE_OPTIONS` | those of `cl`, and `CCC_OVERRIDE_OPTIONS` |

For macOS targets `gcc`, `clang` and Apple clang also watch `SDKROOT` and
`MACOSX_DEPLOYMENT_TARGET`, for compiles and links. Archives and copies watch none.

`PATH` is not watched: it decides which program runs, which the program name and
the compiler's identity already cover, and it changes too often (shells, virtual
environments) to be worth full rebuilds. Neither are locale and output-only
variables (`LANG`, `LC_*`, `GCC_COLORS`, `TMPDIR`).

For a wrapper or tool that reads variables of its own, name them in a toolchain file:

```toml
[toolchain]
env = ["EMCC_CFLAGS", "MY_WRAPPER_MODE"]
```

They apply to compiles and links. The lists of the `--toolchain` file and the user
toolchain file are added together. A name that is empty or contains `=` is an error.
A variable that forge sets for a command itself (`ZERO_AR_DATE` for macOS links) is
not watched for that command.

`--verbose` and `forge explain` name the variable with its old and new value; if
several differ, the first by name:

```text
CPATH changed (was /opt/a/include, now unset)
```

A value longer than 80 characters is shortened with `…` in the middle, an empty one
is shown as `""`, and one that is not valid Unicode is marked `(not valid Unicode)`
(its exact bytes are what is compared).

`forge.db` records the values. One written by an earlier forge is converted, which
rebuilds nothing by itself: the first build records the current values.

The lists cover forge's own compiles and links. A change to one of these variables
does not redo a `system` probe or a `cmake` dependency's build (see Dependency
cache); pass `--refresh-deps` to redo them.

## Source map

| Module | Role |
| --- | --- |
| `config` | Reads `project.toml` (flat-key reader), key grammar, vocabulary and the typed manifest |
| `configure` | Options and their cache, features, lookups, layered merge with origins, per-unit model |
| `platform` | Host and `--target` platform, compiler classification, toolchain files |
| `project` | Path validation, source discovery, toolchain choice, build layout |
| `deps` | Dependency kinds (local, git, CMake, system) and `project.lock` |
| `flags` | Turns abstract settings into compiler, linker and archiver arguments |
| `graph` | Tasks, edges, topological order, text and DOT output |
| `planner` | Pure dirty-or-clean decisions with typed reasons |
| `database`, `fingerprint` | Records and hashing; command and compiler fingerprints |
| `watched_env` | The environment variables that are part of a task's fingerprint |
| `headers`, `depfile` | Depfile parsing and path normalization |
| `compdb` | The JSON compilation database for editors |
| `lsp` | `forge-lsp`: the language server for `project.toml` |
| `init` | `forge init`: a starter project or a manifest for existing sources |
| `build`, `executor` | The scheduler and the process boundary (a trait, so tests can fake it) |
| `test_select`, `test_runner` | `forge test`: choosing programs, and running them with timeouts and a report |
| `explain` | Renders merged configuration and the plan |

## Development

[CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and send a change. Report a vulnerability as [SECURITY.md](SECURITY.md) describes.

```text
cargo test                                   # unit and integration tests
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo build --release && python3 dev/test_examples.py   # the example projects
```

Unit tests live next to the code. Integration tests in `tests/` drive the real
pipeline with real compilers (`gcc`/`g++`, `ar`) in temporary directories
and skip themselves when a tool is missing. The Ctrl-C tests that need `rustc` fail
without it, unless `FORGE_TEST_NO_RUSTC=1` is set.

CI (`.github/workflows/ci.yml`) runs clippy and the Rust tests on Linux, macOS and
Windows, builds the examples with gcc and clang (Linux), Apple clang (macOS), MSVC,
clang-cl and clang (Windows), and runs the Rust tests of the Windows build under Wine.

## Platforms and limitations

Linux, macOS (Apple clang or Homebrew LLVM) and Windows (MSVC `cl`, `clang-cl`, `clang`, or MinGW `gcc` or `clang`).

- **A new header earlier in the include path that shadows an existing one** is not
  detected. Make and Ninja share this limit.
- **Coarse file times:** on a filesystem that keeps modification times only to the
  second (HFS+, ext3), a file written just before a compile starts, within the same
  second, makes that compile run once more. FAT keeps them to two seconds, and there
  a header edited just after its compile starts can still be recorded as clean.
- **Git checkouts under `build/deps` belong to forge:** edits made there can be
  overwritten when the locked commit changes (see Dependencies).
- **Deferred features** are listed in section 15 of the [manifest specification](docs/manifest-spec.md).

## Roadmap

1. Detect a new header earlier in the include path that shadows the one a compile used.

## License

Licensed under either of

- Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE))
- MIT license ([`LICENSE-MIT`](LICENSE-MIT))

at your option.

The dependency-file parser (`src/depfile.rs`) is adapted from other projects; see
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md).

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this project by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
