
#!/usr/bin/env python3
"""Integration tests for Forge's example projects.

These tests are separate from `cargo test`. They invoke the built Forge
binary and real C/C++ toolchains.

Usage:
    cargo build --release
    python3 dev/test_examples.py

Optional environment variables:
    FORGE_BIN  Path to the Forge executable.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent
EXAMPLES = ROOT / "examples"

FORGE = Path(
    os.environ.get(
        "FORGE_BIN",
        str(
            ROOT
            / "target"
            / "release"
            / ("forge.exe" if sys.platform == "win32" else "forge")
        ),
    )
).resolve()

PROJECTS = {
    "c-library": {
        "expected_output": [
            "sqrt(25.0) = 5.0",
            "clamp(42, 0, 10) = 10.0",
        ],
    },
    "cpp-profiles": {
        "expected_output": [
            "Hello, Forge!",
        ],
    },
    "mixed-language": {
        "expected_output": [
            "Message: Hello from Forge",
            "Checksum: 0x",
        ],
    },
    "features": {
        "expected_output": [
            "legacy: removed",
        ],
    },
    "shared-library": {
        "expected_output": [
            "area(3, 4) = 12",
            "diagonal(3, 4) = 5",
        ],
    },
}


class IntegrationTestFailure(Exception):
    """Raised when an integration test fails."""


def run(
    command: list[str],
    *,
    cwd: Path,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    """Run a command and capture its output."""
    result = subprocess.run(
        command,
        cwd=cwd,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )

    if check and result.returncode != 0:
        raise IntegrationTestFailure(
            f"Command failed with exit code {result.returncode}:\n"
            f"  {' '.join(command)}\n\n"
            f"stdout:\n{result.stdout}\n"
            f"stderr:\n{result.stderr}"
        )

    return result


def require_tool(name: str) -> None:
    """Ensure a required executable is available."""
    if not shutil.which(name):
        raise IntegrationTestFailure(
            f"Required tool '{name}' was not found on PATH."
        )


def require_project(name: str) -> Path:
    """Return an example directory after validating its existence."""
    project = EXAMPLES / name

    if not project.is_dir():
        raise IntegrationTestFailure(
            f"Example project does not exist: {project}"
        )

    manifest = project / "project.toml"
    if not manifest.is_file():
        raise IntegrationTestFailure(
            f"Missing manifest: {manifest}"
        )

    return project


def copy_project(source: Path, destination: Path) -> Path:
    """Copy an example into an isolated temporary directory."""
    project = destination / source.name
    shutil.copytree(source, project)
    return project


def forge(
    project: Path,
    *arguments: str,
    check: bool = True,
) -> subprocess.CompletedProcess[str]:
    """Run Forge against a project's manifest."""
    return run(
        [
            str(FORGE),
            *arguments,
            "--manifest",
            str(project / "project.toml"),
        ],
        cwd=project,
        check=check,
    )


def build(
    project: Path,
    *,
    profile: str | None = None,
    options: tuple[str, ...] = (),
) -> subprocess.CompletedProcess[str]:
    arguments = ["build", "-v"]

    if profile:
        arguments.extend(["--profile", profile])

    for option in options:
        arguments.extend(["--opt", option])

    result = forge(project, *arguments)

    # MSVC must keep its PDBs below build/, never next to the manifest.
    stray = sorted(p.name for p in project.glob("*.pdb"))
    if stray:
        raise IntegrationTestFailure(
            f"build left debug-info files in the project root: {stray}"
        )

    return result


def executable(project: Path, name: str, profile: str) -> Path:
    """Return the expected executable path for the current platform."""
    if sys.platform == "win32":
        name += ".exe"

    return project / "build" / profile / "bin" / name


def library_files(project: Path, name: str, profile: str, shared: bool) -> list[Path]:
    """Return where a lib's output may be on the current platform.

    On Windows a static library is `<name>.lib` with MSVC-like compilers and
    `lib<name>.a` with clang and gcc, so there is more than one candidate.
    """
    build_dir = project / "build" / profile

    if sys.platform == "win32":
        if shared:
            return [build_dir / "bin" / f"{name}.dll"]
        return [build_dir / "lib" / f"{name}.lib", build_dir / "lib" / f"lib{name}.a"]

    if shared:
        suffix = "dylib" if sys.platform == "darwin" else "so"
        return [build_dir / "lib" / f"lib{name}.{suffix}"]

    return [build_dir / "lib" / f"lib{name}.a"]


