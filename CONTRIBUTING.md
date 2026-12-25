# Contributing to Forge

Bug reports and ideas are welcome as [issues](https://github.com/bantunesfranco/forge-build/issues). Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## Build and test

You need Rust 1.89 or newer and a C/C++ compiler. CI checks all of this, so run it before you open a pull request:

```text
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo build --release --locked
CC=gcc CXX=g++ python3 dev/test_examples.py    # the example projects
```

`CC` and `CXX` choose the compiler for the examples; without them Forge uses its default.

On Windows, run cargo from PowerShell, not Git Bash, whose `/usr/bin/link` hides MSVC's `link.exe`. For MSVC use a Developer PowerShell:

```text
$env:RUSTDOCFLAGS = "-D warnings"; cargo doc --locked --no-deps
$env:CC = "cl"; $env:CXX = "cl"; python dev/test_examples.py
```

If you change dependencies, also run `cargo deny check licenses bans sources` (`cargo install --locked cargo-deny`). If you change a workflow, CI lints it with [actionlint](https://github.com/rhysd/actionlint); pin any new action to a full commit SHA, with its version in a comment.

## Tests must not depend on the host

The tests run on Linux, macOS, Windows and under Wine, and must pass on all of them.

- A test of a plan or of command lines pins the platform (`--target`) and gives its fixture a toolchain file (`Fixture::with_toolchain` in `tests/common`), so every host gets the same result.
- Do not hard-code `/`, `.exe` or `.so`. Join paths with `Path::join` and use the helpers in `tests/common`.
- Forge shows paths through `path_arg`, which drops the Windows `\\?\` prefix. Compare a displayed path through it too.
- A test that needs a real compiler, CMake or git skips itself when the tool is missing. One that needs `rustc` (the Ctrl-C tests build a helper with it) fails instead, unless `FORGE_TEST_NO_RUSTC=1` is set, as CI does under Wine.

## Pull requests

- Open the pull request against `main`.
- Add a line under `## Unreleased` in [CHANGELOG.md](CHANGELOG.md) for a change that users would notice.
- The `CI result` check must pass. It covers every CI job.
- A contribution from outside needs one approving review.

## License

Contributions are licensed as the [Contribution section of the README](README.md#contribution) says.
