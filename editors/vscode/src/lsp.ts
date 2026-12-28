// Runs forge-lsp for the manifests that are open, and says when it cannot. The
// client of the protocol is Microsoft's, which is loaded only once one is run.
// What the server says of a manifest also decides what of forge's shows there.
import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import type { HandleDiagnosticsSignature, LanguageClient } from 'vscode-languageclient/node';
import { ForgeStartError, findForge } from './forge';
import {
  LspMissing,
  besideForge,
  findLsp,
  runnable,
  versionsDiffer,
  watchProgram,
  type ForgeAnswer,
} from './lspProgram';
import { RESTARTS, Servers, endProcess, spawnServer, type Server } from './lspServers';
import { isServed, type ManifestProblems } from './problems';
import { debounce, type ProjectStore } from './projects';
import type { Ui } from './sidebar';
import { isOpen, manifestsOf, servedDocument, type ForgeAnswers } from './workspace';

type Library = typeof import('vscode-languageclient/node');

const INSTALL = 'https://github.com/bantunesfranco/forge-build#install';
const OFF = 'Completion and hover for project.toml are off';
/** How long changed settings have to stay: a path is typed letter by letter. */
const SETTLE_MS = 1_000;
/** A forge that cannot say what a project is, which the sidebar already says. */
const NO_FORGE: readonly ForgeAnswer['problem'][] = ['missing', 'old', 'olderFormat'];

export interface LanguageServer {
  /** The one that runs, for the tests. */
  readonly running:
    | {
        /** The forge-lsp that is installed, and what runs: on Windows a copy. */
        program: string;
        command: string;
        version: string | undefined;
        pid: number | undefined;
      }
    | undefined;
  /** Ends it, for good. */
  dispose(): Promise<void>;
}

interface Host {
  /** The `Forge` channel. */
  output: vscode.OutputChannel;
  ui: Ui;
  forge: ForgeAnswers;
  store: ProjectStore;
  problems: ManifestProblems;
}

/** What the connection to a server hears of manifests. */
interface Listener {
  /** What the server says of a manifest now; returns what of that to show. */
  said(uri: vscode.Uri, diagnostics: vscode.Diagnostic[]): vscode.Diagnostic[];
  /** It has ended, and what it said with it. */
  gone(): void;
}