def has_library(project: Path, name: str, profile: str, shared: bool) -> bool:
    return any(p.is_file() for p in library_files(project, name, profile, shared))


def run_program(
    project: Path,
    name: str,
    profile: str,
    expected_output: list[str],
) -> str:
    """Run a built example and verify its output."""
    program = executable(project, name, profile)

    if not program.is_file():
        raise IntegrationTestFailure(
            f"Expected executable was not produced: {program}"
        )

    result = run([str(program)], cwd=project)
    output = result.stdout

    for expected in expected_output:
        if expected not in output:
            raise IntegrationTestFailure(
                f"{name}: expected output to contain {expected!r}, "
                f"but got:\n{output}"
            )

    return output


def test_c_library(temp_root: Path) -> None:
    print("[TEST] c-library")

    source = require_project("c-library")
    project = copy_project(source, temp_root)

    build(project)
    run_program(
        project,
        "c-library",
        "debug",
        PROJECTS["c-library"]["expected_output"],
    )

    build(project, profile="release")
    run_program(
        project,
        "c-library",
        "release",
        PROJECTS["c-library"]["expected_output"],
    )

    forge(project, "clean")

    if executable(project, "c-library", "debug").exists():
        raise IntegrationTestFailure(
            "c-library executable still exists after forge clean"
        )

    print("[PASS] c-library")


def test_cpp_profiles(temp_root: Path) -> None:
    print("[TEST] cpp-profiles")

    source = require_project("cpp-profiles")
    project = copy_project(source, temp_root)

    build(project, profile="debug")
    debug_output = run_program(
        project,
        "cpp-profiles",
        "debug",
        PROJECTS["cpp-profiles"]["expected_output"],
    )

    if "Debug configuration" not in debug_output:
        raise IntegrationTestFailure(
            "Debug profile did not produce the expected debug output:\n"
            f"{debug_output}"
        )

    build(project, profile="release")
    release_output = run_program(
        project,
        "cpp-profiles",
        "release",
        PROJECTS["cpp-profiles"]["expected_output"],
    )

    if "Release configuration" not in release_output:
        raise IntegrationTestFailure(
            "Release profile did not produce the expected release output:\n"
            f"{release_output}"
        )

    # Header tracking works with whichever compiler built it: an edited
    # header rebuilds exactly the files that include it, and nothing else.
    header = project / "include" / "greeting.hpp"
    header.write_text(header.read_text() + "\n// edited\n")
    rebuilt = build(project, profile="debug").stdout
    for source in ("src/main.cpp", "src/greeting.cpp"):
        if f"Compiling {source}" not in rebuilt:
            raise IntegrationTestFailure(
                f"editing greeting.hpp did not rebuild {source}:\n{rebuilt}"
            )
    unchanged = build(project, profile="debug").stdout
    if "Build is up to date" not in unchanged:
        raise IntegrationTestFailure(
            f"a second build after the header edit was not up to date:\n{unchanged}"
        )

    graph = forge(project, "graph", "--dot")
    if "digraph" not in graph.stdout:
        raise IntegrationTestFailure(
            "forge graph --dot did not produce a DOT graph"
        )

    explanation = forge(project, "explain")
    if not explanation.stdout.strip():
        raise IntegrationTestFailure(
            "forge explain produced no output"
        )

    print("[PASS] cpp-profiles")


def test_mixed_language(temp_root: Path) -> None:
    print("[TEST] mixed-language")

    source = require_project("mixed-language")
    project = copy_project(source, temp_root)

    build(project)
    run_program(
        project,
        "mixed-language",
        "debug",
        PROJECTS["mixed-language"]["expected_output"],
    )

    build(project, profile="release")
    run_program(
        project,
        "mixed-language",
        "release",
        PROJECTS["mixed-language"]["expected_output"],
    )

    print("[PASS] mixed-language")


def test_dependencies(temp_root: Path) -> None:
    """Build and run the example that consumes a local source dependency."""
    print("[TEST] dependencies")

    source = require_project("dependencies")
    dependency_project = temp_root / "c-library"
    if not dependency_project.is_dir():
        copy_project(require_project("c-library"), temp_root)
    project = copy_project(source, temp_root)
    expected = PROJECTS["c-library"]["expected_output"]

    build(project)
    run_program(project, "dependencies", "debug", expected)

    build(project, profile="release")
    run_program(project, "dependencies", "release", expected)

    print("[PASS] dependencies")


