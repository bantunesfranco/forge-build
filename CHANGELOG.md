# Changelog

## 0.5.0

Fifth test release. Adds `forge-lsp`, a language server for `project.toml`, and what editors need from `forge`: `forge metadata` and JSON test results. `forge` now reports every mistake in a manifest at once, and works with a `clang` that targets MinGW. Manifests written for 0.4.0 keep working, except that `opt` in `[workspace]`, which never had an effect, is now an error (see Changed).

### Added

- `forge metadata` prints the project as one line of JSON, for editors: its profiles, options, libraries, bins and tests, and errors and warnings with their manifest file and line. It fetches and builds no dependency, and a manifest that cannot be loaded is reported in the JSON. As it is for editors, `forge --help` leaves it out; `forge --list` shows it.
- `forge --list` prints every command with a short description, also those that `forge --help` leaves out. It needs no `project.toml`.
- `forge test --message-format json` reports the run as one JSON object per line, for editors: an event when a test program starts, one when it finishes, with its result, reason, time and output, and a summary at the end.
- A VS Code extension in `editors/vscode`, not published yet: `project.toml` highlighting and errors, a sidebar, build, run and tests, and why a file rebuilds. With `forge-lsp` it also completes and explains `project.toml`, goes to what a name declares and shows mistakes while you type, each of them once.
- `forge-lsp`, a language server for `project.toml`, installed with forge: completion, explanations on hover, go to definition, and the manifest's mistakes while you type, in forge's words. See Editor support in the README.

### Changed

- forge reports every mistake in a manifest at once, not only the first one: `forge build` and the other commands list them all, and `forge metadata` puts each in `diagnostics`. While the file is not valid TOML, only syntax errors are reported, and some of those only show once a broken line before them is right.
- `opt` in `[workspace]` is an error. It never had an effect, because every profile sets its own. Remove it, or put it in a `[profile.<name>]` table or in a target.
- `forge --help` is easier to read: every command has a description of one line, `build`, `clean` and `graph` too, which had none, and `-m` has one. The longer texts are in `forge COMMAND --help`. The commands are listed in a new order, the everyday ones first.

### Fixed

- A value with hundreds of arrays or inline tables within each other is an error. `forge` crashed on it.
- A file saved within a few milliseconds of the build is recorded, so the next build no longer compiles what uses it again. This happened to scripts that write a file and build at once.
- On Windows, a `clang` that targets MinGW links. `forge` gave its linker the options of the MSVC linker, which it refuses. `forge` now asks `clang` which of the two it targets, unless the flags name a target.
- On macOS, `forge` could take a compiler that had finished for one that was still running, until another one started at the same moment ended too. This made a build slower, not wrong.

## 0.4.0

Fourth test release. Adds watched environment variables, tracking of system and dependency headers, a compiler identity cache, and clean stops on Ctrl-C, `SIGTERM` and `SIGHUP`, with fixes to how flags are merged and removed. Manifests written for 0.3.0 keep working, except that `remove.flags` and `remove.link_flags` without `.private` or `.public` now also remove from the public list (see Changed). The first build after upgrading rebuilds the gcc, clang and `clang-cl` compiles once and probes the dependencies again.

### Added

- **Ctrl-C** stops `forge build`, `test`, `run` and `install` cleanly, and keeps the work already done. Before, interrupting a build at 90% redid everything that had finished.
  - The tasks that finished are recorded in `forge.db`, so the next build redoes only the rest. `forge` prints one line saying what it kept, ends the run log as `interrupted` and exits with code 130.
  - `forge test` kills the running tests with every process they started, so none outlives `forge`, and reports how many passed, failed and did not run.
  - `forge install` stops after the file it is copying and says how many it installed.
  - The finished work is saved as soon as Ctrl-C arrives, and again at the end, so it is not lost if `forge` is killed while it waits for the running compiles.
  - A second Ctrl-C ends `forge` at once. A signal that was ignored when `forge` started stays ignored. See Ctrl-C and signals in the README.
