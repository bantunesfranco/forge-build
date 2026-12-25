# Development scripts

These scripts test Forge against real C and C++ toolchains. They are developer tools, not part of the Rust test suite, and are not run by `cargo test`.

## Requirements

- Python 3
- A built Forge binary
- A C and C++ compiler (`clang`, `gcc`, Apple clang, or on Windows `cl` or `clang-cl`)
- A C++ compiler (`clang++` or `g++`)
- An archiver (`ar`, `llvm-ar` or `lib`) if required by the examples

## Building Forge

Build the binary first:

```sh
cargo build --release
```

## Integration tests — `test_examples.py`

Run the integration tests for the example projects:

```sh
python3 dev/test_examples.py
```

The suite invokes Forge as a real subprocess and tests the projects under `examples/`:

- **`c-library`** — builds and runs a C application, tests the release profile, and checks cleaning.
- **`cpp-profiles`** — builds and runs a C++ application with debug and release profiles, and checks graph and explain output.
- **`mixed-language`** — builds and runs a C++ application containing C source files, using the configured C++ compiler.
- **`dependencies`** — builds and runs an application against the sibling `c-library` source dependency.
- **`features`** — builds and runs a project that uses an option, a variant feature, a `${option.*}` lookup, `remove.*` and logical system libraries. It runs the default build, `--opt level=high` (checking that the output changes and that `build/options.toml` is written), `--profile release` (which reuses the cached option) and `explain features`.
- **`install`** — installs the `shared-library` example with `forge install --prefix` into a temporary directory and checks the bin, the shared library (per-OS name and location), the public headers and `lib/pkgconfig/geometry.pc`. It runs the installed program from the prefix and expects the same output as the built one, then checks that `--destdir` stages the files under it while the `.pc` keeps `prefix=` set to the real prefix. Where `pkg-config` is on `PATH` and the OS is not Windows, it also compiles a small consumer with `$CXX $(pkg-config --cflags --libs geometry)` and an rpath to the prefix, and runs it; otherwise that step is skipped and the test says so.
- **`testing`** — a library with a scoped test (`[lib.textkit.test.unit]`: three single-file programs and a shared helper, one of them calling an internal function through the library's private header) and a top-level test with `labels`, `args` and a `timeout`. It checks that `forge test --list` builds nothing and that `forge build` builds no test program, then that `forge test` passes and selects by library, table, program, label and path, with `-l` and `--skip`. It also checks that an unknown word is an error, and that a deliberately broken test makes `forge test` exit 1 with a `FAIL` line, the other programs' `PASS` lines and the failed program's output.

- **`early-cutoff`** — builds a small library and program in a profile without debug info or LTO, rewrites a comment in a library source and builds again with `-v`. It expects one compile, no archive or link, and `Skipping` lines. This checks that the compiler in use produces identical objects for an edit that changes no code, and that the cutoff then skips the archive and the link. It does not compare archiver or linker output, since neither runs in the second build.
- **`watched-environment`** — builds the same small project, then builds it with an empty directory added to `CPATH` (`INCLUDE` when `CC` is `cl` or `clang-cl`). It expects all three files to recompile with `--verbose` naming the variable, the next build with the same value to be up to date, and the original value to recompile them again. The variable is set only for the Forge subprocess.
- **`dependency-cache-and-logs`** — generates a project with a `git` CMake dependency (a small library in a local repository, so no network is needed) and builds it several times. It expects `build.log`, `timings.tsv` and the dependency logs in a single run directory after the first build, `Using cached m (` and a `cached` row in the second, `--refresh-deps` to build the dependency again, only the 5 newest run directories after more builds, and a build of broken source to end with `note: full output in <path>` naming that run's `build.log`. It is skipped, and says so, without `cmake` or `git` on `PATH`.
- **`interrupt`** (Linux and macOS; skipped on Windows) — builds the `shared-library` example with a compiler wrapper that lets one compile through and holds the others, sends `SIGINT` to the build's process group and expects exit code 130 and one kept task. The next build, with the same wrapper no longer waiting, must compile only the two unfinished files.

Each example is copied into a temporary directory before testing, so generated files and build artifacts do not modify the original examples.

By default, the script looks for the Forge binary at `target/release/forge`. Override this with `FORGE_BIN` if needed:

```sh
FORGE_BIN=target/debug/forge \
  python3 dev/test_examples.py
```

Compiler selection follows the environment (`CC` and `CXX`). Set them to choose the compilers used by Forge and the test environment:

```sh
CC=clang CXX=clang++ \
  python3 dev/test_examples.py
```

## Platform support

The integration suite runs on Linux, macOS and Windows (with `cl`, `clang-cl`, `clang` or `gcc` on `PATH`).

## Scope

These tests verify representative end-to-end workflows using Forge's documented examples. They complement the Rust test suite; they do not replace focused tests for malformed manifests, invalid configuration, error handling, or other edge cases. Such cases should use isolated temporary projects rather than complicating the user-facing examples.
