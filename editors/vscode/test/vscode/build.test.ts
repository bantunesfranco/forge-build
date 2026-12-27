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
  workspaceFile,
} from './support';

/** FOREVER, and the end of its terminal does not end it. */
const DEAF = FOREVER.replace(
  'int main(void) {\n',
  '#include <signal.h>\nint main(void) {\n  signal(SIGHUP, SIG_IGN);\n',
);

describe('build and run', function () {
  // A real compiler, and Visual Studio's scripts where they are needed.
  this.timeout(180_000);

  const folder = workspaceFile('to run (here)').fsPath;
  const file = (...parts: string[]) => path.join(folder, ...parts);
  const manifest = file('project.toml');
  const program = (name: string) =>
    file('build', 'debug', 'bin', process.platform === 'win32' ? `${name}.exe` : name);
  const problems = (name: string) =>
    vscode.languages.getDiagnostics(vscode.Uri.file(file(name)));

  let api: Api;
  let ui: Api['ui'];
  let good: string;
  /** What the pickers offered, by their titles. */
  let offered: { title?: string; items: vscode.QuickPickItem[] }[];

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    await api.store.refresh();
    await api.store.select(manifest);
    good = fs.readFileSync(file('main.c'), 'utf8');
  });
  beforeEach(() => {
    offered = [];
    // The first entry of every picker: of the installs, the newest.
    api.ui.pick = (items, options) => {
      offered.push({ title: options.title, items });
      return Promise.resolve(items[0]);
    };
    api.ui.error = () => Promise.resolve(undefined);
    api.ui.confirm = () => Promise.reject(new Error('asked to stop a build'));
  });
  afterEach(() => {
    Object.assign(api.ui, ui);
    fs.writeFileSync(file('main.c'), good);
  });
  after(async () => {
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    // The other tests expect the first project.
    await api.store.select(api.store.manifests[0]);
  });

  const programOf = (task: vscode.Task) =>
    (task.definition as { program?: string }).program;

  /** Resolves once the next run task to start has ended, with its exit code. */
  function nextRun(): Promise<{ task: vscode.Task; code: number | undefined }> {
    return new Promise((resolve) => {
      let run: vscode.TaskExecution | undefined;
      let code: number | undefined;
      const listening = vscode.Disposable.from(
        vscode.tasks.onDidStartTask(({ execution }) => {
          if (programOf(execution.task)) {
            run ??= execution;
          }
        }),
        vscode.tasks.onDidEndTaskProcess(({ execution, exitCode }) => {
          if (execution === run) {
            code = exitCode;
          }
        }),
        vscode.tasks.onDidEndTask(({ execution }) => {
          if (execution === run) {
            listening.dispose();
            resolve({ task: execution.task, code });
          }
        }),
      );
    });
  }

  /**
   * Ends every task and these processes, and waits until VS Code lists no task.
   * It tells of a task late: what a test leaves behind, the next one is told of,
   * and it cannot tell by name or id, as all runs of a program share them.
   */
  async function endTasks(processes: number[]): Promise<void> {
    for (const pid of processes.filter(alive)) {
      process.kill(pid, 'SIGKILL');
    }
    // Again and again: a task that is only starting does not heed it.
    await eventually(() => {
      vscode.tasks.taskExecutions.forEach((execution) => execution.terminate());
      return vscode.tasks.taskExecutions.length === 0 && !processes.some(alive);
    });
    fs.rmSync(file('pid.txt'), { force: true });
  }

  /** The process of the program that was just started, as FOREVER says it. */
  async function programStarted(): Promise<number> {
    await eventually(() => fs.existsSync(file('pid.txt')));
    const pid = Number(fs.readFileSync(file('pid.txt'), 'utf8'));
    fs.rmSync(file('pid.txt'));
    return pid;
  }

  /** The programs that start running from now on. */
  function runs() {
    const started: string[] = [];
    const listening = vscode.tasks.onDidStartTask(({ execution }) => {
      const program = programOf(execution.task);
      if (program) {
        started.push(program);
      }
    });
    return { started, dispose: () => void listening.dispose() };
  }

  it('has Build as a build task, in the status bar and on the palette', async () => {
    const tasks = await vscode.tasks.fetchTasks({ type: 'forge' });
    assert.deepEqual(
      tasks.map(({ name, source, group }) => [name, source, group?.id]),
      [['build', 'forge', vscode.TaskGroup.Build.id]],
    );
    assert.equal(api.statusBar.build.command, 'forge.build');
    const extension = vscode.extensions.getExtension('bantunesfranco.forge-build');
    const { contributes } = extension?.packageJSON as {
      contributes: {
        menus: { commandPalette: { command: string; when: string }[] };
        configuration: { properties: Record<string, { scope: string; default: unknown }> };
      };
    };
    const when = (id: string) =>
      contributes.menus.commandPalette.find(({ command }) => command === id)?.when;
    assert.equal(when('forge.build'), 'forge.canSelect');
    assert.equal(when('forge.run'), 'forge.canSelect');
    assert.equal(when('forge.selectVisualStudio'), 'forge.onWindows && isWorkspaceTrusted');
    const setting = contributes.configuration.properties['forge.visualStudioPath'];
    assert.deepEqual([setting.scope, setting.default], ['machine', '']);
  });

  it('saves, builds, and puts what the compiler says in the Problems panel', async function () {
    await compiles(this, api);
    const document = await vscode.workspace.openTextDocument(file('main.c'));
    const edit = new vscode.WorkspaceEdit();
    edit.insert(document.uri, new vscode.Position(4, 0), '  int missing = nothing;\n');
    await vscode.workspace.applyEdit(edit);
    assert.equal(document.isDirty, true);

    assert.equal(await api.builds.build({ manifest }), false);
    assert.equal(document.isDirty, false);
    const [error, ...more] = problems('main.c').filter(
      ({ severity }) => severity === vscode.DiagnosticSeverity.Error,
    );
    assert.deepEqual(more, []);
    assert.equal(error.range.start.line, 4);
    assert.match(error.message, /nothing/);
    assert.equal(error.source, 'forge');
    // The manifest's own are another matter.
    assert.deepEqual(vscode.languages.getDiagnostics(vscode.Uri.file(manifest)), []);
    // Where several installs were offered, the choice is saved for the user.
    const picker = offered.find(({ title }) => title === 'Select Visual Studio');
    if (picker) {
      assert.ok(picker.items.length > 1);
      const config = vscode.workspace.getConfiguration('forge');
      assert.equal(config.inspect('visualStudioPath')?.globalValue, picker.items[0].detail);
    }

    fs.writeFileSync(file('main.c'), good);
    assert.equal(await api.builds.build({ manifest }), true);
    assert.deepEqual(problems('main.c'), []);
    assert.ok(fs.existsSync(program('hello')));
  });

  it('does not build what cannot be saved', async function () {
    await compiles(this, api);
    const document = await vscode.workspace.openTextDocument(file('main.c'));
    await vscode.window.showTextDocument(document);
    const edit = new vscode.WorkspaceEdit();
    edit.insert(document.uri, new vscode.Position(0, 0), '/* mine */\n');
    await vscode.workspace.applyEdit(edit);
    // Changed by someone else too, so VS Code will not write over it.
    fs.writeFileSync(file('main.c'), `${good}/* theirs, and longer */\n`);
    fs.rmSync(program('hello'), { force: true });
    try {
      assert.equal(await api.builds.build({ manifest }), false);
      assert.equal(document.isDirty, true);
      assert.equal(fs.existsSync(program('hello')), false);
    } finally {
      await vscode.commands.executeCommand('workbench.action.revertAndCloseActiveEditor');
    }
  });

  it('builds only the target of the row whose button is clicked', async function () {
    await compiles(this, api);
    fs.rmSync(file('build'), { recursive: true, force: true });
    const rows = (await api.sidebar.getChildren()) ?? [];
    const library = rows.flatMap((row) => row.children ?? []).find((row) => row.name === 'greet');
    assert.ok(library);
    assert.equal(await vscode.commands.executeCommand('forge.build', library), true);
    assert.ok(fs.readdirSync(file('build', 'debug', 'lib')).length > 0);
    assert.equal(fs.existsSync(program('hello')), false);
  });

  it('runs a program once it is built, and not after a failed build', async function () {
    await compiles(this, api);
    fs.rmSync(file('ran.txt'), { force: true });
    const ran = nextRun();
    await vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
    const { task, code } = await ran;
    assert.equal(code, 0);
    assert.ok(fs.existsSync(file('ran.txt')));
    // A process, not a shell, with the environment that the build had.
    assert.ok(task.execution instanceof vscode.ProcessExecution);
    assert.deepEqual(task.execution.args, ['-m', manifest, 'run', 'hello']);
    const env = await api.builds.host.environment(
      api.store.lastGood?.platform.compiler ?? '',
    );
    assert.equal(task.execution.options?.env?.INCLUDE, env?.INCLUDE);
    assert.equal(task.execution.options?.env?.ELECTRON_RUN_AS_NODE, undefined);

    fs.writeFileSync(file('main.c'), 'int main(void) { return nothing; }\n');
    const watched = runs();
    try {
      await vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
      assert.deepEqual(watched.started, []);
    } finally {
      watched.dispose();
    }
  });

  it('runs the chosen program from the palette, and asks if that is not one', async function () {
    await compiles(this, api);
    const watched = runs();
    try {
      // Two programs and the target "all": it asks, and a closed picker runs nothing.
      api.ui.pick = (items, options) => {
        offered.push({ title: options.title, items });
        return Promise.resolve(undefined);
      };
      await vscode.commands.executeCommand('forge.run');
      assert.deepEqual(
        offered.map(({ items }) => items.map(({ label }) => label)),
        [['hello', 'other']],
      );
      assert.deepEqual(watched.started, []);

      await api.store.setTarget(manifest, 'other');
      const ran = nextRun();
      await vscode.commands.executeCommand('forge.run');
      const { task, code } = await ran;
      assert.deepEqual([programOf(task), code], ['other', 0]);
      assert.equal(offered.length, 1);
    } finally {
      watched.dispose();
      await api.store.setTarget(manifest, null);
    }
  });

  it('asks before running a program that still runs, and stops it first', async function () {
    await compiles(this, api);
    const started: number[] = [];
    /** The process of the run that was just started. */
    const running = async () => {
      const pid = await programStarted();
      started.push(pid);
      return pid;
    };
    const run = () => vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
    const questions: string[] = [];
    const answer = (stop: boolean | (() => Promise<boolean>)) => {
      api.ui.confirm = (message, action) => {
        questions.push(`${message} [${action}]`);
        return typeof stop === 'function' ? stop() : Promise.resolve(stop);
      };
    };
    const tasks: string[] = [];
    const listening = vscode.tasks.onDidStartTask(({ execution }) =>
      tasks.push(execution.task.name),
    );
    const host = api.builds.host;
    const save = host.save.bind(host);
    try {
      fs.rmSync(file('pid.txt'), { force: true });
      fs.writeFileSync(file('main.c'), FOREVER);
      await run();
      const first = await running();
      // A plain build does not ask: confirm would reject.
      assert.equal(await api.builds.build({ manifest }), true);

      // It has to be linked again, which Windows cannot while it runs.
      fs.writeFileSync(file('main.c'), `${FOREVER}int more(void) { return 1; }\n`);
      tasks.length = 0;
      answer(false);
      await run();
      assert.deepEqual(questions, [
        'Forge is still running hello of torun. Stop it first? [Stop It]',
      ]);
      assert.deepEqual(tasks, []);
      assert.equal(alive(first), true);

      answer(true);
      let goneBeforeTheBuild: boolean | undefined;
      host.save = () => {
        goneBeforeTheBuild = !alive(first);
        return save();
      };
      await run();
      assert.equal(goneBeforeTheBuild, true);
      const second = await running();
      assert.equal(alive(first), false);
      assert.equal(alive(second), true);
      assert.equal(questions.length, 2);

      // It ends while the question is open: there is nothing left to stop.
      answer(async () => {
        process.kill(second);
        await eventually(
          () => !vscode.tasks.taskExecutions.some(({ task }) => programOf(task) === 'hello'),
        );
        return true;
      });
      await run();
      const third = await running();
      assert.equal(alive(third), true);
      assert.equal(questions.length, 3);
    } finally {
      host.save = save;
      listening.dispose();
      await endTasks(started);
    }
  });

  it('kills a program that ignores SIGHUP, and then runs it again', async function () {
    // Windows has no such signal.
    if (process.platform === 'win32') {
      this.skip();
    }
    await compiles(this, api);
    const limit = api.builds.stopLimit;
    const started: number[] = [];
    const errors: string[] = [];
    const run = async () => {
      await vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
    };
    try {
      fs.rmSync(file('pid.txt'), { force: true });
      assert.notEqual(DEAF, FOREVER);
      fs.writeFileSync(file('main.c'), DEAF);
      // How long it has to go by itself before it is killed.
      api.builds.stopLimit = 3_000;
      await run();
      started.push(await programStarted());
      api.ui.confirm = () => Promise.resolve(true);
      api.ui.error = (message) => Promise.resolve(void errors.push(message));
      await run();
      assert.deepEqual(errors, []);
      started.push(await programStarted());
      assert.deepEqual(started.map(alive), [false, true]);
    } finally {
      api.builds.stopLimit = limit;
      await endTasks(started);
    }
  });

  it('does not build while the program that it stopped is still there', async function () {
    await compiles(this, api);
    const wait = api.builds.processGone;
    /** Every start that VS Code tells of, of whichever execution. */
    const starts: { execution: vscode.TaskExecution; processId: number }[] = [];
    const listening = vscode.tasks.onDidStartTaskProcess((start) => starts.push(start));
    /** The program, and what VS Code says is the process of its run. */
    const started: number[] = [];
    const asked: number[] = [];
    const errors: string[] = [];
    const run = () => vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
    const host = api.builds.host;
    const save = host.save.bind(host);
    let saved = false;
    let watched: ReturnType<typeof runs> | undefined;
    try {
      fs.rmSync(file('pid.txt'), { force: true });
      fs.writeFileSync(file('main.c'), FOREVER);
      await run();
      started.push(await programStarted());
      const [tested, ...others] = vscode.tasks.taskExecutions.filter(
        ({ task }) => programOf(task) === 'hello',
      );
      assert.ok(tested);
      assert.deepEqual(others, []);
      api.ui.confirm = () => Promise.resolve(true);
      api.ui.error = (message) => Promise.resolve(void errors.push(message));
      // As if it had outlived being killed.
      api.builds.processGone = (pid) => {
        asked.push(pid);
        return Promise.resolve(false);
      };
      host.save = () => {
        saved = true;
        return save();
      };
      watched = runs();
      await run();
      // Only the process that the run task itself started.
      const processes = starts
        .filter(({ execution }) => execution === tested)
        .map(({ processId }) => processId);
      started.push(...processes);
      assert.equal(processes.length, 1);
      assert.deepEqual(asked, processes);
      assert.deepEqual(errors, [
        `hello of torun did not stop (process ${asked[0]}), so it was not built.`,
      ]);
      assert.equal(saved, false);
      assert.deepEqual(watched.started, []);
    } finally {
      api.builds.processGone = wait;
      host.save = save;
      listening.dispose();
      watched?.dispose();
      await endTasks(started);
    }
  });

  it('asks before a second build of a project, and stops the first', async function () {
    await compiles(this, api);
    const first = hold(api, manifest);
    const questions: string[] = [];
    let answer = false;
    api.ui.confirm = (message) => {
      questions.push(message);
      return Promise.resolve(answer);
    };
    assert.equal(await api.builds.build({ manifest }), false);
    assert.equal(first.stopped(), false);
    assert.match(questions[0], /a build of torun/);

    answer = true;
    assert.equal(await api.builds.build({ manifest }), true);
    assert.equal(first.stopped(), true);
    assert.equal(questions.length, 2);
  });

  it('stops a build whose task is terminated', async () => {
    const first = hold(api, manifest);
    // Never answered, so the second one stays in its terminal.
    const asked = new Promise<void>((resolve) => {
      api.ui.confirm = () => {
        resolve();
        return new Promise<boolean>(() => {});
      };
    });
    const started = new Promise<vscode.TaskExecution>((resolve) => {
      const listening = vscode.tasks.onDidStartTask(({ execution }) => {
        listening.dispose();
        resolve(execution);
      });
    });
    const second = api.builds.build({ manifest });
    await asked;
    (await started).terminate();
    assert.equal(await second, false);
    assert.equal(first.stopped(), false);
    first.release();
    await first.done;
  });

  it('says why Visual Studio cannot be loaded, and builds nothing', async function () {
    await compiles(this, api);
    const needed =
      (await api.builds.host.environment(api.store.lastGood?.platform.compiler ?? '')) !==
      undefined;
    if (!needed) {
      this.skip();
    }
    const config = () => vscode.workspace.getConfiguration('forge');
    const before = config().inspect<string>('visualStudioPath')?.globalValue;
    const set = (value: string | undefined) =>
      config().update('visualStudioPath', value, vscode.ConfigurationTarget.Global);
    const shown: string[][] = [];
    api.ui.error = (...message) => Promise.resolve(void shown.push(message));
    fs.rmSync(program('hello'), { force: true });
    try {
      await set(file('no Visual Studio here'));
      assert.equal(await api.builds.build({ manifest }), false);
    } finally {
      await set(before);
    }
    const [[message, ...buttons]] = shown;
    assert.match(message, /vcvarsall\.bat.*forge\.visualStudioPath/);
    assert.deepEqual(buttons, ['Open Setting', 'Show Output']);
    assert.equal(fs.existsSync(program('hello')), false);
  });
});
