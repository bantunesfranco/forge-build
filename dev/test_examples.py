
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
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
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
    "testing": {
        "expected_output": [
            "trimmed: 'forge runs the tests'",
            "words: 4",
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
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run a command and capture its output (`env=None` inherits ours)."""
    result = subprocess.run(
        command,
        cwd=cwd,
        env=env,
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
    env: dict[str, str] | None = None,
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
        env=env,
    )


def build(
    project: Path,
    *,
    profile: str | None = None,
    options: tuple[str, ...] = (),
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    arguments = ["build", "-v"]

    if profile:
        arguments.extend(["--profile", profile])

    for option in options:
        arguments.extend(["--opt", option])

    result = forge(project, *arguments, env=env)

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
    # The removed define is named once: on its line of the `removed:` block.
    legacy = [line for line in explanation.splitlines() if "FEATURES_LEGACY" in line]
    if (
        "LEVEL_SCALE=4" not in explanation
        or len(legacy) != 1
        or "(remove.defines.public)" not in legacy[0]
    ):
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


def installed_files(prefix: Path, name: str, bin_name: str) -> list[Path]:
    """Return the files `forge install` places for the shared-library example."""
    if sys.platform == "win32":
        files = [
            prefix / "bin" / f"{bin_name}.exe",
            prefix / "bin" / f"{name}.dll",
            prefix / "lib" / f"{name}.lib",
        ]
    else:
        suffix = "dylib" if sys.platform == "darwin" else "so"
        files = [prefix / "bin" / bin_name, prefix / "lib" / f"lib{name}.{suffix}"]

    return [
        *files,
        prefix / "include" / "geometry.hpp",
        prefix / "include" / "vec.hpp",
        prefix / "lib" / "pkgconfig" / f"{name}.pc",
    ]


def pc_value(pc: Path, key: str) -> str | None:
    """Return the value of a `key=value` variable line of a .pc file."""
    for line in pc.read_text().splitlines():
        if line.startswith(f"{key}="):
            return line[len(key) + 1 :]
    return None


def test_install(temp_root: Path) -> None:
    """Install the shared-library example, run it from the prefix, consume it."""
    print("[TEST] install")

    source = require_project("shared-library")
    project = copy_project(source, temp_root)

    # What the example prints, from the build tree.
    build(project, profile="release")
    expected = run_program(project, "shared-library", "release", [])
    if "geometry is shared" not in expected:
        raise IntegrationTestFailure(f"unexpected example output:\n{expected}")

    prefix = temp_root / "prefix"
    result = forge(project, "install", "--prefix", str(prefix))
    if f"Installed to {prefix}" not in result.stdout:
        raise IntegrationTestFailure(
            f"forge install did not report the prefix:\n{result.stdout}"
        )

    for path in installed_files(prefix, "geometry", "shared-library"):
        if not path.is_file():
            raise IntegrationTestFailure(f"forge install did not install {path}")

    # The installed program runs from the prefix, with no environment set up.
    installed_bin = prefix / "bin" / (
        "shared-library.exe" if sys.platform == "win32" else "shared-library"
    )
    output = run([str(installed_bin)], cwd=prefix).stdout
    if output != expected:
        raise IntegrationTestFailure(
            "the installed program prints something else than the built one:\n"
            f"installed:\n{output}\nbuilt:\n{expected}"
        )

    pc = prefix / "lib" / "pkgconfig" / "geometry.pc"
    if "-DGEOMETRY_SHARED" not in pc.read_text():
        raise IntegrationTestFailure(
            f"geometry.pc does not define GEOMETRY_SHARED:\n{pc.read_text()}"
        )

    # --destdir stages under <destdir>/<prefix>, and the .pc names the real prefix.
    destdir = temp_root / "stage"
    forge(project, "install", "--prefix", str(prefix), "--destdir", str(destdir))
    staged = destdir.joinpath(*prefix.parts[1:])
    for path in installed_files(staged, "geometry", "shared-library"):
        if not path.is_file():
            raise IntegrationTestFailure(f"--destdir did not stage {path}")
    staged_prefix = pc_value(staged / "lib" / "pkgconfig" / "geometry.pc", "prefix")
    if staged_prefix is None or Path(staged_prefix) != prefix:
        raise IntegrationTestFailure(
            f"the staged geometry.pc has prefix={staged_prefix!r}, expected {str(prefix)!r}"
        )

    # A consumer builds against the installed library through pkg-config.
    if sys.platform == "win32" or not shutil.which("pkg-config"):
        print("[SKIP] install consumer step skipped: needs pkg-config on a non-Windows system")
    else:
        consumer = temp_root / "consumer.cpp"
        consumer.write_text(
            "#include <iostream>\n"
            '#include "geometry.hpp"\n'
            "\n"
            "int main() {\n"
            '    std::cout << "consumer area = " << geometry::area(3, 4) << "\\n";\n'
            "    return 0;\n"
            "}\n"
        )
        environment = {
            **os.environ,
            "PKG_CONFIG_PATH": str(prefix / "lib" / "pkgconfig"),
        }
        flags = subprocess.run(
            ["pkg-config", "--cflags", "--libs", "geometry"],
            env=environment,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        if flags.returncode != 0:
            raise IntegrationTestFailure(
                f"pkg-config could not find the installed geometry:\n{flags.stderr}"
            )
        compiler = os.environ.get("CXX") or shutil.which("clang++") or "g++"
        program = temp_root / "consumer"
        run(
            [
                compiler,
                "-std=c++17",
                str(consumer),
                *shlex.split(flags.stdout),
                f"-Wl,-rpath,{prefix / 'lib'}",
                "-o",
                str(program),
            ],
            cwd=temp_root,
        )
        consumed = run([str(program)], cwd=temp_root).stdout
        if "consumer area = 12" not in consumed:
            raise IntegrationTestFailure(
                f"the consumer printed something unexpected:\n{consumed}"
            )

    print("[PASS] install")


def test_programs(project: Path, profile: str = "debug") -> list[Path]:
    """Return the built test programs of a project (empty if there are none)."""
    test_dir = project / "build" / profile / "test"
    if not test_dir.is_dir():
        return []
    return sorted(p for p in test_dir.rglob("*") if p.is_file())


def report_lines(output: str, verdict: str) -> list[str]:
    """Return the names on the `<verdict> <name> (...)` lines of a test report."""
    return sorted(
        line.split()[1]
        for line in output.splitlines()
        if line.startswith(f"{verdict} ")
    )


def expect_tests(
    project: Path,
    expected: list[str],
    *arguments: str,
) -> subprocess.CompletedProcess[str]:
    """Run `forge test` and check that exactly these programs ran and passed."""
    result = forge(project, "test", *arguments)
    passed = report_lines(result.stdout, "PASS")
    if passed != sorted(expected):
        raise IntegrationTestFailure(
            f"forge test {' '.join(arguments)}: expected {sorted(expected)} "
            f"to pass, but got {passed}:\n{result.stdout}"
        )
    if report_lines(result.stdout, "FAIL"):
        raise IntegrationTestFailure(
            f"forge test {' '.join(arguments)} reported a failure:\n{result.stdout}"
        )
    summary = f"{len(expected)} passed, 0 failed"
    if summary not in result.stdout:
        raise IntegrationTestFailure(
            f"forge test {' '.join(arguments)}: expected {summary!r}:\n{result.stdout}"
        )
    return result


def test_testing(temp_root: Path) -> None:
    """Scoped and top-level tests: selection, filters, --list and a failure."""
    print("[TEST] testing")

    source = require_project("testing")
    project = copy_project(source, temp_root)

    unit = [
        "textkit/unit/blank",
        "textkit/unit/trim",
        "textkit/unit/words",
    ]
    everything = [*unit, "api"]

    # `--list` builds nothing and names every program with its labels.
    listing = forge(project, "test", "--list").stdout
    for name in everything:
        if not any(line.split()[:1] == [name] for line in listing.splitlines()):
            raise IntegrationTestFailure(
                f"forge test --list does not list {name}:\n{listing}"
            )
    if "integration" not in listing or "lib=textkit" not in listing:
        raise IntegrationTestFailure(
            f"forge test --list does not show labels and the library:\n{listing}"
        )
    if test_programs(project):
        raise IntegrationTestFailure(
            f"forge test --list built test programs: {test_programs(project)}"
        )

    # `forge build` builds the bin and the library, and no test program.
    build(project)
    run_program(
        project,
        "testing",
        "debug",
        PROJECTS["testing"]["expected_output"],
    )
    if test_programs(project):
        raise IntegrationTestFailure(
            f"forge build built test programs: {test_programs(project)}"
        )

    # Everything passes, and the programs land in build/<profile>/test/.
    expect_tests(project, everything)
    suffix = ".exe" if sys.platform == "win32" else ""
    for name in everything:
        program = project / "build" / "debug" / "test" / f"{name}{suffix}"
        if not program.is_file():
            raise IntegrationTestFailure(f"test program was not built: {program}")

    # Selection: a library, a table, a program, a label, a path.
    expect_tests(project, unit, "textkit")
    expect_tests(project, unit, "textkit/unit")
    expect_tests(project, ["textkit/unit/trim"], "textkit/unit/trim")
    expect_tests(project, ["api"], "-l", "integration")
    expect_tests(project, unit, "-l", "unit")
    expect_tests(project, unit, "textkit", "-l", "unit")
    expect_tests(project, ["api"], "./tests/api")

    # Filters: --skip takes a label or a program name.
    expect_tests(project, unit, "--skip", "slow")
    expect_tests(
        project,
        ["textkit/unit/trim", "textkit/unit/words", "api"],
        "--skip",
        "textkit/unit/blank",
    )

    # A typo is an error, not a pass that ran nothing.
    typo = forge(project, "test", "nonexistent", check=False)
    if typo.returncode == 0 or "nonexistent" not in typo.stderr:
        raise IntegrationTestFailure(
            f"forge test nonexistent should have failed naming the word:\n{typo.stderr}"
        )

    # A failing test makes `forge test` exit 1, shows its output, and the
    # other programs still run.
    broken = project / "tests" / "unit" / "trim.cpp"
    broken.write_text(broken.read_text().replace('== "hi"', '== "hello"'))
    failed = forge(project, "test", check=False)
    if failed.returncode != 1:
        raise IntegrationTestFailure(
            f"forge test with a failing test exited {failed.returncode}, expected 1:\n"
            f"{failed.stdout}\n{failed.stderr}"
        )
    if report_lines(failed.stdout, "FAIL") != ["textkit/unit/trim"]:
        raise IntegrationTestFailure(
            f"expected only textkit/unit/trim to fail:\n{failed.stdout}"
        )
    if report_lines(failed.stdout, "PASS") != sorted(
        ["textkit/unit/blank", "textkit/unit/words", "api"]
    ):
        raise IntegrationTestFailure(
            f"the other programs did not pass:\n{failed.stdout}"
        )
    if "3 passed, 1 failed" not in failed.stdout:
        raise IntegrationTestFailure(
            f"forge test did not summarise the failure:\n{failed.stdout}"
        )
    if "check failed" not in failed.stdout + failed.stderr:
        raise IntegrationTestFailure(
            "the output of the failed program was not shown:\n"
            f"{failed.stdout}\n{failed.stderr}"
        )

    print("[PASS] testing")


def write_cutoff_project(root: Path) -> Path:
    """Write a small library and program (three C sources).

    A dedicated project rather than an example: the early-cutoff test needs a
    profile without debug info or LTO, and a comment to rewrite.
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


def test_watched_environment(temp_root: Path) -> None:
    """A changed include-path variable recompiles, and the reason names it."""
    print("[TEST] watched-environment")

    root = temp_root / "watched-environment"
    project = write_cutoff_project(root)
    expected = ["area = 12, perimeter = 14"]

    # `cl` watches INCLUDE, gcc and clang CPATH (some drivers both), and CC and
    # the toolchain files decide which one forge picks, so change both. An empty
    # directory finds no other header. INCLUDE keeps its value, which MSVC
    # needs from its developer prompt.
    empty = root / "empty-include"
    empty.mkdir()
    original = dict(os.environ)
    changed = dict(original)
    changed["CPATH"] = str(empty)
    changed["INCLUDE"] = os.pathsep.join(
        filter(None, [original.get("INCLUDE"), str(empty)])
    )

    def expect_recompile(env: dict[str, str], step: str) -> None:
        output = build(project, env=env).stdout
        compiled = progress_lines(output, "Compiling")
        reasons = sum(
            output.count(f"reason: {name} changed (was ")
            for name in ("CPATH", "INCLUDE")
        )
        if len(compiled) != 3 or reasons != 3:
            raise IntegrationTestFailure(
                f"{step}: expected 3 compiles, each because CPATH or INCLUDE changed, "
                f"got {len(compiled)} compiles and {reasons} such reasons:\n{output}"
            )
        run_program(project, "cutoff", "debug", expected)

    def expect_up_to_date(env: dict[str, str], step: str) -> None:
        output = build(project, env=env).stdout
        if "Build is up to date" not in output:
            raise IntegrationTestFailure(f"{step}: not up to date:\n{output}")

    build(project, env=original)
    run_program(project, "cutoff", "debug", expected)
    expect_up_to_date(original, "a second build")

    expect_recompile(changed, "a build with CPATH and INCLUDE changed")
    expect_up_to_date(changed, "a second build with the changed values")
    expect_recompile(original, "a build with CPATH and INCLUDE restored")

    print("[PASS] watched-environment")


def test_dependency_header(temp_root: Path) -> None:
    """An edited dependency header rebuilds the files that include it.

    A dependency's include directories are passed with `-isystem` or
    `/external:I`, so to its users its headers are system headers. Only the
    temporary copy of one is edited, never a real system header.
    """
    print("[TEST] dependency-header")

    root = temp_root / "dependency-header"
    root.mkdir()
    # `examples/dependencies` builds against `../c-library`, so copy both.
    copy_project(require_project("c-library"), root)
    project = copy_project(require_project("dependencies"), root)
    header = root / "c-library" / "include" / "math_utils.h"
    expected = PROJECTS["c-library"]["expected_output"]

    def expect_recompile(step: str) -> None:
        output = build(project).stdout
        compiled = progress_lines(output, "Compiling")
        lines = output.splitlines()
        reason = ""
        if "Compiling src/main.c" in lines:
            reason = lines[lines.index("Compiling src/main.c") + 1]
        # main.c reaches the header only through the dependency's directory.
        if len(compiled) != 2 or not reason.endswith("math_utils.h changed"):
            raise IntegrationTestFailure(
                f"{step}: expected main.c and math_utils.c to recompile because "
                f"math_utils.h changed:\n{output}"
            )
        run_program(project, "dependencies", "debug", expected)

    def expect_up_to_date(step: str) -> None:
        output = build(project).stdout
        if "Build is up to date" not in output:
            raise IntegrationTestFailure(f"{step}: not up to date:\n{output}")

    build(project)
    run_program(project, "dependencies", "debug", expected)
    expect_up_to_date("a second build")

    command = forge(project, "explain", "src/main.c").stdout
    if "-isystem" not in command and "/external:I" not in command:
        raise IntegrationTestFailure(
            f"main.c does not get the dependency's headers as system headers:\n{command}"
        )

    original = header.read_bytes()
    try:
        header.write_bytes(original + b"\n/* edited */\n")
        expect_recompile("a build after editing the header")
        expect_up_to_date("a second build after the edit")
    finally:
        header.write_bytes(original)
    expect_recompile("a build after restoring the header")
    expect_up_to_date("a second build after restoring the header")

    print("[PASS] dependency-header")


def git(directory: Path, *arguments: str) -> None:
    """Run git in a directory, without signing."""
    run(["git", "-c", "commit.gpgsign=false", *arguments], cwd=directory)


def write_git_cmake_project(root: Path) -> tuple[Path, Path]:
    """Write a project with a git CMake dependency, and the dependency's repository.

    The repository is local, so the test needs no network. Only git
    dependencies are cached, which `examples/dependencies` (a `sources` path
    dependency) is not. Returns the project and its `main.c`.
    """
    repository = root / "m-repository"
    (repository / "include").mkdir(parents=True)
    (repository / "CMakeLists.txt").write_text(
        "cmake_minimum_required(VERSION 3.10)\n"
        "project(m C)\n"
        "add_library(m STATIC m.c)\n"
        "target_include_directories(m PUBLIC include)\n"
    )
    (repository / "m.c").write_text(
        "#include <m.h>\nint m_value(void) { return 7; }\n"
    )
    (repository / "include" / "m.h").write_text("int m_value(void);\n")
    git(repository, "init", "-b", "master", ".")
    git(repository, "config", "user.email", "forge@example.com")
    git(repository, "config", "user.name", "Forge Test")
    git(repository, "add", ".")
    git(repository, "commit", "-m", "m")

    project = root / "cached-deps"
    project.mkdir()
    (project / "project.toml").write_text(
        '[workspace]\n'
        'name    = "cached-deps"\n'
        'version = "0.1.0"\n'
        'c       = "17"\n'
        '\n'
        '[dependency.m]\n'
        f'git    = "{repository.as_posix()}"\n'
        'rev    = "master"\n'
        'kind   = "cmake"\n'
        'expose = { target = "m" }\n'
        '\n'
        '[bin.cached-deps]\n'
        'sources = ["main.c"]\n'
        'deps    = ["m"]\n'
    )
    main_c = project / "main.c"
    main_c.write_text(
        "#include <stdio.h>\n"
        "#include <m.h>\n"
        "\n"
        "int main(void)\n"
        "{\n"
        '    printf("m = %d\\n", m_value());\n'
        "    return 0;\n"
        "}\n"
    )
    return project, main_c


def run_directories(logs: Path) -> list[str]:
    """Return the names of the run directories in a `logs/` directory, sorted."""
    if not logs.is_dir():
        return []
    return sorted(p.name for p in logs.iterdir() if p.is_dir())


def timing_rows(run_dir: Path) -> list[list[str]]:
    """Return the rows of a run's timings.tsv; the header line is checked."""
    lines = (run_dir / "timings.tsv").read_text().splitlines()
    if not lines or lines[0] != "start_ms\tduration_ms\tkind\tname\tresult":
        raise IntegrationTestFailure(
            f"unexpected header in {run_dir / 'timings.tsv'}: {lines[:1]}"
        )
    return [line.split("\t") for line in lines[1:]]


def expect_dependency_row(run_dir: Path, result: str) -> None:
    """Check that the run's cmake-build row for `m` has this result."""
    rows = [row for row in timing_rows(run_dir) if row[2:4] == ["cmake-build", "m"]]
    if len(rows) != 1 or rows[0][4] != result:
        raise IntegrationTestFailure(
            f"expected one cmake-build row for m with result {result!r} in "
            f"{run_dir / 'timings.tsv'}, got {rows}"
        )


def test_dependency_cache_and_logs(temp_root: Path) -> None:
    """A git CMake dependency is built once, and every build writes its logs."""
    print("[TEST] dependency-cache-and-logs")

    if not shutil.which("cmake") or not shutil.which("git"):
        print("[SKIP] dependency-cache-and-logs needs cmake and git on PATH")
        return

    root = temp_root / "dependency-cache"
    root.mkdir()
    project, main_c = write_git_cmake_project(root)
    logs = project / "build" / "debug" / "logs"
    expected = ["m = 7"]
    seen: set[str] = set()

    def new_run() -> Path:
        """The one run directory that appeared since the last call."""
        names = set(run_directories(logs))
        added = names - seen
        seen.update(names)
        if len(added) != 1:
            raise IntegrationTestFailure(
                f"expected one new run directory in {logs}, got {sorted(added)}"
            )
        return logs / added.pop()

    # The first build builds the dependency and logs every step.
    build(project)
    run_program(project, "cached-deps", "debug", expected)
    first = new_run()
    if len(seen) != 1:
        raise IntegrationTestFailure(f"expected one run directory, got {sorted(seen)}")
    text = (first / "build.log").read_text()
    for line in ("== cmake configure m", "== cmake build m", "== done ("):
        if line not in text:
            raise IntegrationTestFailure(f"{first / 'build.log'} has no {line!r}:\n{text}")
    expect_dependency_row(first, "ok")
    for name in ("m-configure.log", "m-build.log"):
        if not (first / "deps" / name).is_file():
            raise IntegrationTestFailure(f"missing dependency log {first / 'deps' / name}")

    # The second build reuses the dependency's build.
    second_output = build(project).stdout
    if "Using cached m (" not in second_output:
        raise IntegrationTestFailure(
            f"the second build did not reuse the dependency:\n{second_output}"
        )
    second = new_run()
    expect_dependency_row(second, "cached")
    if "== cmake build m (cached)" not in (second / "build.log").read_text():
        raise IntegrationTestFailure(
            f"{second / 'build.log'} does not say the build was cached"
        )
    run_program(project, "cached-deps", "debug", expected)

    # --refresh-deps builds it again.
    refreshed = forge(project, "build", "-v", "--refresh-deps").stdout
    if "Building m: --refresh-deps given" not in refreshed:
        raise IntegrationTestFailure(
            f"--refresh-deps did not build the dependency again:\n{refreshed}"
        )
    expect_dependency_row(new_run(), "ok")

    # Only the last 5 runs are kept, and they are the newest.
    for _ in range(4):
        build(project)
        new_run()
    kept = run_directories(logs)
    if len(seen) < 7 or kept != sorted(seen)[-5:]:
        raise IntegrationTestFailure(
            f"expected the 5 newest of {len(seen)} runs to be kept, got {kept} "
            f"of {sorted(seen)}"
        )

    # A failed build ends with a pointer to the full output.
    good_source = main_c.read_text()
    try:
        main_c.write_text(good_source + "\nthis is not C;\n")
        failed = forge(project, "build", check=False)
    finally:
        main_c.write_text(good_source)
    if failed.returncode == 0:
        raise IntegrationTestFailure("a build of broken source succeeded")
    last = failed.stderr.rstrip().splitlines()[-1] if failed.stderr.strip() else ""
    prefix = "note: full output in "
    if not last.startswith(prefix):
        raise IntegrationTestFailure(
            f"the last line of a failed build is not a note:\n{failed.stderr}"
        )
    failed_run = new_run()
    note_path = Path(last[len(prefix):])
    if not note_path.is_absolute():
        note_path = project / note_path
    if not note_path.is_file() or not note_path.samefile(failed_run / "build.log"):
        raise IntegrationTestFailure(
            f"the note names {note_path}, expected {failed_run / 'build.log'}"
        )

    # The repaired source builds and runs again.
    build(project)
    run_program(project, "cached-deps", "debug", expected)

    print("[PASS] dependency-cache-and-logs")


def write_slow_compiler(script: Path, compiler: str, state: Path) -> None:
    """Write a `compiler` wrapper whose compiles, after the first, do not end.

    Such a compile leaves `waiting-<source name>` in `state` and sleeps until
    it is interrupted. With `FORGE_EXAMPLES_NO_DELAY` set every compile goes
    straight to the compiler; forge does not watch that variable, so setting it
    rebuilds nothing.

    The first compile is the one that creates `state/first`; the shell does
    that in one step, which `mkdir` does not on every system.
    """
    state_dir = shlex.quote(str(state))
    script.write_text(
        "#!/bin/sh\n"
        'if [ -z "$FORGE_EXAMPLES_NO_DELAY" ]; then\n'
        "    previous=\n"
        '    for argument in "$@"; do\n'
        '        if [ "$previous" = -c ]; then\n'
        f"            if ! (set -C; : > {state_dir}/first) 2>/dev/null; then\n"
        f'                : > {state_dir}/"waiting-${{argument##*/}}"\n'
        "                exec sleep 120\n"
        "            fi\n"
        "        fi\n"
        '        previous="$argument"\n'
        "    done\n"
        "fi\n"
        f'exec {shlex.quote(compiler)} "$@"\n'
    )
    script.chmod(0o755)


def interrupted_build(
    project: Path, env: dict[str, str], state: Path
) -> tuple[int, str, str]:
    """Build two at a time, press Ctrl-C once two compiles are waiting.

    Returns forge's exit code, stdout and stderr. The interrupt is a `SIGINT`
    to the process group forge and its compilers are in, as from a terminal.
    """
    process = subprocess.Popen(
        [str(FORGE), "build", "-j", "2", "--manifest", str(project / "project.toml")],
        cwd=project,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
        # Were this script started with SIGINT ignored, forge would keep it so.
        preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL),
    )
    try:
        give_up = time.monotonic() + 60
        while len(list(state.glob("waiting-*"))) < 2:
            ended = process.poll() is not None
            if ended or time.monotonic() > give_up:
                if not ended:
                    os.killpg(process.pid, signal.SIGKILL)
                stdout, stderr = process.communicate()
                raise IntegrationTestFailure(
                    "the build ended or stalled before two compiles were waiting:\n"
                    f"stdout:\n{stdout}\nstderr:\n{stderr}"
                )
            time.sleep(0.01)
        os.killpg(process.pid, signal.SIGINT)
        stdout, stderr = process.communicate(timeout=60)
    except subprocess.TimeoutExpired as error:
        raise IntegrationTestFailure("forge did not stop on SIGINT") from error
    finally:
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
    return process.returncode, stdout, stderr


def test_interrupt(temp_root: Path) -> None:
    """An interrupted build exits 130, and the next one does only the rest."""
    print("[TEST] interrupt")

    if sys.platform == "win32":
        print("[SKIP] interrupt: it sends SIGINT to a process group, on Linux and macOS only")
        return

    root = temp_root / "interrupt"
    root.mkdir()
    # Three compiles: one gets through, and two keep both jobs busy.
    project = copy_project(require_project("shared-library"), root)
    state = root / "state"
    state.mkdir()
    compiler = os.environ.get("CXX") or shutil.which("clang++") or "g++"
    wrapper = root / "slow-cxx"
    write_slow_compiler(wrapper, shutil.which(compiler) or compiler, state)

    # The same compiler for every build here, so that the commands are the same.
    env = {**os.environ, "CXX": str(wrapper)}
    env.pop("FORGE_EXAMPLES_NO_DELAY", None)
    code, stdout, stderr = interrupted_build(project, env, state)
    if code != 130 or "Build interrupted: kept 1 finished task(s)" not in stderr:
        raise IntegrationTestFailure(
            "expected exit code 130 and one kept task from the interrupted build, "
            f"got {code}:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
    unfinished = sorted(p.name[len("waiting-") :] for p in state.glob("waiting-*"))

    env["FORGE_EXAMPLES_NO_DELAY"] = "1"
    output = build(project, env=env).stdout
    compiled = sorted(
        line.rsplit("/", 1)[-1] for line in progress_lines(output, "Compiling")
    )
    if compiled != unfinished:
        raise IntegrationTestFailure(
            f"expected the next build to compile only {unfinished}, "
            f"got {compiled}:\n{output}"
        )
    run_program(
        project,
        "shared-library",
        "debug",
        PROJECTS["shared-library"]["expected_output"],
    )
    again = build(project, env=env).stdout
    if "Build is up to date" not in again:
        raise IntegrationTestFailure(f"the build after that was not up to date:\n{again}")

    print("[PASS] interrupt")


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
            test_install(temp_root)
            test_testing(temp_root)
            test_early_cutoff(temp_root)
            test_watched_environment(temp_root)
            test_dependency_header(temp_root)
            test_dependency_cache_and_logs(temp_root)
            test_interrupt(temp_root)

    except (IntegrationTestFailure, OSError) as error:
        print(f"\n[FAIL] {error}", file=sys.stderr)
        return 1

    print("\nAll example integration tests passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
