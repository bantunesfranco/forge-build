# Forge for VS Code

Editor support for [forge](https://github.com/bantunesfranco/forge-build), an incremental C/C++ build system.

So far it:

- highlights the manifest, `project.toml`: tables, keys, strings, numbers, visibility words (`public`, `private`), condition names such as `windows` or `gcc_like`, and `${...}` lookups, with comment toggling and bracket matching;
- shows forge's errors and warnings in the manifest and in the Problems panel, when it is opened, saved or changed on disk. Forge stops at the first error, so one shows at a time. It underlines the whole line.
- has a **Forge** view in the activity bar with the profile, target, libraries, programs and options of the project;
- builds and runs the project, with what the compiler says in the Problems panel;
- shows the project's tests in the **Testing** view and runs them.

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

The commands are **Forge: Build**, **Run**, **Refresh**, **Select Profile**, **Select Target**, **Select Project** and, on Windows, **Select Visual Studio**.

## Build and run

- **Build** builds the chosen target in the chosen profile. It is in the status bar and the command palette, and is a VS Code build task, so **Run Build Task** (Ctrl+Shift+B) finds it. The tools button on a library or program (🔨 above) builds that one. A header-only library has none, as there is nothing to build.
- Forge's output shows in a terminal panel. Ctrl+C in it, **Terminate Task** or closing it stops the build; what is finished is kept.
- Errors and warnings of gcc, clang and MSVC go to the Problems panel, with their notes, and the next build of the project replaces them. Linker errors name no line of a file, so they show in the terminal only.
- **▶** builds a program and, if that succeeds, runs it with `forge run` in a terminal of its own, where it can be typed into and Ctrl+C reaches it. **Forge: Run** runs the chosen target if that is a program, else the only program, else it asks.
- Changed files are saved first. If one cannot be saved, nothing is built.
- A project has one build at a time: asking for another asks whether to stop the first. A running program does not count.
- **▶** or **Forge: Run** for a program that still runs from an earlier Run asks whether to stop it, and builds once it has ended. **Build** does not ask, but on Windows a running `.exe` cannot be linked again; the linker then says `cannot open ... for writing`.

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
- A project has one build or test run at a time: asking for another asks whether to stop the first.
- In rare cases forge runs more than was selected, and those results show too: a label can have the name of a program or table, and a selection of very many single programs does not fit on a Windows command line.

## Visual Studio

On Windows `cl` is on the PATH only in a Developer Command Prompt. If the project is built with MSVC or clang-cl and `cl` is not on the PATH, the extension runs the `vcvarsall.bat` of a Visual Studio with the C++ tools, Build Tools included, and gives that environment to the forge it starts for builds, runs and tests. VS Code and its other terminals do not see it.

With one install there is nothing to do. With several it asks once, and saves the choice in the user setting `forge.visualStudioPath`; **Forge: Select Visual Studio** asks again. That setting is an installation folder, such as `C:\Program Files\Microsoft Visual Studio\2022\Community`, and can also name one that is not found by itself. A workspace cannot set it, as a script in that folder is run. A folder with `&`, `^` or `%` in its name is refused: Microsoft's own scripts do not work there. The environment is loaded once, until the setting changes or the window reloads; what the script prints is in the **Forge** output channel.

## Forge

The errors, the sidebar, the builds and the tests need a forge that has `forge metadata`, 0.5.0 or newer, installed on the same machine (in a remote window, on the remote one). Highlighting needs none. The extension looks for `forge` on the PATH. To run another, set `forge.path` in the user or machine settings to an absolute path, or to another name on the PATH; on Windows it must be an `.exe`. A workspace cannot set it, and a forge inside the project folder is never picked up.

If forge is missing, too old or fails, nothing is underlined. The sidebar says so, with links to the releases page and to `forge.path`, and the **Forge** output channel says what was run and why it failed.

It asks forge about the project the sidebar shows (at first, the first `project.toml` of the workspace by path), and about each one you open or save. `build/` and `node_modules/` are not searched. In an untrusted workspace it never starts forge, so only highlighting works there: nothing is built, run or tested.

## Install

The extension is not on the Marketplace. Build the `.vsix` as below, or download it from the `forge-vscode-vsix` artifact of a [CI run](https://github.com/bantunesfranco/forge-build/actions/workflows/ci.yml). Then run **Extensions: Install from VSIX...** in VS Code, or:

```text
code --install-extension forge-build-0.1.0.vsix
```

It needs VS Code 1.100 or newer.

## Julia's Project.toml

VS Code matches file names without regard to case, so Julia's `Project.toml` is highlighted as a forge manifest too. To undo that in a Julia project, add this to its `.vscode/settings.json`:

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

Both kinds of test run a real forge: the one `FORGE_BIN` names, else `../../target/debug/forge`, so run `cargo build --locked` in the repository root first. Some of them compile with the system's compiler. On Windows that needs `cl` on the PATH or a Visual Studio with the C++ tools; without either, those tests are skipped and say so.

On Linux without a display, run `xvfb-run -a pnpm run test:vscode`.

To try a change by hand, run `pnpm run build`, then `code --extensionDevelopmentPath="$PWD" ../../examples/testing`.

The grammar is `syntaxes/forge-manifest.tmLanguage.json`. Its tests compare the scopes of the example projects and of `test/grammar/cases/` with `test/grammar/snapshots/`. After a change that alters them on purpose, run `test:unit` with `UPDATE_SNAPSHOTS=1` set and read the diff.

## License

[MIT](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-MIT) or [Apache-2.0](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-APACHE), at your option.