export function showLanguageServer(
  context: vscode.ExtensionContext,
  { output, ui, forge: answers, store, problems }: Host,
): LanguageServer {
  const storage = context.globalStorageUri.fsPath;
  const config = () => vscode.workspace.getConfiguration('forge');
  const log = (text: string) => output.appendLine(`forge-lsp: ${text}`);
  /** Whether a manifest was open, so that there is something to restart for. */
  let wanted = false;
  let disposed = false;
  let watchers: { dispose(): void }[] = [];
  /** The kinds of message that this window has had. */
  const shown = new Set<string>();
  /** The forge of the last search, and how many searches there were. */
  let search = { forge: '', number: 0 };

  const unwatch = () => {
    watchers.forEach((watcher) => watcher.dispose());
    watchers = [];
  };
  /** Restarts the server when one of `files` is updated. */
  const watch = (...files: string[]) => {
    if (!disposed) {
      watchers = [...new Set(files)].map((file) => watchProgram(file, () => void restart()));
    }
  };

  /** As with forge's own: with no tab, only for a manifest of the workspace. */
  const ofInterest = (uri: vscode.Uri) =>
    isOpen(uri.fsPath) ||
    (fs.existsSync(uri.fsPath) && vscode.workspace.getWorkspaceFolder(uri) !== undefined);

  const listener: Listener = {
    said: (uri, diagnostics) => {
      const shown = ofInterest(uri) ? diagnostics : [];
      problems.serverSaid(
        uri.fsPath,
        // Of one that it has closed, forge's are all there is.
        servedDocument(uri.fsPath) &&
          shown.map(({ range, message }) => ({ line: range.start.line, message })),
      );
      return shown;
    },
    gone: () => problems.serverGone(),
  };

  const servers = new Servers<Connection>(
    async (closed) => {
      unwatch();
      let forge: string;
      try {
        forge = findForge(config().get<string>('path'));
      } catch (error) {
        if (error instanceof ForgeStartError) {
          return undefined;
        }
        throw error;
      }
      search = { forge, number: search.number + 1 };
      const setting = config().get<string>('lspPath')?.trim() ?? '';
      let program: string;
      try {
        program = findLsp(setting, forge);
      } catch (error) {
        // Where one would be found, once it is installed.
        const expected = setting ? [setting].filter((file) => path.isAbsolute(file)) : besideForge(forge);
        watch(forge, ...expected);
        throw error;
      }
      // Before it is copied, so that no update goes unseen.
      watch(forge, program);
      const command = await runnable(program, storage);
      return new Connection(program, command, forge, closed, output, listener);
    },
    {
      started: (server) => {
        log(`${server.program} runs, version ${server.version ?? 'unknown'}`);
        compare();
      },
      notFound: (error) => {
        log(reason(error));
        if (error instanceof LspMissing) {
          void missing(error);
        } else {
          notRunning('it cannot be run');
        }
      },
      failed: (server, error) => {
        log(`cannot start ${server.command}: ${reason(error)}`);
        notRunning(`"${server.program}" did not start`);
      },
      crashed: () =>
        notify(
          `forge-lsp stopped ${RESTARTS + 1} times in 3 minutes. ${OFF}.`,
          'Restart',
          'Show Output',
        ),
    },
  );

  const restart = () => (vscode.workspace.isTrusted ? servers.restart() : Promise.resolve());

  function once(kind: string, show: () => void): void {
    if (!shown.has(kind)) {
      shown.add(kind);
      show();
    }
  }

  function notify(message: string, ...actions: string[]): void {
    void Promise.resolve(ui.error(message, ...actions)).then((action) => {
      if (action === 'Set Path') {
        void vscode.commands.executeCommand('workbench.action.openSettings', 'forge.lspPath');
      } else if (action === 'How to Update') {
        void vscode.env.openExternal(vscode.Uri.parse(INSTALL));
      } else if (action === 'Show Output') {
        output.show(true);
      } else if (action === 'Restart') {
        void restart();
      }
    });
  }

  function notRunning(why: string): void {
    once('failed', () =>
      notify(
        `forge-lsp: ${why}. ${OFF}. The Forge output says more.`,
        'Set Path',
        'Show Output',
      ),
    );
  }

  async function missing(error: LspMissing): Promise<void> {
    const { forge, number } = search;
    // Without a forge that works, this is not what there is to say.
    const answer = await said(forge);
    if (disposed || number !== search.number || NO_FORGE.includes(answer.problem)) {
      return;
    }
    once(error.kind, () =>
      notify(
        error.kind === 'none'
          ? `forge-lsp was not found. ${OFF}. Update forge, or set the path to forge-lsp.`
          : // Some of the reasons name the setting themselves.
            `${OFF}, because ` +
              (error.message.startsWith('forge.lspPath') ? '' : 'of forge.lspPath: ') +
              error.message,
        'Set Path',
        'How to Update',
      ),
    );
  }

  /** What `forge` has said of itself, once it has. */
  function said(forge: string): Promise<ForgeAnswer> {
    const { last } = answers;
    if (last?.file === forge) {
      return Promise.resolve(last);
    }
    return new Promise((resolve) => {
      const listening = answers.onDidAnswer((answer) => {
        if (answer.file === forge) {
          listening.dispose();
          resolve(answer);
        }
      });
      context.subscriptions.push(listening);
    });
  }

  /** Warns if forge and the server are of different versions. */
  function compare(): void {
    const server = servers.running;
    const answer = answers.last;
    if (server && versionsDiffer(answer, server.version, server.forge)) {
      once('versions', () => {
        void ui.warn(
          'forge and forge-lsp are of different versions: ' +
            `"${server.forge}" is ${answer?.version} and "${server.program}" is ` +
            `${server.version}. Update the older one, so that project.toml is completed ` +
            'and checked as forge reads it.',
        );
      });
    }
  }

  /**
   * The server keeps a document for minutes after its tab is closed. Once the
   * manifest is deleted or has left the workspace, what it says of it goes.
   */
  const drop = (manifest: string) => {
    const uri = vscode.Uri.file(manifest);
    if (!ofInterest(uri)) {
      servers.running?.drop(uri);
      problems.serverSaid(manifest, undefined);
    }
  };

  const open = (document: vscode.TextDocument) => {
    if (vscode.workspace.isTrusted && isServed(document)) {
      wanted = true;
      void servers.start();
    }
  };
  const openAll = () => vscode.workspace.textDocuments.forEach(open);
  const settled = debounce(() => {
    if (wanted) {
      void restart();
    }
  }, SETTLE_MS);

  context.subscriptions.push(
    settled,
    answers.onDidAnswer(compare),
    store.onDidDrop(drop),
    // A deleted manifest is dropped while its tab may still be open.
    vscode.window.tabGroups.onDidChangeTabs(({ closed }) => manifestsOf(closed).forEach(drop)),
    vscode.workspace.onDidOpenTextDocument(open),
    vscode.workspace.onDidGrantWorkspaceTrust(openAll),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (
        event.affectsConfiguration('forge.path') ||
        event.affectsConfiguration('forge.lspPath')
      ) {
        settled();
      }
    }),
    vscode.commands.registerCommand('forge.restartLanguageServer', () => {
      // Asked for: say again why it does not work.
      shown.clear();
      wanted = true;
      return restart();
    }),
  );
  openAll();

  return {
    get running() {
      const server = servers.running;
      return (
        server && {
          program: server.program,
          command: server.command,
          version: server.version,
          pid: server.pid,
        }
      );
    },
    dispose: () => {
      disposed = true;
      unwatch();
      settled.dispose();
      return servers.dispose();
    },
  };
}

const reason = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** One forge-lsp process and the client that speaks to it. */
class Connection implements Server {
  private child: ChildProcessWithoutNullStreams | undefined;
  private client: LanguageClient | undefined;
  private library: Library | undefined;
  private stopped = false;
  version: string | undefined;

