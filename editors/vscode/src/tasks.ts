// Build as a VS Code task with a terminal of its own making, Run as a process in
// a real one, and the Problems panel. What a build does is in build.ts.
import * as path from 'node:path';
import * as vscode from 'vscode';
import { buildProject, forgeArgs, type BuildHost } from './build';
import type { Place, Problem } from './compilerOutput';
import { forgePath } from './forge';
import { Operations, Stopper, type StopToken } from './operations';
import { LIMIT_MS, ensureGone, stopTask } from './processes';
import type { ProjectStore } from './projects';
import { programChoices, programToRun, projectName } from './selection';
import type { Ui } from './sidebar';
import { crlf, plain } from './text';
import { Cancelled, VisualStudio, VisualStudioError, changedEnv, type Install } from './visualStudio';

/** The task type in package.json. */
const TYPE = 'forge';

/** What `tasks.json` may say, and what the extension's own tasks do. */
interface Definition extends vscode.TaskDefinition {
  /** Of the project, else the current one. */
  manifest?: string;
  /** What to build, else the chosen target. */
  target?: string;
  /** Set on a run task: the program. */
  program?: string;
  /** Tells the builds asked for apart, so that VS Code takes none for another. */
  request?: number;
}

/** A project, and in it a library or program; a row of the sidebar is one. */
export interface BuildTarget {
  manifest: string;
  /** Without it, the chosen target. */
  name?: string;
}

export interface Builds {
  /** One operation at a time for each project, by its manifest. */
  operations: Operations;
  /** For `prepare`: saving, loading and the environment. */
  host: BuildHost;
  /** Asks whether to stop `running` for what is asked of the project now. */
  confirmStop(manifest: string): (running: string) => PromiseLike<boolean>;
  /** Says why something was not done, in a notification where it helps. */
  report(error: unknown): string;
  /** Shows these as the project's problems, instead of those it had. */
  publish(manifest: string, problems: readonly Problem[]): void;
  /** Resolves with whether the build succeeded. */
  build(target: BuildTarget): Promise<boolean>;
  /** Builds a program and, if that succeeds, runs it in a terminal. */
  run(target?: BuildTarget): Promise<void>;
  /** `ensureGone`, for the process of a run that was stopped. */
  processGone: (pid: number) => Promise<boolean>;
  /** How long stopping a run waits, each time it waits. */
  stopLimit: number;
}

export interface Tasks {
  store: ProjectStore;
  output: vscode.OutputChannel;
  ui: Ui;
}

