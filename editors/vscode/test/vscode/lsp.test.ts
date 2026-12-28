import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { setTimeout } from 'node:timers/promises';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';
import { activate, eventually, until, workspaceFile } from './support';

/** Longer than a change of the settings has to stay. */
const SETTLED_MS = 1_500;
/** Long enough for the server and forge to have answered. */
const QUIET_MS = 1_500;

const GOOD = `[workspace]
name = "once"
version = "0.1.0"
c = "17"

[bin.tool]
sources = ["main.c"]
`;
/** With one mistake, on its second line, which forge and the server both find. */
const BAD = GOOD.replace('"once"', '1');
const MISTAKE = 'workspace: `name` must be a string';

const exe = (name: string) => (process.platform === 'win32' ? `${name}.exe` : name);

describe('the language server', () => {
  let api: Api;
  let ui: Api['ui'];
  let dir: string;
  let document: vscode.TextDocument;
  /** The settings that the other tests run with. */
  let others: { path?: string; lspPath?: string };

  const manifest = () => workspaceFile('to run (here)', 'project.toml');
  const config = () => vscode.workspace.getConfiguration('forge');
  const forge = () => others.path as string;
  const installed = () => path.join(path.dirname(forge()), exe('forge-lsp'));

  async function set(key: 'path' | 'lspPath', value: string | undefined): Promise<void> {
    if (config().inspect<string>(key)?.globalValue !== value) {
      await config().update(key, value, vscode.ConfigurationTarget.Global);
      // The server is restarted a moment after a change.
      await setTimeout(SETTLED_MS);
    }
  }
  const restart = () => vscode.commands.executeCommand('forge.restartLanguageServer');
  const running = () => api.languageServer.running;

  /** A copy of the program `from`, in a folder `name` of its own. */
  function program(name: string, from: string): string {
    const file = path.join(dir, name, exe(path.parse(from).name));
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.copyFileSync(from, file);
    fs.chmodSync(file, 0o755);
    return file;
  }

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'forge-lsp-')));
    others = {
      path: config().inspect<string>('path')?.globalValue,
      lspPath: config().inspect<string>('lspPath')?.globalValue,
    };
    assert.ok(fs.existsSync(installed()), `no ${installed()}: run cargo build`);
    document = await vscode.workspace.openTextDocument(manifest());
    await vscode.window.showTextDocument(document);
  });

  afterEach(() => Object.assign(api.ui, ui));

  after(async () => {
    Object.assign(api.ui, { error: () => Promise.resolve(undefined) });
    await set('path', others.path);
    await set('lspPath', others.lspPath);
    await restart();
    Object.assign(api.ui, ui);
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  });

  /** The position of `text` in the manifest, `into` characters on. */
  function at(text: string, into = 0): vscode.Position {
    const offset = document.getText().indexOf(text);
    assert.ok(offset >= 0, `no ${text}`);
    return document.positionAt(offset + into);
  }

  const completions = async (position: vscode.Position) =>
    (
      await vscode.commands.executeCommand<vscode.CompletionList>(
        'vscode.executeCompletionItemProvider',
        document.uri,
        position,
      )
    ).items;
  const label = ({ label }: vscode.CompletionItem) =>
    typeof label === 'string' ? label : label.label;

  describe('with forge-lsp beside forge', () => {
    before(async () => {
      await set('lspPath', undefined);
      await restart();
    });

    it('runs, on Windows from a copy', () => {
      const server = running();
      assert.ok(server);
      assert.equal(server.program, installed());
      if (process.platform === 'win32') {
        assert.notEqual(server.command, server.program);
        assert.match(server.command, /[\\/]lsp[\\/][0-9a-f]{16}[\\/]forge-lsp\.exe$/);
      } else {
        assert.equal(server.command, server.program);
      }
      assert.match(server.version ?? '', /^\d+\.\d+\.\d+/);
    });

    it('explains a key and goes to what a name declares', async () => {
      const [hover] = await vscode.commands.executeCommand<vscode.Hover[]>(
        'vscode.executeHoverProvider',
        document.uri,
        at('deps =', 1),
      );
      const [contents] = hover.contents as vscode.MarkdownString[];
      assert.match(contents.value, /deps.*Libraries and dependencies/s);
      const [found] = await vscode.commands.executeCommand<vscode.Location[]>(
        'vscode.executeDefinitionProvider',
        document.uri,
        at('"greet"]', 2),
      );
      assert.equal(found.uri.toString(), document.uri.toString());
      assert.equal(found.range.start.line, at('[lib.greet]').line);
    });

    it('completes, and suggests again after a dot', async () => {
      const edit = new vscode.WorkspaceEdit();
      const end = document.positionAt(document.getText().length);
      edit.insert(document.uri, end, '\n[');
      await vscode.workspace.applyEdit(edit);
      try {
        const items = await completions(document.positionAt(document.getText().length));
        const lib = items.find((item) => label(item) === 'lib.');
        assert.ok(lib, items.map(label).join(' '));
        assert.equal(lib.command?.command, 'editor.action.triggerSuggest');
        const keys = await completions(at('sources = ["main.c"]'));
        const opt = keys.find((item) => label(item) === 'opt');
        assert.ok(opt, keys.map(label).join(' '));
        assert.equal(opt.command, undefined);
      } finally {
        await vscode.commands.executeCommand('workbench.action.files.revert');
      }
    });

    it('lets the installed program be replaced, and restarts with the new one', async () => {
      const lsp = program('update', installed());
      await set('lspPath', lsp);
      await restart();
      const first = running();
      assert.ok(first);
      assert.equal(first.program, lsp);
      // Another build of it, put there as `cargo install` does.
      const next = `${lsp}.next`;
      fs.writeFileSync(next, Buffer.concat([fs.readFileSync(lsp), Buffer.from('x')]));
      fs.chmodSync(next, 0o755);
      // Windows refuses this for a program that runs from there.
      fs.renameSync(next, lsp);
      await eventually(() => running() !== undefined && running()?.pid !== first.pid);
      if (process.platform === 'win32') {
        assert.notEqual(running()?.command, first.command);
      }
      const keys = await completions(at('sources = ["main.c"]'));
      assert.ok(keys.some((item) => label(item) === 'opt'));
    });
  });

  describe('with a mistake that forge finds too', function () {
    // Each test waits a number of times for nothing more to come.
    this.timeout(60_000);

    const folder = (...parts: string[]) => workspaceFile('once', ...parts);
    const problems = (uri: vscode.Uri) => vscode.languages.getDiagnostics(uri);
    const messages = (uri: vscode.Uri) => problems(uri).map(({ message }) => message).sort();

    before(async () => {
      await set('lspPath', undefined);
      await restart();
    });
    after(async () => {
      await vscode.commands.executeCommand('workbench.action.closeAllEditors');
      fs.rmSync(folder().fsPath, { recursive: true, force: true });
      // Gone for the tests that follow, which list the projects.
      await api.store.refresh();
    });

    /**
     * A project of its own, its manifest open and read by forge. VS Code keeps
     * documents for a while, so no two tests use one.
     */
    async function fresh(name: string, text: string) {
      const uri = folder(name, 'project.toml');
      fs.mkdirSync(folder(name).fsPath, { recursive: true });
      fs.writeFileSync(folder(name, 'main.c').fsPath, 'int main(void) { return 0; }\n');
      fs.writeFileSync(uri.fsPath, text);
      const document = await vscode.workspace.openTextDocument(uri);
      await vscode.window.showTextDocument(document);
      await api.store.load(uri.fsPath);
      return { uri, document };
    }

    async function write(document: vscode.TextDocument, text: string): Promise<void> {
      const edit = new vscode.WorkspaceEdit();
      const all = document.validateRange(new vscode.Range(0, 0, 1e6, 0));
      edit.replace(document.uri, all, text);
      assert.ok(await vscode.workspace.applyEdit(edit));
    }

    /** Waits until these are the problems of the file, and that they stay so. */
    async function holds(uri: vscode.Uri, ...expected: string[]): Promise<void> {
      const sorted = [...expected].sort();
      await eventually(() => JSON.stringify(messages(uri)) === JSON.stringify(sorted));
      await setTimeout(QUIET_MS);
      assert.deepEqual(messages(uri), sorted);
    }

    /** How many problems the file had, each time that they changed during `action`. */
    async function counts(uri: vscode.Uri, action: () => unknown): Promise<number[]> {
      const seen: number[] = [];
      const listening = vscode.languages.onDidChangeDiagnostics(({ uris }) => {
        if (uris.some((one) => one.toString() === uri.toString())) {
          seen.push(problems(uri).length);
        }
      });
      try {
        await action();
        await setTimeout(QUIET_MS);
      } finally {
        listening.dispose();
      }
      return seen;
    }

    const always = (count: number, seen: number[]) =>
      assert.deepEqual(
        seen.filter((one) => one !== count),
        [],
        `saw ${seen.join()}`,
      );

    it('shows it once, while typing and after saving', async () => {
      const { uri, document } = await fresh('typed', GOOD);
      await holds(uri);
      await write(document, BAD);
      await holds(uri, MISTAKE);
      always(1, await counts(uri, () => document.save()));
      await api.store.load(uri.fsPath);
      assert.deepEqual(
        api.store.state(uri.fsPath).diagnostics.map(({ message }) => message),
        [MISTAKE],
        'forge did not find it',
      );
      await holds(uri, MISTAKE);
      // Saved as it is.
      always(
        1,
        await counts(uri, () => vscode.commands.executeCommand('workbench.action.files.save')),
      );
      await write(document, `${BAD}# more\n`);
      await holds(uri, MISTAKE);
      await write(document, GOOD);
      await holds(uri);
      await document.save();
      await holds(uri);
    });

    it('leaves it to forge once the server has closed the file', async () => {
      const { uri, document } = await fresh('closed', BAD);
      await holds(uri, MISTAKE);
      // The server is told that it is closed, as it is once VS Code lets go of
      // a document, minutes after its tab.
      const plain = await vscode.languages.setTextDocumentLanguage(document, 'plaintext');
      await holds(uri, MISTAKE);
      await vscode.languages.setTextDocumentLanguage(plain, 'forge-manifest');
      await holds(uri, MISTAKE);
      await vscode.commands.executeCommand('workbench.action.closeAllEditors');
      await holds(uri, MISTAKE);
    });

    it('has forge\'s back while the server does not run', async () => {
      api.ui.error = () => Promise.resolve(undefined);
      const { uri, document } = await fresh('down', BAD);
      await holds(uri, MISTAKE);
      always(1, await counts(uri, restart));
      await holds(uri, MISTAKE);
      const first = running()?.pid;
      assert.ok(first);
      process.kill(first);
      await eventually(() => running() !== undefined && running()?.pid !== first);
      await holds(uri, MISTAKE);

      await set('lspPath', path.join(dir, exe('nothing')));
      await eventually(() => running() === undefined);
      await holds(uri, MISTAKE);
      const [error] = problems(uri);
      assert.equal(error.source, 'forge');
      assert.deepEqual(error.range, new vscode.Range(1, 0, 1, 'name = 1'.length));
      // As without a server: what forge said of the file stays while typing.
      await write(document, `${BAD}# more\n`);
      await holds(uri, MISTAKE);
      await vscode.commands.executeCommand('workbench.action.files.revert');
      await set('lspPath', undefined);
      await eventually(() => running() !== undefined);
      await holds(uri, MISTAKE);
    });

    it('keeps what only forge finds, and a compiler\'s problem, beside it', async () => {
      const { uri, document } = await fresh('beside', GOOD.replace('main.c', 'nothing.c'));
      // No file is looked for by the server.
      await eventually(() => problems(uri).length > 0);
      await setTimeout(QUIET_MS);
      const [missing, ...more] = messages(uri);
      assert.match(missing, /`sources` matched no C\/C\+\+ files/);
      assert.deepEqual(more, []);
      const compiler = 'from the compiler';
      api.builds.publish(uri.fsPath, [
        {
          file: uri.fsPath,
          line: 1,
          column: null,
          severity: 'error',
          message: compiler,
          related: [],
        },
      ]);
      try {
        // What forge said is of the old text; the compiler's stays.
        await write(document, BAD);
        await holds(uri, MISTAKE, compiler);
        await document.save();
        await holds(uri, MISTAKE, compiler);
      } finally {
        api.builds.publish(uri.fsPath, []);
      }
    });

    it('is not given Julia\'s Project.toml', async () => {
      const uri = folder('julia', 'Project.toml');
      fs.mkdirSync(folder('julia').fsPath, { recursive: true });
      fs.writeFileSync(uri.fsPath, BAD);
      let document = await vscode.workspace.openTextDocument(uri);
      // VS Code itself does this where it ignores case.
      if (document.languageId !== 'forge-manifest') {
        document = await vscode.languages.setTextDocumentLanguage(document, 'forge-manifest');
      }
      await vscode.window.showTextDocument(document);
      assert.ok(running());
      await holds(uri);
    });

    it('leaves nothing of a manifest that is deleted', async () => {
      const closed = await fresh('gone', BAD);
      await holds(closed.uri, MISTAKE);
      // The server still has the document, without a tab.
      await vscode.commands.executeCommand('workbench.action.closeAllEditors');
      fs.rmSync(folder('gone').fsPath, { recursive: true });
      await holds(closed.uri);

      const open = await fresh('kept', BAD);
      await holds(open.uri, MISTAKE);
      fs.rmSync(folder('kept').fsPath, { recursive: true });
      await until(api.store, () => !api.store.known.includes(open.uri.fsPath));
      // The editor still has the text, which the server still checks.
      await holds(open.uri, MISTAKE);
      await vscode.commands.executeCommand('workbench.action.closeAllEditors');
      await holds(open.uri);
    });
  });

  describe('without one', () => {
    const PATH = process.env.PATH ?? '';
    let said: { message: string; actions: string[] }[];

    beforeEach(() => {
      said = [];
      api.ui.error = (message, ...actions) => {
        said.push({ message, actions });
        return Promise.resolve(undefined);
      };
    });
    after(() => (process.env.PATH = PATH));

    /** Says why, and then not again; all else still works. */
    async function saysOnce(expected: RegExp, again: () => Promise<void>): Promise<void> {
      // What the changes before this have said does not count.
      said = [];
      await restart();
      await eventually(() => said.length > 0);
      assert.match(said[0].message, expected);
      assert.deepEqual(said[0].actions, ['Set Path', 'How to Update']);
      assert.equal(running(), undefined);
      await again();
      assert.equal(said.length, 1, said.map(({ message }) => message).join('\n'));
      await api.store.load(manifest().fsPath);
      const state = api.store.state(manifest().fsPath);
      assert.equal(state.lastGood?.name, 'torun');
      assert.equal(state.problem, undefined);
    }

    it('says once that there is none', async () => {
      // A forge from before forge-lsp, and none on the PATH.
      const old = program('old', forge());
      const older = program('older', forge());
      process.env.PATH = PATH.split(path.delimiter)
        .filter((folder) => !fs.existsSync(path.join(folder, exe('forge-lsp'))))
        .join(path.delimiter);
      await set('lspPath', undefined);
      await set('path', old);
      await saysOnce(/^forge-lsp was not found\./, () => set('path', older));
      await set('path', others.path);
    });

    it('says once what is wrong with forge.lspPath', async () => {
      await set('lspPath', path.join(dir, exe('nothing')));
      await saysOnce(/because of forge\.lspPath: there is no forge-lsp at/, () =>
        set('lspPath', path.join(dir, exe('nothing else'))),
      );
    });

    it('says once that a program is no language server, and does not try again', async () => {
      // As a forge renamed would be.
      const renamed = program('renamed', forge());
      const other = path.join(path.dirname(renamed), exe('forge-lsp'));
      fs.renameSync(renamed, other);
      await set('lspPath', other);
      said = [];
      await restart();
      assert.equal(said.length, 1);
      assert.match(said[0].message, /did not start/);
      await vscode.workspace.openTextDocument(workspaceFile('to test', 'project.toml'));
      await setTimeout(SETTLED_MS);
      assert.equal(said.length, 1);
      assert.equal(running(), undefined);
    });
  });
});
