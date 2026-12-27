import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';
import {
  FOREVER,
  activate,
  alive,
  compiles,
  eventually,
  hold,
  until,
  workspaceFile,
} from './support';

/** The name that forge has for an item, which ends its id. */
const nameOf = (item: vscode.TestItem) => item.id.slice(item.id.lastIndexOf('|') + 1);

const children = (items: vscode.TestItemCollection) => [...items].map(([, item]) => item);

const all = (items: vscode.TestItemCollection): vscode.TestItem[] =>
  children(items).flatMap((item) => [item, ...all(item.children)]);

/** The items as text, one line each, indented by depth, in the order of their ids. */
function sketch(items: vscode.TestItemCollection, indent = ''): string[] {
  return children(items)
    .sort((a, b) => (a.id < b.id ? -1 : 1))
    .flatMap((item) => {
      const tags = item.tags.length === 0 ? '' : ` [${item.tags.map((t) => t.id).join(' ')}]`;
      const at = `${path.basename(item.uri?.fsPath ?? '')}:${item.range?.start.line}`;
      return [
        `${indent}${item.label}${tags} ${at}`,
        ...sketch(item.children, `${indent}  `),
      ];
    });
}

describe('the Testing panel', function () {
  // A real compiler, and Visual Studio's scripts where they are needed.
  this.timeout(180_000);

  const folder = workspaceFile('to test').fsPath;
  const file = (...parts: string[]) => path.join(folder, ...parts);
  const manifest = file('project.toml');
  const example = workspaceFile('testing', 'project.toml').fsPath;

  let api: Api;
  let ui: Api['ui'];
  let controller: vscode.TestController;
  let createTestRun: vscode.TestController['createTestRun'];

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    controller = api.testing.controller;
    createTestRun = controller.createTestRun.bind(controller);
    await api.store.refresh();
  });
  beforeEach(() => {
    api.ui.pick = (items) => Promise.resolve(items[0]);
    api.ui.error = () => Promise.resolve(undefined);
    api.ui.confirm = () => Promise.reject(new Error('asked to stop an operation'));
  });
  afterEach(() => {
    Object.assign(api.ui, ui);
    controller.createTestRun = createTestRun;
  });
  after(async () => {
    // The other tests expect the first project.
    await api.store.select(api.store.manifests[0]);
  });

  /** Remembers what the runs from now on say, and passes it on to VS Code. */
  function record() {
    const seen = {
      /** What became of tests, without the queueing. */
      states: [] as string[],
      messages: {} as Record<string, string>,
      output: [] as [string | undefined, string][],
      runs: 0,
      ended: 0,
    };
    controller.createTestRun = (...args) => {
      const run = createTestRun(...args);
      seen.runs++;
      const state = (what: string, item: vscode.TestItem) =>
        seen.states.push(`${what} ${nameOf(item)}`);
      const message = (item: vscode.TestItem, said: unknown) => {
        const { message } = said as vscode.TestMessage;
        // Plain text, never Markdown.
        assert.equal(typeof message, 'string');
        seen.messages[nameOf(item)] = message as string;
      };
      return {
        ...run,
        started: (item) => {
          state('started', item);
          run.started(item);
        },
        passed: (item, ms) => {
          state('passed', item);
          assert.equal(typeof ms, 'number');
          run.passed(item, ms);
        },
        failed: (item, said, ms) => {
          state('failed', item);
          message(item, said);
          run.failed(item, said, ms);
        },
        errored: (item, said, ms) => {
          state('errored', item);
          message(item, said);
          run.errored(item, said, ms);
        },
        skipped: (item) => {
          state('skipped', item);
          run.skipped(item);
        },
        appendOutput: (text, location, item) => {
          seen.output.push([item && nameOf(item), text]);
          run.appendOutput(text, location, item);
        },
        end: () => {
          seen.ended++;
          run.end();
        },
      };
    };
    return seen;
  }

  /** The item of the current project with this name. */
  function item(name: string): vscode.TestItem {
    const found = all(controller.items).find((one) => nameOf(one) === name);
    assert.ok(found, `no test "${name}"`);
    return found;
  }

  /** What the Run button of these items does. */
  function run(
    include?: string[],
    exclude: string[] = [],
    stop = new vscode.CancellationTokenSource(),
  ) {
    const request = new vscode.TestRunRequest(
      include?.map(item),
      exclude.map(item),
      api.testing.profile,
    );
    return Promise.resolve(api.testing.profile.runHandler(request, stop.token));
  }

  /** The states of one kind, without their order, which is forge's. */
  const results = (states: string[]) =>
    states.filter((one) => !one.startsWith('started ')).sort();

  it('has one profile, Run, which is the default', () => {
    assert.equal(controller.id, 'forge');
    assert.equal(controller.label, 'Forge');
    const { label, kind, isDefault, supportsContinuousRun } = api.testing.profile;
    assert.deepEqual(
      [label, kind, isDefault, supportsContinuousRun],
      ['Run', vscode.TestRunProfileKind.Run, true, false],
    );
  });

  it('shows the tests of examples/testing: library, table, program', async () => {
    await api.store.select(example);
    assert.deepEqual(sketch(controller.items), [
      'textkit project.toml:17',
      '  unit [unit] project.toml:31',
      '    blank [unit] blank.cpp:0',
      '    trim [unit] trim.cpp:0',
      '    words [unit] words.cpp:0',
      'api [integration slow] api_test.cpp:0',
    ]);
    // A click opens the source, or the manifest at the table.
    const line = async (name: string) => {
      const { uri, range } = item(name);
      assert.ok(uri && range);
      const document = await vscode.workspace.openTextDocument(uri);
      return document.lineAt(range.start.line).text;
    };
    assert.equal(await line('textkit'), '[lib.textkit]');
    assert.equal(await line('textkit/unit'), '[lib.textkit.test.unit]');
    const source = item('textkit/unit/trim').uri?.fsPath;
    assert.equal(source, workspaceFile('testing', 'tests', 'unit', 'trim.cpp').fsPath);
  });

  it('shows the project that is switched to, and its ids stay', async () => {
    await api.store.select(example);
    const ids = all(controller.items).map(({ id }) => id);
    await api.store.select(manifest);
    assert.deepEqual(
      all(controller.items).map(nameOf).sort(),
      [
        'greet',
        'greet/unit',
        'greet/unit/fail',
        'greet/unit/pass',
        'greet/unit/pass_more',
        'other',
        'other/unit',
        'other/unit/pass',
        'slow',
      ],
    );
    assert.ok(all(controller.items).every(({ id }) => !ids.includes(id)));
    // A project without tests has no items.
    await api.store.select(workspaceFile('options', 'project.toml').fsPath);
    assert.equal(controller.items.size, 0);
    await api.store.select(example);
    assert.deepEqual(
      all(controller.items).map(({ id }) => id),
      ids,
    );
  });

  it('follows the manifest, and keeps the items that stay', async () => {
    await api.store.select(manifest);
    const good = fs.readFileSync(manifest, 'utf8');
    const kept = item('greet/unit/pass');
    const has = (name: string) => all(controller.items).some((one) => nameOf(one) === name);
    try {
      fs.writeFileSync(manifest, `${good}\n[test.added]\nsources = ["slow.c"]\n`);
      await until(api.store, () => has('added'));
      assert.equal(item('greet/unit/pass'), kept);
    } finally {
      fs.writeFileSync(manifest, good);
    }
    await until(api.store, () => !has('added'));
  });

  it('runs every test of examples/testing', async function () {
    await api.store.select(example);
    await compiles(this, api);
    const seen = record();
    await run();
    assert.deepEqual(results(seen.states), [
      'passed api',
      'passed textkit/unit/blank',
      'passed textkit/unit/trim',
      'passed textkit/unit/words',
    ]);
    assert.deepEqual([seen.runs, seen.ended], [1, 1]);
    // The build is the run's, not a test's.
    assert.match(
      seen.output.flatMap(([name, text]) => (name ? [] : [text])).join(''),
      /Compiling tests\/unit\/trim\.cpp\r\n/,
    );
    assert.ok(seen.output.every(([, text]) => !/(?<!\r)\n/.test(text)));
  });

  it('runs what is selected, without what is excluded, with reason and output', async function () {
    await api.store.select(manifest);
    await compiles(this, api);
    const seen = record();
    // `pass_more` starts with `pass`; `other` has a program of that name too.
    await run(['greet', 'slow'], ['greet/unit/pass_more']);
    assert.deepEqual(results(seen.states), [
      'failed greet/unit/fail',
      'failed slow',
      'passed greet/unit/pass',
    ]);
    assert.equal(seen.messages['greet/unit/fail'], 'exit 1\n\nthis is why');
    assert.equal(seen.messages.slow, 'timed out after 1s');
    assert.deepEqual(
      seen.output.filter(([name]) => name === 'greet/unit/pass'),
      [['greet/unit/pass', 'hello from pass\r\n']],
    );
    assert.equal(seen.ended, 1);
  });

  it('errors the tests of a failed build, and shows the error', async function () {
    await api.store.select(manifest);
    await compiles(this, api);
    const source = file('unit', 'fail.c');
    const good = fs.readFileSync(source, 'utf8');
    const seen = record();
    try {
      fs.writeFileSync(source, 'int main(void) {\n  return missing;\n}\n');
      await run(['greet/unit']);
    } finally {
      fs.writeFileSync(source, good);
    }
    assert.deepEqual(results(seen.states), [
      'errored greet/unit/fail',
      'errored greet/unit/pass',
      'errored greet/unit/pass_more',
    ]);
    assert.match(seen.messages['greet/unit/pass'], /^The build failed/);
    const [error] = vscode.languages
      .getDiagnostics(vscode.Uri.file(source))
      .filter(({ severity }) => severity === vscode.DiagnosticSeverity.Error);
    assert.equal(error.range.start.line, 1);
    assert.equal(seen.ended, 1);
  });

  it('stops forge when the run is cancelled, and gives no result', async function () {
    await api.store.select(manifest);
    await compiles(this, api);
    const source = file('unit', 'pass.c');
    const good = fs.readFileSync(source, 'utf8');
    const stop = new vscode.CancellationTokenSource();
    const seen = record();
    fs.rmSync(file('pid.txt'), { force: true });
    try {
      fs.writeFileSync(source, FOREVER);
      const done = run(['greet/unit/pass'], [], stop);
      await eventually(() => fs.existsSync(file('pid.txt')));
      const pid = Number(fs.readFileSync(file('pid.txt'), 'utf8'));
      assert.equal(alive(pid), true);
      stop.cancel();
      await done;
      assert.equal(alive(pid), false);
    } finally {
      stop.cancel();
      fs.writeFileSync(source, good);
      fs.rmSync(file('pid.txt'), { force: true });
    }
    assert.deepEqual(seen.states, ['started greet/unit/pass']);
    assert.equal(seen.ended, 1);
  });

  it('asks while the project builds, and runs nothing if that is refused', async () => {
    await api.store.select(manifest);
    const first = hold(api, manifest);
    const questions: string[] = [];
    api.ui.confirm = (message) => {
      questions.push(message);
      return Promise.resolve(false);
    };
    const seen = record();
    try {
      await run();
      assert.deepEqual(questions, ['Forge is still running a build of totest. Stop it first?']);
      assert.deepEqual([seen.states, seen.runs, seen.ended], [[], 1, 1]);
      assert.equal(first.stopped(), false);
    } finally {
      first.release();
      await first.done;
    }
  });

  it('ends a run that is stopped while it waits for a build', async () => {
    await api.store.select(manifest);
    const first = hold(api, manifest);
    const stop = new vscode.CancellationTokenSource();
    const seen = record();
    try {
      // Never answered.
      const asked = new Promise<void>((resolve) => {
        api.ui.confirm = () => {
          resolve();
          return new Promise<boolean>(() => {});
        };
      });
      const done = run(undefined, [], stop);
      await asked;
      stop.cancel();
      await done;
      assert.deepEqual([seen.states, seen.runs, seen.ended], [[], 1, 1]);
      assert.equal(first.stopped(), false);
    } finally {
      first.release();
      await first.done;
    }
  });
});
