import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as vscode from 'vscode';
import type { ProjectStore } from '../../src/projects';
import { activate, workspaceFile } from './support';

describe('projects', () => {
  let store: ProjectStore;

  before(async () => ({ store } = await activate()));

  const manifest = (example: string) => workspaceFile(example, 'project.toml').fsPath;
  const problems = (file: string) => vscode.languages.getDiagnostics(vscode.Uri.file(file));

  /** Resolves once `condition` holds; the mocha timeout ends a wait that never does. */
  function until(condition: () => boolean): Promise<void> {
    return new Promise((resolve) => {
      const listening = [
        store.onDidChange(check),
        vscode.languages.onDidChangeDiagnostics(check),
      ];
      function check(): void {
        if (condition()) {
          for (const one of listening) {
            one.dispose();
          }
          resolve();
        }
      }
      check();
    });
  }

  const read = (file: string) => fs.readFileSync(file, 'utf8');
  /** `text` with the key of the line that sets `key` misspelt. */
  const misspell = (text: string, key: string) =>
    text.replace(new RegExp(`^${key}\\b`, 'm'), `  ${key}_x`);

  it('finds every project outside build and node_modules, and loads the first', async () => {
    const found = fs
      .readdirSync(workspaceFile().fsPath)
      .filter((name) => fs.existsSync(manifest(name)))
      .sort()
      .map(manifest);
    assert.ok(found.includes(manifest('testing')));
    await until(() => store.lastGood !== undefined);
    assert.deepEqual(store.manifests, found);
    assert.equal(store.current?.manifest, found[0]);
    assert.equal(store.state(manifest('testing')).lastGood, undefined);
  });

  it('loads examples/testing when its manifest is opened', async () => {
    await vscode.workspace.openTextDocument(manifest('testing'));
    await until(() => store.state(manifest('testing')).lastGood !== undefined);
    const project = store.state(manifest('testing')).lastGood;
    assert.equal(project?.name, 'testing');
    assert.deepEqual(
      project?.targets.map((target) => target.name),
      ['textkit', 'testing'],
    );
    assert.deepEqual(
      project?.tests.map((table) => table.table),
      ['textkit/unit', 'api'],
    );
  });

  it('underlines the error of a saved manifest, and clears it once fixed', async () => {
    const file = manifest('testing');
    const document = await vscode.workspace.openTextDocument(file);
    const good = document.getText();
    async function save(text: string): Promise<void> {
      const edit = new vscode.WorkspaceEdit();
      edit.replace(document.uri, document.validateRange(new vscode.Range(0, 0, 1e6, 0)), text);
      await vscode.workspace.applyEdit(edit);
      await document.save();
    }

    await save(misspell(good, 'sources'));
    await until(() => problems(file).length > 0);
    const [error, ...more] = problems(file);
    assert.deepEqual(more, []);
    const line = document
      .getText()
      .split(/\r?\n/)
      .findIndex((text) => text.startsWith('  sources_x'));
    assert.deepEqual(
      error.range,
      new vscode.Range(line, 2, line, document.lineAt(line).text.length),
    );
    assert.equal(error.severity, vscode.DiagnosticSeverity.Error);
    assert.equal(error.source, 'forge');
    assert.equal(store.state(file).lastGood?.name, 'testing');

    await save(good);
    await until(() => problems(file).length === 0);
  });

  it('sees a manifest that changes on disk, as after a git checkout', async () => {
    const file = manifest('cpp-profiles');
    await store.select(file);
    assert.equal(store.current?.manifest, file);
    const good = read(file);
    fs.writeFileSync(file, misspell(good, 'sources'));
    await until(() => problems(file).length > 0);
    fs.writeFileSync(file, good);
    await until(() => problems(file).length === 0);
  });

  it('clears the errors of a manifest that is deleted, also with its folder', async () => {
    for (const [example, remove] of [
      ['features', manifest('features')],
      ['mixed-language', workspaceFile('mixed-language').fsPath],
    ]) {
      const file = manifest(example);
      fs.writeFileSync(file, misspell(read(file), 'sources'));
      await store.load(file);
      assert.equal(problems(file).length, 1);
      fs.rmSync(remove, { recursive: true });
      await until(() => problems(file).length === 0 && !store.manifests.includes(file));
    }
  });

  it('sees sources that are created and deleted', async () => {
    await store.select(manifest('testing'));
    const added = workspaceFile('testing', 'tests', 'unit', 'extra.cpp').fsPath;
    const listed = () =>
      store.lastGood?.tests
        .flatMap((table) => table.programs)
        .some((program) => program.name === 'textkit/unit/extra') === true;
    assert.equal(listed(), false);
    fs.writeFileSync(added, 'int main() {}\n');
    await until(listed);
    fs.rmSync(added);
    await until(() => !listed());
  });

  it('shows that forge is missing, underlining nothing, until forge.path is right', async () => {
    const file = manifest('testing');
    const good = read(file);
    const config = () => vscode.workspace.getConfiguration('forge');
    const forge = config().inspect<string>('path')?.globalValue;
    const set = (value: string | undefined) =>
      config().update('path', value, vscode.ConfigurationTarget.Global);
    fs.writeFileSync(file, misspell(good, 'sources'));
    await until(() => problems(file).length > 0);
    try {
      await set(`${file}.no-forge.exe`);
      await until(() => store.current?.problem?.kind === 'missing');
      assert.deepEqual(problems(file), []);
      assert.equal(store.lastGood?.name, 'testing');
    } finally {
      await set(forge);
    }
    await until(() => store.current?.problem === undefined && problems(file).length > 0);
    fs.writeFileSync(file, good);
    await until(() => problems(file).length === 0);
  });
});