  constructor(
    readonly program: string,
    readonly command: string,
    /** The forge it was found for. */
    readonly forge: string,
    private readonly closed: () => void,
    private readonly output: vscode.OutputChannel,
    private readonly listener: Listener,
  ) {}

  get pid(): number | undefined {
    return this.child?.pid;
  }

  async start(): Promise<void> {
    this.library = await import('vscode-languageclient/node');
    const child = await spawnServer(this.command, this.closed);
    this.child = child;
    if (this.stopped) {
      await endProcess(child, 0);
      throw new Error('it was stopped');
    }
    this.client = newClient(this.library, child, this.output, (uri, diagnostics) =>
      // Not what was on the way when it ended.
      this.stopped ? undefined : this.listener.said(uri, diagnostics),
    );
    await this.client.start();
    this.version = this.client.initializeResult?.serverInfo?.version;
  }

  /** Takes back what it says of a manifest. */
  drop(uri: vscode.Uri): void {
    this.client?.diagnostics?.delete(uri);
  }

  async stop(): Promise<void> {
    if (!this.stopped) {
      this.stopped = true;
      // The client takes its own problems back; this brings forge's.
      this.listener.gone();
    }
    const { client, child, library } = this;
    // The library cannot stop a client that is still starting, or has failed.
    const answered = client !== undefined && client.state === library?.State.Running;
    if (answered) {
      await client.stop().catch(() => {});
    }
    if (child) {
      await endProcess(child, answered ? undefined : 0);
    }
  }
}

function newClient(
  { LanguageClient, CloseAction, ErrorAction, RevealOutputChannelOn }: Library,
  child: ChildProcessWithoutNullStreams,
  output: vscode.OutputChannel,
  /** What of the server's diagnostics to show; `undefined` for none of it. */
  heard: (uri: vscode.Uri, diagnostics: vscode.Diagnostic[]) => vscode.Diagnostic[] | undefined,
): LanguageClient {
  /** What is wrong is said by this extension, once; the library only logs it. */
  class QuietClient extends LanguageClient {
    override error(message: string, data?: unknown): void {
      super.error(message, data, false);
    }
    // After a failed start it stops itself, which it then cannot: it would log
    // that. `Connection` ends the process.
    override stop(timeout?: number): Promise<void> {
      return this.isRunning() ? super.stop(timeout) : Promise.resolve();
    }
  }
  return new QuietClient(
    'forge-lsp',
    'Forge Language Server',
    () => Promise.resolve({ process: child, detached: false }),
    {
      documentSelector: [{ language: 'forge-manifest', scheme: 'file' }],
      outputChannel: logInto(output),
      revealOutputChannelOn: RevealOutputChannelOn.Never,
      initializationFailedHandler: () => false,
      // The process ends on any trouble, and `Servers` says what happens then.
      errorHandler: {
        error: () => {
          child.kill();
          return { action: ErrorAction.Continue, handled: true };
        },
        closed: () => {
          child.kill();
          const message = 'the connection to the server closed';
          return { action: CloseAction.DoNotRestart, message, handled: true };
        },
      },
      middleware: {
        // The selector takes Julia's Project.toml too, on a system that VS Code
        // ignores case on. The server ignores all else of what it never opened.
        didOpen: (document, next) => (isServed(document) ? next(document) : Promise.resolve()),
        didChange: (event, next) => (isServed(event.document) ? next(event) : Promise.resolve()),
        handleDiagnostics: (uri, diagnostics, next: HandleDiagnosticsSignature) => {
          const shown = heard(uri, diagnostics);
          if (shown) {
            next(uri, shown);
          }
        },
        provideCompletionItem: async (document, position, context, token, next) => {
          const result = await next(document, position, context, token);
          (Array.isArray(result) ? result : (result?.items ?? [])).forEach(suggestAfterDot);
          return result;
        },
      },
    },
  );
}

/** After `deps.` or `[lib.` there is more to choose: opens the suggestions again. */
function suggestAfterDot(item: vscode.CompletionItem): void {
  const text = item.insertText;
  if ((typeof text === 'string' ? text : text?.value)?.endsWith('.')) {
    item.command = { command: 'editor.action.triggerSuggest', title: 'Suggest' };
  }
}

/** The `Forge` channel, as the log channel that the client writes to. */
function logInto(output: vscode.OutputChannel): vscode.LogOutputChannel {
  const line = (message: string | Error) => output.appendLine(`forge-lsp: ${String(message)}`);
  return {
    name: output.name,
    logLevel: vscode.LogLevel.Info,
    onDidChangeLogLevel: () => ({ dispose: () => {} }),
    trace: () => {},
    debug: () => {},
    info: line,
    warn: line,
    error: line,
    append: (text) => output.append(text),
    appendLine: (text) => output.appendLine(text),
    replace: (text) => output.replace(text),
    clear: () => output.clear(),
    show: () => output.show(true),
    hide: () => output.hide(),
    dispose: () => {},
  };
}