export function showTasks(
  context: vscode.ExtensionContext,
  { store, output, ui }: Tasks,
): Builds {
  const operations = new Operations();
  const config = () => vscode.workspace.getConfiguration('forge');
  const visualStudio = new VisualStudio({
    setting: () => config().get<string>('visualStudioPath'),
    save: (folder) =>
      config().update('visualStudioPath', folder, vscode.ConfigurationTarget.Global),
    pick: async (installs: Install[]) => {
      const items = installs.map((install) => ({
        label: plain(install.name),
        description: plain(install.version),
        detail: plain(install.folder),
        install,
      }));
      const options = { title: 'Select Visual Studio', ignoreFocusOut: true };
      return (await ui.pick(items, options))?.install;
    },
    log: (text) => output.appendLine(text),
  });
  const host: BuildHost = {
    trusted: () => vscode.workspace.isTrusted,
    save: saveFiles,
    read: async (manifest) => {
      await store.load(manifest);
      return store.state(manifest);
    },
    environment: (compiler) => visualStudio.visualStudioEnv(compiler),
  };

  const nameOf = (manifest: string) => projectName(store.state(manifest));
  const confirmStop = (manifest: string) => (running: string) =>
    ui.confirm(
      plain(`Forge is still running ${running} of ${nameOf(manifest)}. Stop it first?`),
      'Stop It',
    );

  /** Says why something was not done, in a notification where it helps. */
  function report(error: unknown): string {
    const message = error instanceof Error ? error.message : String(error);
    if (error instanceof VisualStudioError) {
      void ui.error(plain(message), 'Open Setting', 'Show Output').then((choice) => {
        if (choice === 'Open Setting') {
          void vscode.commands.executeCommand(
            'workbench.action.openSettings',
            'forge.visualStudioPath',
          );
        } else if (choice === 'Show Output') {
          output.show(true);
        }
      });
    }
    return message;
  }

  const collections = new Map<string, vscode.DiagnosticCollection>();

  /** `problems` only grows during a build, and is empty at its start. */
  function publish(manifest: string, problems: readonly Problem[]): void {
    let collection = collections.get(manifest);
    if (!collection) {
      collection = vscode.languages.createDiagnosticCollection('forge-build');
      collections.set(manifest, collection);
      context.subscriptions.push(collection);
    }
    if (problems.length === 0) {
      collection.clear();
    } else {
      collection.set(
        problems.map((problem) => [vscode.Uri.file(problem.file), [diagnostic(problem)]]),
      );
    }
  }

  /** For what may be asked before the first search of the workspace has ended. */
  async function searched(): Promise<void> {
    if (!store.searched) {
      await store.refresh();
    }
  }

  /** The job of one build task: what its terminal shows, and its exit code. */
  async function buildInTerminal(
    manifest: string | undefined,
    target: string | undefined,
    write: (text: string) => void,
    token: StopToken,
  ): Promise<number> {
    const say = (line: string) => write(`${line}\n`);
    try {
      // Nothing may escape: the terminal waits for the exit code.
      await searched();
      const project = manifest ?? store.current?.manifest;
      if (project === undefined) {
        say('There is no forge project in this workspace.');
        return 1;
      }
      const code = await operations.run(
        project,
        { what: 'a build', confirm: confirmStop(project), token },
        (stop) =>
          buildProject(
            host,
            project,
            target,
            { text: write, problems: (all) => publish(project, all) },
            stop,
          ),
      );
      if (code === undefined) {
        say('Not built.');
      }
      return code ?? 1;
    } catch (error) {
      const why = report(error);
      say(error instanceof Cancelled ? `Not built: ${why}.` : why);
      return 1;
    }
  }

  function buildTask(
    definition: Definition,
    scope: vscode.Task['scope'],
    name: string,
    done: (code: number) => void = () => {},
  ): vscode.Task {
    // A relative manifest of tasks.json is one of its folder. Through a Uri, so
    // that it is written as the other manifests are.
    const folder = typeof scope === 'object' ? scope.uri.fsPath : '';
    const manifest =
      definition.manifest === undefined
        ? undefined
        : vscode.Uri.file(path.resolve(folder, definition.manifest)).fsPath;
    const task = new vscode.Task(
      definition,
      scope ?? vscode.TaskScope.Workspace,
      name,
      TYPE,
      new vscode.CustomExecution(() =>
        Promise.resolve(
          terminal(
            (write, token) => buildInTerminal(manifest, definition.target, write, token),
            done,
          ),
        ),
      ),
    );
    task.group = vscode.TaskGroup.Build;
    task.presentationOptions = { clear: true };
    task.problemMatchers = [];
    return task;
  }

  const scopeOf = (manifest: string) =>
    vscode.workspace.getWorkspaceFolder(vscode.Uri.file(manifest)) ??
    vscode.TaskScope.Workspace;

  /**
   * With several projects, a task's name says which it is of. VS Code lists it
   * in pickers.
   */
  const taskName = (manifest: string, what: string) =>
    plain(store.manifests.length > 1 ? `${what} (${nameOf(manifest)})` : what);

  /**
   * What VS Code said of the process of each run task: forge, or what became of
   * it. It may have no id to say.
   */
  const processes = new WeakMap<vscode.TaskExecution, { processId: number | undefined }>();

  /** The task that still runs the program `name` of the project. */
  const runOf = (manifest: string, name: string) =>
    vscode.tasks.taskExecutions.find(({ task }) => {
      const definition = task.definition as Definition;
      return (
        definition.type === TYPE &&
        definition.manifest === manifest &&
        definition.program === name
      );
    });

  /**
   * Before a program is run again: while it runs, Windows cannot link it, and
   * elsewhere VS Code would ask in its own words, after the build. `false` if it
   * is not to go on.
   */
  async function stopRun(manifest: string, name: string): Promise<boolean> {
    if (!runOf(manifest, name)) {
      return true;
    }
    if (!(await confirmStop(manifest)(name))) {
      return false;
    }
    // It may have ended while the question was open.
    const execution = runOf(manifest, name);
    if (!execution) {
      return true;
    }
    const left = await stopTask(
      {
        running: () => runOf(manifest, name) !== undefined,
        started: () => processes.get(execution),
        terminate: () => execution.terminate(),
        onChange: (listener) =>
          vscode.Disposable.from(
            vscode.tasks.onDidStartTaskProcess(listener),
            vscode.tasks.onDidEndTask(listener),
          ),
      },
      { limit: builds.stopLimit, processGone: (pid) => builds.processGone(pid) },
    );
    if (left) {
      const process = left.pid === undefined ? '' : ` (process ${left.pid})`;
      const why = `${name} of ${nameOf(manifest)} did not stop${process}`;
      void ui.error(plain(`${why}, so it was not built.`));
      return false;
    }
    return true;
  }

  let requests = 0;

  function build({ manifest, name }: BuildTarget): Promise<boolean> {
    if (!vscode.workspace.isTrusted) {
      return Promise.resolve(false);
    }
    const request = ++requests;
    const definition: Definition = {
      type: TYPE,
      manifest,
      ...(name !== undefined && { target: name }),
      request,
    };
    return new Promise((resolve) => {
      const finish = (succeeded: boolean) => {
        listening.dispose();
        resolve(succeeded);
      };
      // It can also end without its terminal ever having run.
      const listening = vscode.tasks.onDidEndTask(({ execution }) => {
        if (execution.task.definition.request === request) {
          finish(false);
        }
      });
      const task = buildTask(
        definition,
        scopeOf(manifest),
        taskName(manifest, name === undefined ? 'build' : `build ${name}`),
        (code) => finish(code === 0),
      );
      vscode.tasks.executeTask(task).then(undefined, (error: unknown) => {
        void ui.error(plain(report(error)));
        finish(false);
      });
    });
  }

  async function run(target?: BuildTarget): Promise<void> {
    const manifest = target?.manifest ?? store.current?.manifest;
    if (!vscode.workspace.isTrusted || manifest === undefined) {
      return;
    }
    try {
      let name = target?.name;
      if (name === undefined) {
        if (!store.state(manifest).lastGood) {
          await store.load(manifest);
        }
        const state = store.state(manifest);
        name = programToRun(state);
        if (name === undefined) {
          const programs = programChoices(state);
          if (programs.length === 0) {
            void ui.error(plain(`${nameOf(manifest)} has no program to run`));
            return;
          }
          name = (await ui.pick(programs, { title: 'Run' }))?.value;
        }
      }
      if (
        name === undefined ||
        !(await stopRun(manifest, name)) ||
        !(await build({ manifest, name }))
      ) {
        return;
      }
      const state = store.state(manifest);
      const env = await host.environment(state.lastGood?.platform.compiler ?? '');
      const task = new vscode.Task(
        { type: TYPE, manifest, program: name } satisfies Definition,
        scopeOf(manifest),
        taskName(manifest, `run ${name}`),
        TYPE,
        // No shell: the program's input and Ctrl-C are its own.
        new vscode.ProcessExecution(forgePath(), forgeArgs(state, 'run', name), {
          cwd: path.dirname(manifest),
          // VS Code adds these to what its terminals have anyway.
          env: env && changedEnv(env, process.env),
        }),
      );
      task.presentationOptions = {
        panel: vscode.TaskPanelKind.Dedicated,
        focus: true,
        clear: true,
      };
      task.problemMatchers = [];
      await vscode.tasks.executeTask(task);
    } catch (error) {
      const why = report(error);
      // A Visual Studio error has its own notification.
      if (!(error instanceof Cancelled || error instanceof VisualStudioError)) {
        void ui.error(plain(why));
      }
    }
  }

  /** What a command is about: the row whose button it is, else the current project. */
  const targetOf = (row?: BuildTarget): BuildTarget | undefined => {
    const manifest = row?.manifest ?? store.current?.manifest;
    return manifest === undefined ? undefined : { manifest, name: row?.name };
  };

  void vscode.commands.executeCommand(
    'setContext',
    'forge.onWindows',
    process.platform === 'win32',
  );
  context.subscriptions.push(
    // What a project that is gone was told of by its compiler is stale.
    store.onDidDrop((manifest) => collections.get(manifest)?.clear()),
    vscode.tasks.onDidStartTaskProcess(({ execution, processId }) => {
      const { type, program } = execution.task.definition as Definition;
      if (type === TYPE && program !== undefined) {
        processes.set(execution, { processId });
      }
    }),
    vscode.tasks.registerTaskProvider(TYPE, {
      provideTasks: async () => {
        if (!vscode.workspace.isTrusted) {
          return [];
        }
        await searched();
        return store.current
          ? [buildTask({ type: TYPE }, vscode.TaskScope.Workspace, 'build')]
          : [];
      },
      // A task of tasks.json.
      resolveTask: (task) => {
        const definition = task.definition as Definition;
        return definition.program === undefined
          ? buildTask(definition, task.scope, task.name)
          : undefined;
      },
    }),
    vscode.commands.registerCommand('forge.build', (row?: BuildTarget) => {
      const target = targetOf(row);
      return target ? build(target) : false;
    }),
    vscode.commands.registerCommand('forge.run', (row?: BuildTarget) => run(targetOf(row))),
    vscode.commands.registerCommand('forge.selectVisualStudio', () =>
      visualStudio.select().catch((error: unknown) => {
        const why = report(error);
        if (!(error instanceof VisualStudioError)) {
          void ui.error(plain(why));
        }
      }),
    ),
  );

  const builds: Builds = {
    operations,
    host,
    confirmStop,
    report,
    publish,
    build,
    run,
    processGone: (pid) => ensureGone(pid, { limit: builds.stopLimit }),
    stopLimit: LIMIT_MS,
  };
  return builds;
}

