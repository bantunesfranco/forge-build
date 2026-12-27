import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';
import { activate, compiles, eventually, hold, workspaceFile } from './support';

const MANIFEST = (name: string) => `[workspace]
name = "${name}"
version = "0.1.0"
c = "17"

[bin.${name}]
sources = ["main.c"]
`;

/** A new project of the workspace, which no test has made current. */
function write(name: string): string {
  const folder = workspaceFile(name).fsPath;
  fs.mkdirSync(folder, { recursive: true });
  fs.writeFileSync(path.join(folder, 'main.c'), 'int main(void) {\n  return 0;\n}\n');
  fs.writeFileSync(path.join(folder, 'project.toml'), MANIFEST(name));
  return path.join(folder, 'project.toml');
}

const explanations = () =>
  vscode.window.tabGroups.all
    .flatMap(({ tabs }) => tabs)
    .filter(
      ({ input }) =>
        input instanceof vscode.TabInputText && input.uri.scheme === 'forge-explain',
    );

describe('explain, code completion and clean', function () {
  // A real compiler, and Visual Studio's scripts where they are needed.
  this.timeout(180_000);

  let api: Api;
  let ui: Api['ui'];
  let manifest: string;
  let errors: string[];
  let statuses: string[];
  /** The questions in notifications, each with its buttons. */
  let asked: string[][];

  const file = (...parts: string[]) => path.join(path.dirname(manifest), ...parts);
  const source = () => vscode.Uri.file(file('main.c'));
  const explain = (uri?: vscode.Uri) =>
    vscode.commands.executeCommand('forge.explain', ...(uri ? [uri] : []));
  const setting = () =>
    vscode.workspace.getConfiguration('C_Cpp').inspect<string>('default.compileCommands');

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    manifest = write('tool');
    await api.store.refresh();
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
  });
  beforeEach(() => {
    errors = [];
    statuses = [];
    asked = [];
    api.ui.pick = (items) => Promise.resolve(items[0]);
    api.ui.error = (message) => Promise.resolve(void errors.push(message));
    api.ui.status = (message) => void statuses.push(message);
    api.ui.info = (...question) => Promise.resolve(void asked.push(question));
    api.ui.confirm = () => Promise.reject(new Error('asked to stop an operation'));
  });
  afterEach(() => Object.assign(api.ui, ui));
  after(async () => {
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    // The other tests expect the first project.
    await api.store.select(api.store.manifests[0]);
  });

  it('has the commands, and explain in the menus of C and C++ sources', () => {
    const extension = vscode.extensions.getExtension('bantunesfranco.forge-build');
    const { contributes } = extension?.packageJSON as {
      contributes: {
        commands: { command: string; title: string }[];
        menus: Record<string, { command: string; when: string }[]>;
      };
    };
    const title = (id: string) =>
      contributes.commands.find(({ command }) => command === id)?.title;
    assert.deepEqual(['forge.explain', 'forge.updateCompletion', 'forge.clean'].map(title), [
      'Why Does This Rebuild?',
      'Update Code Completion',
      'Clean',
    ]);
    const source =
      'forge.canSelect && resourceScheme == file && resourceExtname =~ /^\\.(c|cc|cpp|cxx)$/';
    for (const menu of ['commandPalette', 'editor/context', 'explorer/context']) {
      const found = contributes.menus[menu].find(({ command }) => command === 'forge.explain');
      assert.equal(found?.when, source, menu);
    }
    const palette = (id: string) =>
      contributes.menus.commandPalette.find(({ command }) => command === id)?.when;
    assert.equal(palette('forge.clean'), 'forge.canSelect');
    assert.equal(palette('forge.updateCompletion'), 'forge.canSelect');
  });

  it('explains a source of the project whose folder has it, in one tab', async function () {
    await compiles(this, api);
    // Not the current project.
    assert.notEqual(api.store.current?.manifest, manifest);
    await explain(source());
    assert.deepEqual(errors, []);
    const document = vscode.window.activeTextEditor?.document;
    assert.ok(document);
    assert.equal(document.uri.scheme, 'forge-explain');
    assert.equal(document.languageId, 'plaintext');
    assert.match(document.getText(), /status: +rebuild/);
    assert.deepEqual(
      explanations().map(({ label }) => label),
      ['main.c (explain)'],
    );

    assert.equal(await api.builds.build({ manifest }), true);
    await explain(source());
    await eventually(() => /status: +up to date/.test(document.getText()));
    assert.equal(explanations().length, 1);
  });

  it('explains the file of the editor, once it is saved', async function () {
    await compiles(this, api);
    const document = await vscode.workspace.openTextDocument(source());
    await vscode.window.showTextDocument(document);
    const edit = new vscode.WorkspaceEdit();
    edit.insert(document.uri, new vscode.Position(1, 0), '  /* changed */\n');
    await vscode.workspace.applyEdit(edit);
    await explain();
    assert.equal(document.isDirty, false);
    const shown = vscode.window.activeTextEditor?.document;
    assert.equal(shown?.uri.scheme, 'forge-explain');
    await eventually(() => /status: +rebuild/.test(shown?.getText() ?? ''));
  });

  it('shows why forge cannot explain, and opens no tab', async function () {
    await compiles(this, api);
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    fs.writeFileSync(file('loose.c'), 'int loose;\n');
    await explain(vscode.Uri.file(file('loose.c')));
    assert.equal(errors.length, 1);
    assert.match(errors[0], /^forge explain loose\.c: `.*loose\.c` is not a target/);
    assert.deepEqual(explanations(), []);
  });

  it('asks while the project builds, and explains nothing if that is refused', async () => {
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    await api.store.load(manifest);
    const first = hold(api, manifest);
    const questions: string[] = [];
    api.ui.confirm = (message) => {
      questions.push(message);
      return Promise.resolve(false);
    };
    try {
      await explain(source());
      assert.deepEqual(questions, ['Forge is still running a build of tool. Stop it first?']);
      assert.deepEqual([explanations(), errors], [[], []]);
      assert.equal(first.stopped(), false);
    } finally {
      first.release();
      await first.done;
    }
  });

  it('writes compile_commands.json, and says so in the status bar only', async function () {
    await compiles(this, api);
    await api.store.select(manifest);
    fs.rmSync(file('build'), { recursive: true, force: true });
    asked = [];
    await vscode.commands.executeCommand('forge.updateCompletion');
    assert.ok(fs.existsSync(file('build', 'compile_commands.json')));
    assert.deepEqual(statuses, ['Forge: code completion is up to date']);
    assert.deepEqual([errors, asked], [[], []]);
  });

  it('cleans the build of the current profile', async () => {
    await api.store.select(manifest);
    fs.mkdirSync(file('build', 'debug'), { recursive: true });
    fs.writeFileSync(file('build', 'options.toml'), '');
    await vscode.commands.executeCommand('forge.clean');
    assert.equal(fs.existsSync(file('build', 'debug')), false);
    assert.ok(fs.existsSync(file('build', 'options.toml')));
    assert.match(statuses.join(), /^Forge: Removing build[\\/]debug$/);
    assert.deepEqual(errors, []);
  });

  it('shows why clean and the completion update failed', async () => {
    await api.store.select(manifest);
    const good = fs.readFileSync(manifest, 'utf8');
    try {
      fs.writeFileSync(manifest, '[workspace]\nname = 1\n');
      await vscode.commands.executeCommand('forge.clean');
      await vscode.commands.executeCommand('forge.updateCompletion');
    } finally {
      fs.writeFileSync(manifest, good);
    }
    assert.equal(errors.length, 2, errors.join());
    assert.match(errors[0], /^forge clean: .*name/s);
    assert.match(errors[1], /^forge compdb: .*name/s);
    assert.deepEqual(statuses, []);
  });

  it('offers completion, sets cpptools only when unset, and can stop asking', async function () {
    await compiles(this, api);
    const [first, second, third, fourth] = ['offer1', 'offer2', 'offer3', 'offer4'].map(write);
    await api.store.refresh();
    const database = (of: string) => path.join(path.dirname(of), 'build', 'compile_commands.json');
    let answers: (string | undefined)[] = [];
    api.ui.info = (...question) => {
      asked.push(question);
      return Promise.resolve(answers.shift());
    };
    const questions = (name: string) => [
      [
        `Create compile_commands.json for C/C++ code completion in ${name}? It runs forge compdb.`,
        'Create',
        'Not Now',
        "Don't Ask Again",
      ],
    ];
    assert.equal(setting()?.workspaceValue, undefined);

    answers = ['Create', 'Set It'];
    await api.store.select(first);
    await eventually(() => setting()?.workspaceValue !== undefined);
    assert.ok(fs.existsSync(database(first)));
    const value = '${workspaceFolder}/offer1/build/compile_commands.json';
    assert.equal(setting()?.workspaceValue, value);
    assert.equal(asked.length, 2);
    assert.match(asked[1][0], /C_Cpp\.default\.compileCommands/);
    // Once for each project.
    asked = [];
    await api.store.select(manifest);
    await api.store.select(first);
    fs.rmSync(database(first));
    await api.store.load(first);
    assert.deepEqual(asked, []);

    // The setting is there now, and stays.
    answers = ['Create'];
    await api.store.select(second);
    await eventually(() => statuses.length === 2);
    assert.deepEqual(asked, questions('offer2'));
    assert.equal(setting()?.workspaceValue, value);

    asked = [];
    answers = ["Don't Ask Again"];
    await api.store.select(third);
    assert.deepEqual(asked, questions('offer3'));
    await api.store.select(fourth);
    assert.equal(asked.length, 1);
    assert.equal(fs.existsSync(database(third)), false);
    assert.deepEqual(errors, []);
    await vscode.workspace
      .getConfiguration('C_Cpp')
      .update('default.compileCommands', undefined, vscode.ConfigurationTarget.Workspace);
  });
});
