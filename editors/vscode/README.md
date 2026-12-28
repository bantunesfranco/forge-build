# Forge for VS Code

Editor support for [forge](https://github.com/bantunesfranco/forge-build), an incremental C/C++ build system.

It:

- highlights the manifest, `project.toml`: tables, keys, strings, numbers, visibility words (`public`, `private`), condition names such as `windows` or `gcc_like`, and `${...}` lookups, with comment toggling and bracket matching;
- shows forge's errors and warnings in the manifest and in the Problems panel, when it is opened, saved or changed on disk. It underlines the whole line.
- completes and explains `project.toml`, goes to what a name declares, and shows its mistakes while you type (see [Completion and errors in project.toml](#completion-and-errors-in-projecttoml));
- has a **Forge** view in the activity bar with the profile, target, libraries, programs and options of the project;
- builds and runs the project, with what the compiler says in the Problems panel;
- shows the project's tests in the **Testing** view and runs them;
- says why a C or C++ file is rebuilt, sets up code completion and cleans.

It needs a forge newer than 0.4.0 (see [Forge](#forge)). Nothing is published yet: [build and install it](#install) from this folder.

## Commands

All are in the command palette, under **Forge**, when they can work.

| Command | What it does |
| --- | --- |
| **Build** | Builds the chosen target in the chosen profile. |
| **Run** | Builds a program and runs it. |
| **Clean** | Removes the build of the current project's profile (`forge clean`). |
| **Why Does This Rebuild?** | Shows `forge explain` for a C or C++ source. |
| **Update Code Completion** | Writes `compile_commands.json` without building (`forge compdb`). |
| **Refresh** | Reads the projects again. |
| **Restart Language Server** | Starts `forge-lsp` anew, when something is wrong with it. |
| **Select Profile**, **Select Target**, **Select Project** | Choose what the rest works on. |
| **Select Visual Studio** | Windows only: which install builds use. |

## Settings

| Setting | Default | What it is |
| --- | --- | --- |
| `forge.path` | `forge` | The forge to run: a name on the PATH, or an absolute path (on Windows an `.exe`). |
| `forge.lspPath` | empty | The [language server](#completion-and-errors-in-projecttoml): a name on the PATH, or an absolute path (on Windows an `.exe`). Empty: the `forge-lsp` next to forge, else the one on the PATH. |
| `forge.visualStudioPath` | empty | Windows only: the installation folder of a [Visual Studio](#visual-studio). |

All are user or machine settings. A workspace cannot set them, as they say what is run.

## Completion and errors in project.toml

These come from `forge-lsp`, a language server that is installed along with forge. In an open `project.toml`, it:

- completes table headers, keys and their suffixes, fixed values and the names that the manifest declares;
- explains a key, value, condition or name when you hover over it;
- goes from a name to the table that declares it (**Go to Definition**);
- underlines every mistake while you type, in the words forge uses.

It only reads the text of the file: whether files exist or a dependency can be fetched is for forge to say, when you save.

forge and `forge-lsp` find many of the same mistakes, and each shows once:

- While the server has the manifest, its errors are the ones shown, and forge's of the same line and words are left out.
- forge reads the file, not the editor: once the text differs from what it read, its errors and warnings are hidden until you save and it has read the file again.
- forge's warnings, and errors that only it can find (such as `sources` that match nothing), show beside the server's.
- Without the server, forge's show as they are, also while you type.

The extension starts it when you first open a manifest in a trusted workspace. It takes the one `forge.lspPath` names, else the one next to forge (where a link leads), else the one on the PATH, and says so once if there is none. An update is picked up by itself, with no need to reload the window. On Windows a copy runs, kept in the extension's own storage, so that forge can be updated while VS Code is open. A server that ends is started again, up to 4 times in 3 minutes; what it says goes to the **Forge** output channel. If its version is not forge's, you are warned once.

## Sidebar

```text
Profile  debug
Target  all
▾ Libraries  2
    vec  static                  🔨
    geometry  shared             🔨
▾ Programs  1
    shapes                     ▶ 🔨
▾ Options  2
    lib_kind  static · default    ✎
  ☑ use_simd  changed
```

Each row but a group and a `bool` option also has an icon of its own. The greyed text after a name says what is chosen, what kind of library it is, how many rows a group has, or what an option is set to.

- **Profile** and **Target** open a picker when clicked, as do the profile and target in the status bar, next to its **Build** button. The target is `all` or one library or program, and is what **Build** builds. Both are remembered for each project of the workspace. The profile is the extension's own: forge in a terminal does not see it. A chosen profile that the manifest no longer declares goes back to `debug`.
- A click on the name of a library, program or option opens the manifest where it is declared. An empty group is hidden. Libraries are marked `static`, `shared` or `header-only`. Dependencies are not listed.
- An option says whether it has the manifest's `default` or was `changed`, or that the manifest has `no default` for this platform. A `bool` option is a checkbox: click it, or reach it with Tab and press Space. The pencil changes the others: a picker for `enum`, an input box for `string` and `int`. Forge saves the value in `build/options.toml`, as `--opt` does, so the terminal uses it too. If forge refuses it, its message is shown and nothing changes. The option's tooltip has its `doc`, its type and where the value comes from.
- With several `project.toml` files in the workspace, a **Project** row on top picks the one shown.
- While the manifest is broken, a warning row shows forge's error (click it to go there), over what was read last.
- The **⟳** button reads the projects again. Saving a manifest, and adding or removing a C or C++ file, does so by itself.

## Build and run

- **Build** builds the chosen target in the chosen profile. It is in the status bar and the command palette, and is a VS Code build task, so **Run Build Task** (Ctrl+Shift+B) finds it. The tools button on a library or program (🔨 above) builds that one. A header-only library has none, as there is nothing to build.
- A build writes its command line, forge's output and how it ended into the **Forge Build** channel of the **Output** tab, which it shows and clears first, without taking the focus. While another project still builds, nothing is cleared, and from then on each line begins with the name of its project. The tab draws no colours, so escape codes are left out.
- While it builds, a notification names the project (and what is built of it). Its **Cancel** stops the build; what is finished is kept.
- **Build** from the sidebar, the status bar or the command palette starts no task and no terminal. **Run Build Task** and your own build tasks do run a task: it writes to the same channel, ends with forge's exit code and keeps its terminal hidden, which closes with it. **Terminate Task** stops the build too.
- Errors and warnings of gcc, clang and MSVC go to the Problems panel, with their notes, and the next build of the project replaces them. Linker errors name no line of a file, so they show in the Output tab only.
- **▶** builds a program and, if that succeeds, runs it with `forge run` in a terminal of its own, where it can be typed into and Ctrl+C reaches it. **Forge: Run** runs the chosen target if that is a program, else the only program, else it asks. A build that fails or is cancelled runs nothing.
- Changed files are saved first. If one cannot be saved, nothing is built.
- A project has one forge operation at a time (build, test run, explanation, completion update or clean): asking for another asks whether to stop the first. A running program does not count.
- **▶** or **Forge: Run** for a program that still runs from an earlier Run asks whether to stop it, and builds once it has ended (also if that Run started it while this one waited for the project). A program that ignores the request (on Linux and macOS, `SIGHUP`) is killed after 10 seconds. **Build** does not ask, but on Windows a running `.exe` cannot be linked again; the linker then says `cannot open ... for writing`.
- **Forge: Clean** removes `build/<profile>`, build logs included, without asking: forge can make the rest again. Saved options and `build/compile_commands.json` stay. On Windows a running program blocks it; forge then says `Access is denied`, and part of the folder may be left.

A task of your own in `.vscode/tasks.json` can name what to build:

```json
{ "type": "forge", "manifest": "app/project.toml", "target": "app", "label": "build app" }
```

Without `manifest` it builds the current project, without `target` the chosen one.

## Tests

The **Testing** view has the tests of the project that the sidebar shows: library, then test table, then program. A top-level table is at the top, and a table without `programs` is a single item. A click on a program opens its source file (on a failed one, it shows what failed). **Go to Test** on a table or library opens the manifest where it is declared. The `labels` of a table are tags: type `@forge:slow` in the filter to see what is labelled `slow`.

**Run**, the only profile, has one `forge test` build and run what is asked for, in the chosen profile. There is no debugging or coverage.

- Each program passes or fails as it finishes, with its duration. A failure has the reason (`exit 1`, `timed out after 30s`) and what the program printed. A program is one test: the cases inside it are not listed.
- What the build and the programs print is in the **Test Results** view.
- If the build fails, the tests are marked errored, and the compiler's errors go to the Problems panel. They are marked errored too, with why, if forge cannot run them for another reason.
- Stopping the run stops forge. Programs that had not finished get no result.
- In rare cases forge runs more than was selected, and those results show too: a label can have the name of a program or table, and a selection of very many single programs does not fit on a Windows command line.

## Why does this rebuild?

**Why Does This Rebuild?** is in the menu of a `.c`, `.cc`, `.cpp` or `.cxx` file, in the editor and in the Explorer, and in the command palette for the file in the editor. A read-only tab shows what `forge explain <file>` says; asking again refreshes it.

It asks the project whose folder contains the file (the innermost one), else the current one, in that project's profile. Changed files are saved first. Forge may fetch dependencies for it, so it takes the project's turn like a build. If forge cannot explain, for example a file that no target compiles, a notification says why. Headers have no explanation.

## Code completion

C/C++ extensions learn how a file is compiled from `build/compile_commands.json`, which every build writes. When a project without it becomes current, a notification offers to run `forge compdb`, once per project and session; **Don't Ask Again** holds for the whole workspace. A CMake dependency that was never built contributes only the include directories that the manifest names, until you build once.

- **clangd** finds the file by itself.
- For **cpptools** (the C/C++ extension), once the file is made this way, a second notification offers to set `C_Cpp.default.compileCommands` in the workspace settings. It is set only if you click, and never over a value that is there. A project that already had the file is not asked about: set it yourself, to `${workspaceFolder}/build/compile_commands.json`.

**Forge: Update Code Completion** writes the file at any time, for example after adding a source without building.

## Visual Studio

On Windows `cl` is on the PATH only in a Developer Command Prompt. If the project is built with MSVC or clang-cl and `cl` is not on the PATH, the extension runs the `vcvarsall.bat` of a Visual Studio with the C++ tools, Build Tools included, and gives that environment to the forge it starts for builds, runs, tests, explanations and completion updates. VS Code and its other terminals do not see it.

With one install there is nothing to do. With several it asks once, and saves the choice in the user setting `forge.visualStudioPath`; **Forge: Select Visual Studio** asks again. That setting is an installation folder, such as `C:\Program Files\Microsoft Visual Studio\2022\Community`, and can also name one that is not found by itself. A workspace cannot set it, as a script in that folder is run. A folder with `&`, `^` or `%` in its name is refused: Microsoft's own scripts do not work there. The environment is loaded once, until the setting changes or the window reloads; what the script prints is in the **Forge** output channel.

## Forge

Everything but highlighting needs a forge newer than 0.4.0 (one that has `forge metadata`), installed on the same machine (in a remote window, on the remote one). Until it is released, build it from this repository. The extension looks for `forge` on the PATH. To run another, set `forge.path` in the user or machine settings to an absolute path, or to another name on the PATH; on Windows it must be an `.exe`. A workspace cannot set it, and a forge in the project folder is not looked for, unless your PATH has that folder. VS Code can apply your user settings to a remote window too (WSL, SSH, a container), where a path of your own system means nothing: set `forge.path` in that window's Remote settings, which win over the user ones (`forge` finds the one on the PATH).

If forge is missing, too old or fails, it underlines nothing. The sidebar says so, with links to the releases page and to `forge.path`, and the **Forge** output channel says what was run and why it failed.

It asks forge about the project the sidebar shows (at first, the first `project.toml` of the workspace by path), and about each one you open or save. `build/` and `node_modules/` are not searched. In an untrusted workspace it never starts forge, so only highlighting works there.

## Limits

- In `project.toml`, paths and globs are not completed, and there is no formatting, renaming or outline.
- No debugging, coverage, cross builds (`--target`), `--toolchain`, and no `forge install`, `update` or `init`.
- The chosen profile and target are the extension's own.
- Cancelling an explanation or a completion update ends forge at once; a `git` that it started to fetch a dependency can go on for a moment.

## Install

The extension is not on the Marketplace. Build the `.vsix` as below, or download it from the `forge-vscode-vsix` artifact of a [CI run on `main`](https://github.com/bantunesfranco/forge-build/actions/workflows/ci.yml?query=branch%3Amain). The `-unreviewed` ones are of pull requests: they are for tests. Then run **Extensions: Install from VSIX...** in VS Code, or:

```text
code --install-extension forge-build-0.1.0.vsix
```

It needs VS Code 1.100 or newer.

## Julia's Project.toml

VS Code matches file names without regard to case, so Julia's `Project.toml` is highlighted as a forge manifest too. Nothing else is done with it: `forge-lsp` is given files named exactly `project.toml`. To undo that in a Julia project, add this to its `.vscode/settings.json`:

```json
{
  "files.associations": { "Project.toml": "toml" }
}
```

Use `"plaintext"` if no TOML extension is installed. Keep it out of your user settings: the setting ignores case as well, so there it would turn off the highlighting of every `project.toml`.

## Development

You need Node.js 24.5 or newer and pnpm, the version that `packageManager` in `package.json` names. Run these in `editors/vscode`:

```text
pnpm install
pnpm run check         # type-check
pnpm run lint
pnpm run test:unit     # tests that do not need VS Code
pnpm run test:vscode   # tests inside VS Code, which is downloaded into .vscode-test/
pnpm run package       # writes forge-build-<version>.vsix
```

The two kinds of test build into folders of their own under `out/`, so they can run at the same time.

Both kinds of test run a real forge: the one `FORGE_BIN` names, else `../../target/debug/forge`, and the `forge-lsp` beside it, so run `cargo build --locked` in the repository root first. Some of them compile with the system's compiler. On Windows that needs `cl` on the PATH or a Visual Studio with the C++ tools; without either, those tests are skipped and say so.

On Linux without a display, run `xvfb-run -a pnpm run test:vscode`.

`THIRD-PARTY-NOTICES.txt` has the licences of the libraries that are built into `dist/extension.js`. After adding or updating one, run `pnpm run notices`; `build` and `package` fail while the file does not match.

To try a change by hand, run `pnpm run build`, then `code --extensionDevelopmentPath="$PWD" ../../examples/testing`.

The grammar is `syntaxes/forge-manifest.tmLanguage.json`. Its tests compare the scopes of the example projects and of `test/grammar/cases/` with `test/grammar/snapshots/`. After a change that alters them on purpose, run `test:unit` with `UPDATE_SNAPSHOTS=1` set and read the diff.

## License

[MIT](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-MIT) or [Apache-2.0](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-APACHE), at your option.