- Release archives have a build provenance attestation, made by the release workflow. Verify a download with `gh attestation verify <archive> --repo bantunesfranco/forge-build`, next to its `.sha256` file.
- The workflows pin every action to a full commit SHA, and actionlint to an image digest; Dependabot keeps both current.
- CI checks the licenses and sources of the dependencies with `cargo deny check licenses bans sources` (`deny.toml`).
- Contributor files: `CONTRIBUTING.md`, `SECURITY.md` (private vulnerability reporting), issue forms, a pull request template and `CODEOWNERS`.
- **Watched environment variables:** the variables that change what compilers and linkers do are part of each task's fingerprint, so changing one rebuilds the tasks it applies to.
  - The compiler, the target OS and the kind of task decide which, for example `CPATH` for gcc and clang compiles, `INCLUDE` for `cl` and `clang-cl` compiles and `LIB` for their links. The README lists them all.
  - `env = ["NAME", ...]` in the `[toolchain]` table of a toolchain file adds names, for compiles and links. The lists of the `--toolchain` file and the user toolchain file are added together.
  - `--verbose` and `forge explain` name the variable with its old and new value, for example `CPATH changed (was unset, now /opt/include)`. Values longer than 80 characters are shortened in the middle.
  - `dev/test_examples.py` checks it against the real compilers in CI.
- **Removing a flag with its value:** an entry of `remove.flags` or `remove.link_flags` may be an array, such as `["-isystem", "/a"]`, which removes those entries only where they are next to each other in that order, so `-isystem /b` stays. A string is removed wherever it appears, as before. No other `remove.*` key takes an array.
- `forge explain` lists what the `remove.*` keys took out of a target, in a `removed:` block with the table and key of each.

### Changed

- On Unix, `forge run` replaces itself with the program once it is built, as `cargo run` does. The program keeps forge's process id and gets the signals sent to it, and a program killed by a signal is now reported as killed by that signal, not as exit code 128 plus its number (shells show 128 plus the number as before). On Windows `forge` still waits for the program, leaves Ctrl-C to it and exits with its code.
- CI runs everything for macOS in one job, and the release builds both macOS archives in one job, so each needs one macOS runner. A new `CI result` check passes when every job succeeds; a macOS job cancelled because no runner was available only warns, and one that fails fails it. CI also lints the workflow files with actionlint.
- System and dependency headers are now tracked for gcc, clang, Apple clang and `clang-cl`, which compile with `-MD` (`/clang:-MD`) instead of `-MMD`. Before, an edit to such a header, including a dependency's header passed with `-isystem` or `/external:I`, rebuilt nothing. Because the command changed, the first build after upgrading rebuilds those compiles once. `cl` already tracked these headers, and its builds rebuild nothing. `dev/test_examples.py` checks a dependency header edit against the real compilers in CI.
- The `headers:` line of `forge explain` lists only the headers in the project directory or in an include directory of the compile. Standard and system headers are tracked but not listed, and a rebuild reason still names one that changed.
- On Linux and macOS `SIGTERM` and `SIGHUP` now stop `build`, `test`, `run` and `install` as Ctrl-C does, instead of ending `forge` at once. `forge` exits with code 143 or 129 (a shell shows the same numbers as before, but it is now an exit code, not death by the signal). The signal is passed on to the processes `forge` started, also when it was sent to `forge` alone. A second `SIGTERM` or `SIGHUP` is ignored; only a second `SIGINT` ends `forge` at once.
- On Windows, closing the console window, or a shutdown that Windows reports to `forge`, now stops a build the same way, saving the finished work in the few seconds Windows allows. A logoff is not handled.
- `remove.flags` and `remove.link_flags` without `.private` or `.public` now remove from the public list as well as the private one. An existing manifest may therefore pass fewer flags to the targets that depend on one. Write `remove.flags.private` (or `remove.link_flags.private`) to leave the public list alone.
- `forge.db` is now version 3: it records the watched values, and holds each distinct header state once, in a table that the records share. Versions 1 and 2 still load, and converting them rebuilds nothing by itself. The first build records the current watched values as the baseline, and saves `forge.db` even when nothing ran. A forge older than this one cannot read the new file and rebuilds everything.
- A build with nothing to do hashes the tracked files in parallel, and checks records with hashed lookups that share one copy of each header path. Tracking every system header keeps a no-op build of a 1,000-compile project as fast as before.
- A build with nothing to do no longer runs the compilers and the archiver to check their version: the answers are kept in `build/tools.db`. A program is asked again when its name is found by another path or leads to another file, when that file or one its answer depends on (a clang configuration file, a program or DLL that `cl /Bv` names) is changed or replaced, even by one of the same size and modification time, when `CLANG_NO_DEFAULT_CONFIG` or `CCC_OVERRIDE_OPTIONS` changes, or, on macOS, when the selected Xcode, `DEVELOPER_DIR` or `TOOLCHAINS` changes. Only the answer of a successful run is kept, and none if one of those files changed during it, so Apple's `ar` and some BSD ones, which reject `--version`, are still run on every build. Scripts and known launchers (`ccache`, `mpicc`, `snap`, `mise`, Swiftly, Scoop and Chocolatey shims and the like) are also asked on every build. A compiled launcher under another name that runs a compiler elsewhere is not seen through; after upgrading the compiler behind one, run `forge clean --all`, which (as deleting `build/tools.db` does) forces a re-check. The locale is not compared, so a kept answer can be in the language of an earlier build.

