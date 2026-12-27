# Forge for VS Code

Editor support for [forge](https://github.com/bantunesfranco/forge-build), an incremental C/C++ build system.

So far it highlights the manifest, `project.toml`: tables, keys, strings, numbers, visibility words (`public`, `private`), condition names such as `windows` or `gcc_like`, and `${...}` lookups, with comment toggling and bracket matching. It does not check the manifest, so it never underlines anything: run `forge build` for errors. It needs no forge installation and also works in untrusted workspaces.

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

On Linux without a display, run `xvfb-run -a pnpm run test:vscode`.

To try a change by hand, run `pnpm run build`, then `code --extensionDevelopmentPath="$PWD" ../../examples/testing`.

The grammar is `syntaxes/forge-manifest.tmLanguage.json`. Its tests compare the scopes of the example projects and of `test/grammar/cases/` with `test/grammar/snapshots/`. After a change that alters them on purpose, run `test:unit` with `UPDATE_SNAPSHOTS=1` set and read the diff.

## License

[MIT](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-MIT) or [Apache-2.0](https://github.com/bantunesfranco/forge-build/blob/main/LICENSE-APACHE), at your option.