def test_features(temp_root: Path) -> None:
    """Options, a variant feature, lookups, remove.* and the option cache."""
    print("[TEST] features")

    source = require_project("features")
    project = copy_project(source, temp_root)
    expected = PROJECTS["features"]["expected_output"]

    build(project)
    default_output = run_program(
        project,
        "features",
        "debug",
        [*expected, "level: low", "scaled sqrt: 4.0", "asserts: on"],
    )

    build(project, options=("level=high",))
    high_output = run_program(
        project,
        "features",
        "debug",
        [*expected, "level: high", "scaled sqrt: 16.0", "asserts: on"],
    )

    if high_output == default_output:
        raise IntegrationTestFailure(
            "--opt level=high did not change the program output"
        )

    if not (project / "build" / "options.toml").is_file():
        raise IntegrationTestFailure("--opt did not write build/options.toml")

    # The option cache applies to later runs, so release also gets `high`.
    build(project, profile="release")
    run_program(
        project,
        "features",
        "release",
        [*expected, "level: high", "scaled sqrt: 16.0", "asserts: off"],
    )

    explanation = forge(project, "explain", "features").stdout
    if "LEVEL_SCALE=4" not in explanation or "FEATURES_LEGACY" in explanation:
        raise IntegrationTestFailure(
            "forge explain features did not show the merged configuration:\n"
            f"{explanation}"
        )

    print("[PASS] features")


def test_shared_library(temp_root: Path) -> None:
    """A shared lib that links a static one, then the same project all static."""
    print("[TEST] shared-library")

    source = require_project("shared-library")
    expected = PROJECTS["shared-library"]["expected_output"]

    shared_root = temp_root / "shared"
    shared_root.mkdir()
    project = copy_project(source, shared_root)

    build(project)
    run_program(project, "shared-library", "debug", ["geometry is shared", *expected])

    if not has_library(project, "geometry", "debug", shared=True):
        raise IntegrationTestFailure(
            "the shared library was not produced: "
            f"{library_files(project, 'geometry', 'debug', shared=True)}"
        )

    # The static library inside it stays in `lib/` and is not a consumer's input.
    if not has_library(project, "vec", "debug", shared=False):
        raise IntegrationTestFailure("the static library vec was not produced")

    build(project, profile="release")
    run_program(project, "shared-library", "release", ["geometry is shared", *expected])

    explanation = forge(project, "explain", "geometry").stdout
    if "GEOMETRY_SHARED" not in explanation:
        raise IntegrationTestFailure(
            f"forge explain geometry does not show the export macros:\n{explanation}"
        )

    static_root = temp_root / "static"
    static_root.mkdir()
    project = copy_project(source, static_root)

    build(project, options=("lib_kind=static",))
    run_program(project, "shared-library", "debug", ["geometry is static", *expected])

    if not has_library(project, "geometry", "debug", shared=False):
        raise IntegrationTestFailure("lib_kind=static did not produce a static library")
    if has_library(project, "geometry", "debug", shared=True):
        raise IntegrationTestFailure("lib_kind=static still produced a shared library")

    print("[PASS] shared-library")


def write_cutoff_project(root: Path) -> Path:
    """Write a small library and program for the early-cutoff test.

    A dedicated project rather than an example: it needs a profile without
    debug info or LTO, and a comment to rewrite.
    """
    project = root / "cutoff"
    (project / "src").mkdir(parents=True)
    (project / "include").mkdir()

    (project / "project.toml").write_text(
        '[workspace]\n'
        'name    = "cutoff"\n'
        'version = "0.1.0"\n'
        'c       = "17"\n'
        '\n'
        '[profile.cutoff]\n'
        'opt        = "speed"\n'
        'debug_info = false\n'
        'lto        = false\n'
        '\n'
        '[lib.shapes]\n'
        'sources        = ["src/shapes.c", "src/more.c"]\n'
        'include.public = ["include"]\n'
        '\n'
        '[bin.cutoff]\n'
        'sources = ["src/main.c"]\n'
        'deps    = ["shapes"]\n'
    )
    (project / "include" / "shapes.h").write_text(
        "int area(int width, int height);\n"
        "int perimeter(int width, int height);\n"
    )
    (project / "src" / "shapes.c").write_text(
        "// edited comment: first version\n"
        '#include "shapes.h"\n'
        "\n"
        "int area(int width, int height)\n"
        "{\n"
        "    return width * height;\n"
        "}\n"
    )
    (project / "src" / "more.c").write_text(
        '#include "shapes.h"\n'
        "\n"
        "int perimeter(int width, int height)\n"
        "{\n"
        "    return 2 * (width + height);\n"
        "}\n"
    )
    (project / "src" / "main.c").write_text(
        "#include <stdio.h>\n"
        '#include "shapes.h"\n'
        "\n"
        "int main(void)\n"
        "{\n"
        '    printf("area = %d, perimeter = %d\\n", area(3, 4), perimeter(3, 4));\n'
        "    return 0;\n"
        "}\n"
    )
    return project