### Fixed

- A git dependency whose clone or checkout was interrupted is no longer reused as if it were complete: it is cloned again on the next run. A checkout left by an earlier version is checked once. One with uncommitted changes, or that git cannot read, is moved to `build/deps/<name>.old-<time>` with a warning and cloned again, which needs the network; `forge clean --all` removes these backups.
- A header saved just as a compile started could be recorded as up to date: the time of the launch was taken from a more precise clock than the one that stamps files (Linux and Windows), and a modification time that a filesystem keeps only to the second was compared with it as it was. A file written shortly before a launch (within a few milliseconds, or within the same second on such a filesystem) can now make that task run once more.
- Repeated entries in `flags` and `link_flags` are no longer dropped one by one, which split value-taking flags like `-isystem /a -isystem /b` into `-isystem /a /b`. Each list, as one key of one table writes it or as `pkg-config` or CMake answers for a dependency, is now kept whole, and a command takes it once however many ways it reaches it: the `link_flags` of `[workspace]` are on a link line once, not once per lib. Two lists with the same entries both count. This also applies to the `.pc` files of `forge install` and to `forge explain`. A string in `remove.flags` or `remove.link_flags` still removes a value wherever it appears. A command that changes because of this runs again on the first build after upgrading.
- A flag that takes its value as the next word, such as `-include`, `-x`, `-Xlinker`, `-arch` or `--sysroot`, now keeps it in what `pkg-config` or CMake answers for a dependency. Before, the value went to the link flags: `-include config.h` compiled with a bare `-include` and linked with `config.h`. The CMake link probe drops `-rpath` with its directory, as it drops `-Wl,-rpath`.
  - An MSVC-like link (`cl`, `clang-cl`) drops a GNU flag and value pair such as `-Xlinker <value>` from such an answer, with the warning that other GNU link options get.
  - The dependency cache that 0.3.0 wrote is ignored once: the first build after upgrading probes `system` dependencies again and runs `cmake --build` for `cmake` ones.

## 0.3.0

Third test release. Adds `forge test`, `forge install`, early cutoff, a dependency cache and build logs. Manifests written for 0.2.0 keep working, except that `test` is now reserved in `lib` tables (see Changed).

### Added

- **`forge install`:** copies programs, libraries and public headers to a prefix, in a `bin/`, `lib/`, `include/` layout, and writes a `pkg-config` file for every installed library, so other projects (forge, CMake, Makefiles) can use it.
  - `forge install [TARGET...] [--prefix DIR] [--destdir DIR] [-p PROFILE] [--opt NAME=VALUE]... [--target ARCH-OS] [--toolchain FILE] [-j N] [-v]` builds what it installs, in the `release` profile unless `-p` says otherwise, and installs nothing if the build fails. The prefix defaults to `/usr/local` and is required for Windows targets.
  - Layout: `bin/`, `lib/` (on Windows, DLLs in `bin/` and import libraries in `lib/`), `include/` (public headers only) and `lib/pkgconfig/<name>.pc`. Installed programs run from the prefix without setup. `--destdir` stages under a directory while the `.pc` files keep the real prefix.
  - Each `.pc` has the library's public defines and flags (and `<NAME>_SHARED` for a shared library), `Requires` for the project's other libraries and for `system` dependencies found through `pkg-config`, and `Libs`.
  - A public `header-only` dependency, and a `sources`, `cmake` or `prebuilt` dependency that a consumer would need to link, are errors in this version. Tests are never installed. No uninstall and no CMake config files.