/** Saves every changed file; `false` if one could not be saved. */
async function saveFiles(): Promise<boolean> {
  // Not untitled files, which would ask for a name and are no part of a project.
  if (!(await vscode.workspace.saveAll(false))) {
    return false;
  }
  // That saves what editors show. A file that an extension changed has none yet.
  const left = vscode.workspace.textDocuments.filter((one) => one.isDirty && !one.isUntitled);
  const saved = await Promise.all(left.map((one) => one.save()));
  return saved.every(Boolean);
}

/** A problem as the Problems panel takes it. */
function diagnostic({ severity, message, code, related, ...place }: Problem): vscode.Diagnostic {
  const found = new vscode.Diagnostic(
    rangeOf(place),
    message,
    severity === 'error'
      ? vscode.DiagnosticSeverity.Error
      : vscode.DiagnosticSeverity.Warning,
  );
  found.source = 'forge';
  found.code = code;
  found.relatedInformation = related.map(
    (note) =>
      new vscode.DiagnosticRelatedInformation(
        new vscode.Location(vscode.Uri.file(note.file), rangeOf(note)),
        note.message,
      ),
  );
  return found;
}

/** The word at the column, which VS Code finds, else the whole line. */
function rangeOf({ line, column }: Place): vscode.Range {
  const row = Math.max(line - 1, 0);
  const start = Math.max((column ?? 1) - 1, 0);
  return new vscode.Range(row, start, row, column === null ? Number.MAX_SAFE_INTEGER : start);
}

/**
 * The terminal of a build task. Closing it, ending the task or Ctrl+C stops the
 * job; `done` gets its exit code.
 */
function terminal(
  job: (write: (text: string) => void, token: StopToken) => Promise<number>,
  done: (code: number) => void,
): vscode.Pseudoterminal {
  const written = new vscode.EventEmitter<string>();
  const closed = new vscode.EventEmitter<number>();
  const stop = new Stopper();
  let opened = false;
  return {
    onDidWrite: written.event,
    onDidClose: closed.event,
    open: () => {
      opened = true;
      const write = (text: string) => written.fire(crlf(text));
      void job(write, stop).then((code) => {
        done(code);
        closed.fire(code);
      });
    },
    close: () => {
      stop.cancel();
      if (!opened) {
        done(130);
      }
    },
    handleInput: (data) => {
      if (data === '\x03') {
        stop.cancel();
      }
    },
  };
}