def progress_lines(output: str, verb: str) -> list[str]:
    """Return the `<verb> ...` progress lines of a build's output."""
    return [line for line in output.splitlines() if line.startswith(f"{verb} ")]


def test_early_cutoff(temp_root: Path) -> None:
    """Rebuilt inputs that come out identical skip the archive and the link.

    This checks that the compiler produces the same object for an edit that
    changes no code (Forge asks for deterministic output), and that the
    cutoff then skips the archive and the link; neither of those runs in the
    second build, so their own determinism is not compared here. Debug info
    embeds source checksums on clang and MSVC, so the profile has none.
    """
    print("[TEST] early-cutoff")

    project = write_cutoff_project(temp_root)
    profile = "cutoff"
    expected = ["area = 12, perimeter = 14"]

    build(project, profile=profile)
    run_program(project, "cutoff", profile, expected)

    # Same line count, so nothing that depends on line numbers changes either.
    source = project / "src" / "shapes.c"
    source.write_text(
        source.read_text().replace("first version", "second version")
    )

    rebuilt = build(project, profile=profile).stdout
    compiled = progress_lines(rebuilt, "Compiling")
    if len(compiled) != 1 or "shapes.c" not in compiled[0]:
        raise IntegrationTestFailure(
            f"expected exactly one compile, of shapes.c, but got {compiled}:\n{rebuilt}"
        )
    for verb in ("Archiving", "Linking"):
        extra = progress_lines(rebuilt, verb)
        if extra:
            raise IntegrationTestFailure(
                f"a comment edit still ran {verb.lower()}: {extra}\n{rebuilt}"
            )
    skipped = progress_lines(rebuilt, "Skipping")
    if len(skipped) != 2 or not all("unchanged" in line for line in skipped):
        raise IntegrationTestFailure(
            f"expected the archive and the link to be skipped, but got {skipped}:\n{rebuilt}"
        )
    run_program(project, "cutoff", profile, expected)

    unchanged = build(project, profile=profile).stdout
    if "Build is up to date" not in unchanged:
        raise IntegrationTestFailure(
            f"a build after the cutoff was not up to date:\n{unchanged}"
        )

    print("[PASS] early-cutoff")


def main() -> int:
    if not FORGE.is_file():
        print(
            f"error: Forge binary not found: {FORGE}\n"
            "Build it first with: cargo build --release",
            file=sys.stderr,
        )
        return 2

    if not sys.platform.startswith(("linux", "darwin", "win32")):
        print(
            "error: these integration tests currently target Linux, macOS and Windows",
            file=sys.stderr,
        )
        return 2

    try:
        for name in ("CC", "CXX"):
            compiler = os.environ.get(name)
            if compiler:
                require_tool(compiler)
            else:
                candidates = (
                    ("clang", "gcc")
                    if name == "CC"
                    else ("clang++", "g++")
                )
                if sys.platform == "win32":
                    candidates += ("cl", "clang-cl")
                if not any(shutil.which(candidate) for candidate in candidates):
                    raise IntegrationTestFailure(
                        f"No suitable {name} compiler found. "
                        f"Install one or set {name} explicitly."
                    )

        with tempfile.TemporaryDirectory(prefix="forge-examples-") as temp:
            temp_root = Path(temp)

            test_c_library(temp_root)
            test_cpp_profiles(temp_root)
            test_mixed_language(temp_root)
            test_dependencies(temp_root)
            test_features(temp_root)
            test_shared_library(temp_root)
            test_early_cutoff(temp_root)

    except (IntegrationTestFailure, OSError) as error:
        print(f"\n[FAIL] {error}", file=sys.stderr)
        return 1

    print("\nAll example integration tests passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
