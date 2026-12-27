# Forge for VS Code

Editor support for [forge](https://github.com/bantunesfranco/forge-build), an incremental C/C++ build system.

So far it:

- highlights the manifest, `project.toml`: tables, keys, strings, numbers, visibility words (`public`, `private`), condition names such as `windows` or `gcc_like`, and `${...}` lookups, with comment toggling and bracket matching;
- shows forge's errors and warnings in the manifest and in the Problems panel, when it is opened, saved or changed on disk. Forge stops at the first error, so one shows at a time. It underlines the whole line.
- has a **Forge** view in the activity bar with the profile, target, libraries, programs and options of the project.

There are no build or run commands and no test view yet.

## Sidebar

```text
Profile: debug
Target: all
▾ Libraries
    textkit
▾ Programs
    testing
▾ Options
    lib_kind = static        ✎
```

- **Profile** and **Target** open a picker when clicked, as do the two entries for them in the status bar. The target is `all` or one library or program; nothing builds it yet. Both are remembered for each project of the workspace. The profile is the extension's own: forge in a terminal does not see it. A chosen profile that the manifest no longer declares goes back to `debug`.
- A click on a library, program or option opens the manifest where it is declared. An empty group is hidden. Header-only and shared libraries are marked. Dependencies are not listed.
- The pencil on an option changes its value: a picker for `bool` and `enum`, an input box for `string` and `int`. Forge saves it in `build/options.toml`, as `--opt` does, so the terminal uses it too. If forge refuses the value, its message is shown and nothing changes. The option's tooltip has its `doc`, its type and where the value comes from.
- With several `project.toml` files in the workspace, a **Project** row on top picks the one shown.
- While the manifest is broken, a warning row shows forge's error (click it to go there), over what was read last.
- The **⟳** button reads the projects again. Saving a manifest, and adding or removing a C or C++ file, does so by itself.

The commands are **Forge: Refresh**, **Select Profile**, **Select Target** and **Select Project**.

## Forge

The errors and the sidebar need a forge that has `forge metadata`, 0.5.0 or newer, installed on the same machine (in a remote window, on the remote one). Highlighting needs none. The extension looks for `forge` on the PATH. To run another, set `forge.path` in the user or machine settings to an absolute path, or to another name on the PATH; on Windows it must be an `.exe`. A workspace cannot set it, and a forge inside the project folder is never picked up.

If forge is missing, too old or fails, nothing is underlined. The sidebar says so, with links to the releases page and to `forge.path`, and the **Forge** output channel says what was run and why it failed.

It asks forge about the project the sidebar shows (at first, the first `project.toml` of the workspace by path), and about each one you open or save. `build/` and `node_modules/` are not searched. In an untrusted workspace it never starts forge, so only highlighting works there.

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

Both kinds of test run a real forge: the one `FORGE_BIN` names, else `../../target/debug/forge`, so run `cargo build --locked` in the repository root first.

On Linux without a display, run `xvfb-run -a pnpm run test:vscode`.

To try a change by hand, run `pnpm run build`, then `code --extensionDevelopmentPath="$PWD" ../../examples/testing`.

The grammar is `syntaxes/forge-manifest.tmLanguage.json`. Its tests compare the scopes of the example projects and of `test/grammar/cases/` with `test/grammar/snapshots/`. After a change that alters them on purpose, run `test:unit` with `UPDATE_SNAPSHOTS=1` set and read the diff.

## License

[MIT](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-MIT) or [Apache-2.0](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-APACHE), at your option.
