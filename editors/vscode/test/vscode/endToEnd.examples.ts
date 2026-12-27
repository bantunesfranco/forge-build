// The extension as a whole, with the real forge, in a copy of examples/.
import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';
import { activate, compiles, until, workspaceFile } from './support';

describe('end to end, in a copy of examples/', function () {
  // A real compiler, and Visual Studio's scripts where they are needed.
  this.timeout(180_000);

  const manifestOf = (example: string) => workspaceFile(example, 'project.toml').fsPath;
  const testing = manifestOf('testing');

  let api: Api;
  let ui: Api['ui'];

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    api.ui.info = () => Promise.resolve(undefined);
    await api.store.refresh();
  });
  // The first of every picker: of several Visual Studios, the newest.
  beforeEach(() => {
    api.ui.pick = (items) => Promise.resolve(items[0]);
  });
  after(() => Object.assign(api.ui, ui));

  it('offers a choice of its projects', async () => {
    const examples = fs
      .readdirSync(workspaceFile().fsPath)
      .filter((name) => fs.existsSync(manifestOf(name)))
      .sort();
    assert.ok(examples.length > 1 && examples.includes('testing'), examples.join());
    let offered: unknown[] = [];
    api.ui.pick = (items) => {
      offered = items.map((item) => ('value' in item ? item.value : undefined));
      return Promise.resolve(items.find((item) => 'value' in item && item.value === testing));
    };
    await vscode.commands.executeCommand('forge.selectProject');
    assert.deepEqual(offered, examples.map(manifestOf));
    assert.equal(api.store.current?.manifest, testing);
    const [project] = (await api.sidebar.getChildren()) ?? [];
    assert.deepEqual([project.label, project.description], ['Project', 'testing']);
  });

  it('loads and builds examples/testing, and passes its 4 tests', async function () {
    await api.store.select(testing);
    await compiles(this, api);
    assert.equal(api.store.lastGood?.name, 'testing');
    assert.equal(await vscode.commands.executeCommand('forge.build'), true);
    const program = process.platform === 'win32' ? 'testing.exe' : 'testing';
    assert.ok(fs.existsSync(workspaceFile('testing', 'build', 'debug', 'bin', program).fsPath));

    const { controller, profile } = api.testing;
    const create = controller.createTestRun.bind(controller);
    const results: string[] = [];
    controller.createTestRun = (...args) => {
      const run = create(...args);
      const result = (what: string, item: vscode.TestItem) =>
        results.push(`${what} ${item.label}`);
      return {
        ...run,
        passed: (item, ms) => {
          result('passed', item);
          run.passed(item, ms);
        },
        failed: (item, message, ms) => {
          result('failed', item);
          run.failed(item, message, ms);
        },
        errored: (item, message, ms) => {
          result('errored', item);
          run.errored(item, message, ms);
        },
      };
    };
    try {
      const stop = new vscode.CancellationTokenSource();
      await profile.runHandler(new vscode.TestRunRequest(), stop.token);
    } finally {
      controller.createTestRun = create;
    }
    assert.deepEqual(results.sort(), [
      'passed api',
      'passed blank',
      'passed trim',
      'passed words',
    ]);
  });

  it('underlines a broken manifest on the right line', async () => {
    const good = fs.readFileSync(testing, 'utf8');
    const broken = good.replace(/^sources\b/m, 'sources_x');
    const line = broken.split(/\r?\n/).findIndex((text) => text.startsWith('sources_x'));
    assert.ok(line > 0);
    const problems = () => vscode.languages.getDiagnostics(vscode.Uri.file(testing));
    try {
      fs.writeFileSync(testing, broken);
      await until(api.store, () => problems().length > 0);
      const [error, ...more] = problems();
      assert.deepEqual(more, []);
      assert.equal(error.range.start.line, line);
      assert.equal(error.severity, vscode.DiagnosticSeverity.Error);
      assert.match(error.message, /sources_x/);
    } finally {
      fs.writeFileSync(testing, good);
    }
    await until(api.store, () => problems().length === 0);
  });
});