- **`forge test`:** tests are declared in the manifest and run with one command. `[test.<name>]` is a test of public APIs, like a `bin`; `[lib.<lib>.test.<name>]` is a test of a library with full access to it (its private includes, defines and flags, and its internal functions, even in a shared library, because it links the library's object files). Both take every `bin` key and `programs` (each matching file is its own program), `labels`, `args` and `timeout`. See section 6.6 of the manifest specification and `examples/testing`.
  - `forge test [WORD...] [-l LABEL]... [--skip WORD]... [--list] [-j N] [-v] [-- ARGS...]` selects by table name, library, label or path. A word, label or `--skip` word that matches nothing, and an empty selection, are errors.
  - Programs run in parallel in the manifest directory. Each result is a `PASS` or `FAIL` line, a failed program's output follows it, and the exit code is 0 or 1. A `timeout` kills the program and every process it started.
  - `forge build` builds tests only when named (`forge build engine/unit`). Programs go to `build/<profile>/test/<name>`.
  - A source file in both a test and a `lib` or `bin` is a configure error.
  - Spec draft 0.5.
- `forge init` adds `tests/smoke.cpp` (or `.c`) and a `[test.smoke]` table to a new project, and to an existing one without a `tests/` directory when its generated globs would not match the file.
- **Early cutoff:** an archive or link that was planned only because an upstream task is being rebuilt is skipped when the rebuilt files come out byte-identical (`--verbose` prints `Skipping <output> (rebuilt inputs are unchanged)`). `forge explain` shows such a reason as `<path> was rebuilt (skipped if it comes out unchanged)`.
- Deterministic tool output, which early cutoff relies on: `/Brepro` for `cl` and `clang-cl` compiles, MSVC `lib` archives and links; `-mno-incremental-linker-compatible` and `-Wl,/Brepro` for `clang` targeting Windows; `-Wl,--no-insert-timestamp` for MinGW `gcc` links; `ZERO_AR_DATE=1` in the environment of archive and link commands targeting macOS. Debug builds are cut off less often, because debug info can embed source checksums.
- **Dependency cache:** a build reuses what it found or built for a dependency when nothing it depends on changed, and says so with `--verbose`.
  - A `system` probe (`pkg-config`, or CMake `find_package`) is recorded in `deps.db` in the build directory and used again while the dependency's settings, the platform, the compiler, the `pkg-config` program, the `sysroot`, `PKG_CONFIG_PATH`, `PKG_CONFIG_LIBDIR`, `PKG_CONFIG_SYSROOT_DIR`, `CMAKE_PREFIX_PATH`, `CMAKE_MODULE_PATH`, `CMAKE_FRAMEWORK_PATH`, `CMAKE_APPBUNDLE_PATH` and `PATH` are the same and the library files, include directories and `.pc` files it reported (those of the packages it requires too) and the directories `pkg-config` looks in for `.pc` files keep their size and modification time. A dependency that is not found is never cached.
  - `cmake --build` is skipped for a `git` CMake dependency whose configuration, compiler and checkout (its changes and untracked files, content included) are unchanged and whose built files (CMake's File API reply and the exposed libraries) have the content they had. A `path` CMake dependency always builds.
  - `--refresh-deps` (on `build`, `run`, `test` and `install`) ignores the cache for one command. `--verbose` prints `Using cached <name> (...)`, `Probing <name>: <what changed>` or `Building <name>: <what changed>`. `forge clean` removes `deps.db`.
- **Build logs:** every `build`, `run`, `test` and `install` writes `build/<profile>/logs/<UTC time>/`, and the five newest are kept.
  - `build.log` has the command line, every finished task with its command and full output, early-cutoff skips, dependency steps and the result. `timings.tsv` has one row per task or dependency step (`start_ms`, `duration_ms`, `kind`, `name`, `result`). `deps/` has the full output of each CMake configure and build and of each system probe. `forge test` also writes `test.log`, with the output of passing programs too.
  - A failure ends with `note: full output in <path>`, naming `build.log`, the failed dependency step's log or `test.log`. A failed CMake step also adds `(full output: <path>)` to its error. `--verbose` ends a successful command with `Logs: <directory>`. A log that cannot be written is a warning and never fails the build.
- `dev/test_examples.py` checks early cutoff, and the dependency cache and the build logs (a git CMake dependency built, reused, refreshed, logged and pruned), against the real compilers and CMake in CI.

### Changed

- `test` is reserved in `lib` tables, where it can only hold test sub-tables. A manifest with a `test` key on a `lib` is now an error.
- The first build after upgrading rebuilds tasks whose commands gained a flag or an environment variable: MSVC, `clang-cl` and Windows `clang` compiles, archives and links, MinGW `gcc` links, and macOS archives and links.
- Fewer dependencies: `postcard` no longer enables its default `heapless-cas` feature, which drops `heapless` 0.7 (several unsoundness advisories), the unmaintained `atomic-polyfill` and nine other crates. Unused `clap` features are no longer requested.

### Security

- `serde_json` updated to 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659); also `serde` 1.0.230 (1.0.229 was yanked) and `rustix` 1.1.7 (RUSTSEC-2026-0486).

### Known limitations

- Environment variables that change compilation (`CPATH`, `SDKROOT`, ...) are not part of the task fingerprint, and a new header earlier in the include path that shadows an existing one is not detected (see the roadmap).
- `forge install` has no uninstall and writes no CMake config files; a public `header-only` dependency, and a `sources`, `cmake` or `prebuilt` dependency a consumer would need to link, are errors.
- Files changed by hand inside a dependency's CMake build directory are not all noticed by the dependency cache; `--refresh-deps` rebuilds after such a change.

## 0.2.0

Second test release. Adds shared libraries; manifests written for 0.1.0 keep working unchanged (libraries stay static unless they say `kind = "shared"`).

Also on crates.io from this release: `cargo install forge-build`.

### Added

- **Shared libraries:** `kind = "shared"` on a `lib` builds a `.dll` (with its import library) on Windows, a `.so` on Linux and BSD and a `.dylib` on macOS. `kind` may be a lookup such as `"${option.lib_kind}"`. See section 6.5 of the manifest specification (draft 0.4) and `examples/shared-library`.
  - forge defines `<NAME>_SHARED` (public) and `<NAME>_BUILDING` (private) so a header can pick `dllexport`, `dllimport` or default visibility.
  - A shared library links the static libraries and `sources` dependencies it reaches; consumers link only the shared library. Link-side settings (`system`, `link_flags`, library files) of what is inside it stop at the library.
  - Static libraries, `sources` dependencies and `cmake` dependencies that go into a shared library are built position-independent (not on Windows).
  - Programs run from the build directory without setup: DLLs sit next to the executables on Windows, and executables and shared libraries get `$ORIGIN` or `@loader_path` run paths elsewhere.
  - Spec draft 0.4.

### Known limitations

- Shared libraries from dependencies (a `cmake` shared target, a prebuilt `.so`/`.dll`) are not supported yet, and libraries have no version in their file names (`libfoo.so.1`).
- The warning for a static library linked both directly and through a shared library covers your own libraries and `sources` dependencies only.
- `output` names get `.dll` appended on Windows even when they already end in `.dll`.

## 0.1.0

First test release. The manifest format ([spec draft 0.3](docs/manifest-spec.md)) may still change between 0.x releases.

### What works

- **Manifest:** a declarative `project.toml` with one key grammar for visibility and platform conditions (`defines.public.windows`), typed options (`--opt name=value`), variant features with `when` guards, profiles, `remove.*`, lookups (`${os}`, `${option.x}`, ...) and per-dependency aliases. Unknown keys, tables, conditions and lookups are errors, reported as `project.toml:<line>:`.
- **Targets:** static libraries, header-only libraries and executables, with C and C++ in one project.
- **Dependencies:** `header-only`, `sources`, `prebuilt`, `cmake` (CMake File API, system libraries detected) and `system` (pkg-config, then CMake). They come from a local `path` or `git`, pinned in `project.lock`, with submodules. `forge update` re-pins them.
- **Compilers:** gcc, clang, Apple clang, MSVC `cl` and `clang-cl` on Linux, macOS and Windows. Abstract settings (`warnings`, `opt`, `lto`, `debug_info`) map to each compiler.
- **Cross builds:** `--target <arch>-<os>` and `--toolchain <file>`, with pkg-config for the target platform.
- **Builds:** content-based rebuild decisions, compiler-reported header dependencies, parallel builds, and a build database per profile and target.
- **Commands:**
  - `build`
  - `run`
  - `init`
  - `explain` (merged configuration with value origins, and why each task rebuilds)
  - `graph`
  - `compdb`, plus `compile_commands.json` written on every build
  - `update`
  - `clean`

### Known limitations

- No shared libraries yet (`kind = "shared"` is planned for 0.2.0).
- No test targets and no install step.
- `system` dependencies that ship only a static library in a default directory may lose their private link libraries.
- Static cmake libraries need CMake ≥ 3.19 for their system libraries to be detected.

### Binaries

Each archive contains `forge` and `forge-build`, which are the same program. Use `forge-build` if another `forge` (for example Foundry's) is already on your `PATH`.
