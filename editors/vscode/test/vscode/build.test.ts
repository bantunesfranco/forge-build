import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { setTimeout } from 'node:timers/promises';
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

  /** A second project of the workspace, for two at once. */
  const other = workspaceFile('options', 'project.toml').fsPath;

  let api: Api;
  let ui: Api['ui'];
  let channel: Api['builds']['channel'];
  let good: string;
  /** What the pickers offered, by their titles. */
  let offered: { title?: string; items: vscode.QuickPickItem[] }[];

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    channel = { ...api.builds.channel };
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
    Object.assign(api.builds.channel, channel);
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

  /** What the builds from now on write into their channel, and do with it. */
  function written() {
    const seen = { text: '', cleared: 0, shown: [] as boolean[] };
    api.builds.channel.append = (text) => (seen.text += text);
    api.builds.channel.clear = () => {
      seen.cleared++;
      seen.text = '';
    };
    api.builds.channel.show = (preserveFocus) => void seen.shown.push(preserveFocus);
    return seen;
  }

  /**
   * The progress notifications from now on: their titles, and what clicking
   * Cancel in the last of them does.
   */
  function notifications() {
    const seen = { titles: [] as string[], cancel: () => {} };
    const show = ui.progress.bind(ui);
    api.ui.progress = (title, task) => {
      seen.titles.push(title);
      return show(title, (token) => {
        const stop = new vscode.CancellationTokenSource();
        token.onCancellationRequested(() => stop.cancel());
        seen.cancel = () => stop.cancel();
        return task(stop.token);
      });
    };
    return seen;
  }

  const buildTask = async () => {
    const [task, ...more] = await vscode.tasks.fetchTasks({ type: 'forge' });
    assert.deepEqual(more, []);
    return task;
  };

  /** Runs the task, and gives its exit code once VS Code no longer lists it. */
  async function exitCode(task: vscode.Task): Promise<number | undefined> {
    const exits = new Map<vscode.TaskExecution, number | undefined>();
    const listening = vscode.tasks.onDidEndTaskProcess(({ execution, exitCode }) =>
      exits.set(execution, exitCode),
    );
    try {
      const execution = await vscode.tasks.executeTask(task);
      await eventually(
        () => exits.has(execution) && vscode.tasks.taskExecutions.length === 0,
      );
      return exits.get(execution);
    } finally {
      listening.dispose();
    }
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
    // It may still hold what an earlier test saved, until VS Code reads it again.
    await vscode.commands.executeCommand('workbench.action.files.revert');
    assert.equal(document.getText(), good);
    const edit = new vscode.WorkspaceEdit();
    edit.insert(document.uri, new vscode.Position(0, 0), '/* mine */\n');
    await vscode.workspace.applyEdit(edit);
    // Changed by someone else too, so VS Code will not write over it.
    fs.writeFileSync(file('main.c'), `${good}/* theirs, and longer */\n`);
    fs.rmSync(program('hello'), { force: true });
    const output = written();
    try {
      assert.equal(await api.builds.build({ manifest }), false);
      assert.equal(output.text, 'not every file could be saved\n');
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
    const task = await buildTask();
    const first = hold(api, manifest);
    // Never answered, so the second one waits for the answer.
    const asked = new Promise<void>((resolve) => {
      api.ui.confirm = () => {
        resolve();
        return new Promise<boolean>(() => {});
      };
    });
    const host = api.builds.host;
    const save = host.save.bind(host);
    let saves = 0;
    host.save = () => {
      saves++;
      return save();
    };
    try {
      const execution = await vscode.tasks.executeTask(task);
      await asked;
      execution.terminate();
      await eventually(() => vscode.tasks.taskExecutions.length === 0);
      assert.equal(first.stopped(), false);
      first.release();
      await first.done;
      // It does not get the project after all.
      await setTimeout(1000);
      assert.equal(saves, 0);
    } finally {
      host.save = save;
      first.release();
    }
  });

  it('builds into the Forge Build channel, without a task or a terminal', async function () {
    await compiles(this, api);
    // What the compiler quotes of it has a colour's escape codes.
    fs.writeFileSync(file('main.c'), `#pragma message("\\x1b[31mred\\x1b[0m")\n${good}`);
    fs.rmSync(file('build'), { recursive: true, force: true });
    const output = written();
    const shown = notifications();
    const terminals = vscode.window.terminals;
    let tasks = 0;
    const listening = vscode.tasks.onDidStartTask(() => tasks++);
    try {
      const rows = (await api.sidebar.getChildren()) ?? [];
      const row = rows.flatMap((one) => one.children ?? []).find((one) => one.name === 'hello');
      assert.equal(await vscode.commands.executeCommand('forge.build', row), true);
      assert.deepEqual([output.cleared, output.shown], [1, [true]]);
      assert.match(output.text, /^\$ .*build hello --interrupt-on-stdin-close\n/);
      assert.match(output.text, /red/);
      assert.equal(output.text.includes('\x1b'), false, output.text);
      assert.match(output.text, /\nBuild succeeded\.\n$/);
      assert.deepEqual(shown.titles, ['Building hello of torun']);

      fs.writeFileSync(file('main.c'), 'int main(void) { return nothing; }\n');
      assert.equal(await api.builds.build({ manifest }), false);
      assert.equal(output.cleared, 2);
      assert.match(output.text, /nothing/);
      assert.match(output.text, /\nBuild failed: forge exited with code 1\.\n$/);

      assert.equal(tasks, 0);
      assert.deepEqual(vscode.window.terminals, terminals);
    } finally {
      listening.dispose();
    }
  });

  it('shows the output in the Output tab', async function () {
    await compiles(this, api);
    assert.equal(await api.builds.build({ manifest }), true);
    // VS Code reads what a channel got into a document, a little later.
    await eventually(() =>
      vscode.workspace.textDocuments.some(
        (one) =>
          one.uri.scheme === 'output' &&
          decodeURIComponent(one.uri.toString()).includes('Forge Build') &&
          one.getText().includes('Build succeeded.'),
      ),
    );
  });

  it('stops forge when the notification is cancelled, and runs nothing', async function () {
    await compiles(this, api);
    fs.rmSync(file('build'), { recursive: true, force: true });
    const output = written();
    const shown = notifications();
    const append = api.builds.channel.append.bind(api.builds.channel);
    // As soon as forge is started.
    api.builds.channel.append = (text) => {
      append(text);
      if (text.startsWith('$ ')) {
        shown.cancel();
      }
    };
    const watched = runs();
    try {
      await vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
      assert.match(output.text, /\nBuild interrupted: kept 0 finished task\(s\)\n/);
      assert.match(output.text, /\nBuild stopped\.\n$/);
      assert.deepEqual(shown.titles, ['Building hello of torun']);
      assert.deepEqual(watched.started, []);
      assert.equal(fs.existsSync(program('hello')), false);
    } finally {
      watched.dispose();
    }
  });

  it('gives forge\'s exit code as a task, and leaves no terminals behind', async function () {
    await compiles(this, api);
    const task = await buildTask();
    assert.equal(task.presentationOptions.reveal, vscode.TaskRevealKind.Never);
    const output = written();
    const shown = notifications();
    const before = vscode.window.terminals;
    assert.equal(await exitCode(task), 0);
    assert.match(output.text, /^\$ .*\n[^]*\nBuild succeeded\.\n$/);
    fs.writeFileSync(file('main.c'), 'int main(void) { return nothing; }\n');
    assert.equal(await exitCode(task), 1);
    assert.match(output.text, /\nBuild failed: forge exited with code 1\.\n$/);
    fs.writeFileSync(file('main.c'), good);
    assert.equal(await exitCode(task), 0);
    assert.equal(output.cleared, 3);
    assert.deepEqual(shown.titles, Array(3).fill('Building torun'));
    // VS Code tells of a closed terminal late.
    await setTimeout(2000);
    const left = vscode.window.terminals.filter((one) => !before.includes(one));
    assert.ok(left.length <= 1, `${left.length} terminals are left`);
  });

  it('says whose line is whose while two projects build at once', async function () {
    await compiles(this, api);
    const output = written();
    const shown = notifications();
    const host = api.builds.host;
    const save = host.save.bind(host);
    let release!: () => void;
    const both = new Promise<void>((resolve) => (release = resolve));
    let saves = 0;
    // Neither goes on before the other has started.
    host.save = async () => {
      if (++saves === 2) {
        release();
      }
      await both;
      return save();
    };
    try {
      assert.deepEqual(
        await Promise.all([
          api.builds.build({ manifest }),
          api.builds.build({ manifest: other }),
        ]),
        [true, true],
      );
      assert.equal(output.cleared, 1);
      assert.deepEqual([...shown.titles].sort(), ['Building options', 'Building torun']);
      const lines = output.text.trimEnd().split('\n');
      for (const line of lines) {
        assert.match(line, /^\[(torun|options)\] /);
      }
      for (const [name, its] of [
        ['torun', manifest],
        ['options', other],
      ]) {
        const own = lines.filter((line) => line.startsWith(`[${name}] `));
        assert.ok(own[0].startsWith(`[${name}] $ `) && own[0].includes(its), own[0]);
        assert.equal(own.at(-1), `[${name}] Build succeeded.`);
      }
    } finally {
      host.save = save;
      release();
    }
  });

  it('asks again about a program that was started while the build waited', async function () {
    await compiles(this, api);
    const host = api.builds.host;
    const save = host.save.bind(host);
    const run = () => vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
    const started: number[] = [];
    fs.rmSync(file('pid.txt'), { force: true });
    fs.writeFileSync(file('main.c'), FOREVER);
    try {
      for (const stop of [false, true]) {
        let release!: () => void;
        const gate = new Promise<void>((resolve) => (release = resolve));
        let saves = 0;
        let goneBeforeItsBuild: boolean | undefined;
        host.save = async () => {
          if (++saves === 1) {
            await gate;
          } else {
            goneBeforeItsBuild = !alive(started[0]);
          }
          return save();
        };
        const questions: string[] = [];
        api.ui.confirm = async (message) => {
          questions.push(message);
          if (questions.length > 1) {
            return stop;
          }
          // The first run builds and starts its program while this is open.
          release();
          started.push(await programStarted());
          return true;
        };
        const first = run();
        await eventually(() => saves === 1);
        await run();
        await first;
        assert.deepEqual(questions, [
          'Forge is still running a build of torun. Stop it first?',
          'Forge is still running hello of torun. Stop it first?',
        ]);
        if (stop) {
          assert.equal(saves, 2);
          assert.equal(goneBeforeItsBuild, true);
          started.push(await programStarted());
          assert.deepEqual(started.map(alive), [false, true]);
        } else {
          assert.equal(saves, 1);
          assert.deepEqual(started.map(alive), [true]);
        }
        await endTasks(started);
        started.length = 0;
      }
    } finally {
      host.save = save;
      await endTasks(started);
    }
  });

  it('asks anew about a run that took the place of the one it asked about', async function () {
    await compiles(this, api);
    const run = () => vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
    const started: number[] = [];
    fs.rmSync(file('pid.txt'), { force: true });
    fs.writeFileSync(file('main.c'), FOREVER);
    try {
      await run();
      started.push(await programStarted());
      let questions = 0;
      api.ui.confirm = async () => {
        if (++questions > 1) {
          return false;
        }
        const [{ task }] = vscode.tasks.taskExecutions;
        await endTasks(started);
        await vscode.tasks.executeTask(task);
        started.push(await programStarted());
        return true;
      };
      await run();
      assert.equal(questions, 2);
      assert.deepEqual(started.map(alive), [false, true]);
    } finally {
      await endTasks(started);
    }
  });

  it('runs a program in the profile that it was built in', async function () {
    await compiles(this, api);
    const { profile } = api.store.state(manifest);
    const args: string[][] = [];
    const ended = nextRun();
    const listening = vscode.tasks.onDidStartTask(({ execution: { task } }) => {
      if (programOf(task) && task.execution instanceof vscode.ProcessExecution) {
        args.push(task.execution.args);
      }
    });
    const chosen: Promise<void>[] = [];
    // Another is chosen as soon as forge builds.
    api.builds.channel.append = (text) => {
      if (text.startsWith('$ ')) {
        chosen.push(api.store.setProfile(manifest, 'release'));
      }
    };
    try {
      await vscode.commands.executeCommand('forge.run', { manifest, name: 'hello' });
      await ended;
      assert.equal(chosen.length, 1);
      assert.equal(api.store.state(manifest).profile, 'release');
      assert.deepEqual(args, [['-m', manifest, 'run', 'hello']]);
    } finally {
      listening.dispose();
      await Promise.all(chosen);
      await api.store.setProfile(manifest, profile);
    }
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
