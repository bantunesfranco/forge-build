// The commands for why a file rebuilds, code completion and cleaning, and the
// offer of code completion. What they do is in explain.ts, completion.ts and
// build.ts.
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import { cleanProject } from './build';
import { CompletionOffer, compileCommandsValue, updateDatabase } from './completion';
import { explain, explainTitle, isSource, projectOf } from './explain';
import type { StopToken } from './forge';
import type { ProjectStore } from './projects';
import type { Ui } from './sidebar';
import type { Builds } from './tasks';
import { plain } from './text';
import { Cancelled, VisualStudioError } from './visualStudio';

/** Of the read-only documents with what `forge explain` said. */
const SCHEME = 'forge-explain';

const COMPILE_COMMANDS = 'default.compileCommands';

export interface Commands {
  store: ProjectStore;
  builds: Builds;
  output: vscode.OutputChannel;
  ui: Ui;
}

export function showCommands(
  context: vscode.ExtensionContext,
  { store, builds, output, ui }: Commands,
): void {
  const log = (text: string) => output.appendLine(text);
  const texts = new Map<string, string>();
  const changed = new vscode.EventEmitter<vscode.Uri>();

  /** Says why something was not done. */
  function failed(what: string, error: unknown): void {
    const why = builds.report(error);
    // A Visual Studio error has its own notification.
    if (!(error instanceof Cancelled || error instanceof VisualStudioError)) {
      void ui.error(plain(`${what}: ${why}`));
    }
  }

  /**
   * Runs `task` as the one operation of the project, with a notification that
   * can cancel it. `undefined` if it did not come to an end, which is then said.
   */
  async function inTurn<T>(
    manifest: string,
    what: string,
    command: string,
    task: (token: StopToken) => Promise<T>,
  ): Promise<T | undefined> {
    try {
      return await vscode.window.withProgress(
        {
          location: vscode.ProgressLocation.Notification,
          title: plain(`forge ${command}`),
          cancellable: true,
        },
        (_progress, token) =>
          builds.operations.run(
            manifest,
            { what, confirm: builds.confirmStop(manifest), token },
            task,
          ),
      );
    } catch (error) {
      failed(`forge ${command}`, error);
      return undefined;
    }
  }

  /** The current project, also before the first search of the workspace has ended. */
  async function current(): Promise<string | undefined> {
    if (!store.searched) {
      await store.refresh();
    }
    return store.current?.manifest;
  }

  /** Shows the text in the source's tab, which is opened if there is none. */
  async function show(source: vscode.Uri, text: string): Promise<void> {
    const uri = vscode.Uri.from({
      scheme: SCHEME,
      path: explainTitle(source.path),
      query: source.fsPath,
    });
    texts.set(uri.toString(), text);
    changed.fire(uri);
    const tab = vscode.window.tabGroups.all
      .flatMap(({ tabs }) => tabs)
      .find(
        ({ input }) =>
          input instanceof vscode.TabInputText && input.uri.toString() === uri.toString(),
      );
    const document = await vscode.workspace.openTextDocument(uri);
    await vscode.window.showTextDocument(document, { viewColumn: tab?.group.viewColumn });
  }

  /** The file of the menu that was used, else the one of the editor. */
  async function explainSource(source = vscode.window.activeTextEditor?.document.uri) {
    if (!store.trusted || source?.scheme !== 'file' || !isSource(source.fsPath)) {
      return;
    }
    const fallback = await current();
    const manifest = projectOf(store.manifests, source.fsPath) ?? fallback;
    if (manifest === undefined) {
      return;
    }
    const command = `explain ${path.basename(source.fsPath)}`;
    const text = await inTurn(manifest, 'an explanation', command, (token) =>
      explain(builds.host, manifest, source.fsPath, token, log),
    );
    if (text !== undefined) {
      await show(source, text);
    }
  }

  async function update(manifest: string): Promise<boolean> {
    const done = await inTurn(manifest, 'a code completion update', 'compdb', (token) =>
      updateDatabase(builds.host, manifest, token, log),
    );
    if (done) {
      ui.status('Forge: code completion is up to date');
    }
    return done === true;
  }

  async function clean(): Promise<void> {
    const manifest = await current();
    if (!store.trusted || manifest === undefined) {
      return;
    }
    const said = await inTurn(manifest, 'a clean', 'clean', (token) =>
      cleanProject(builds.host, store.state(manifest), token, log),
    );
    if (said !== undefined) {
      ui.status(plain(`Forge: ${said}`));
    }
  }

  const cppSettings = (manifest: string) =>
    vscode.workspace.getConfiguration('C_Cpp', vscode.Uri.file(manifest));

  const offer = new CompletionOffer({
    current: () => (store.trusted ? store.current : undefined),
    exists: fs.existsSync,
    memento: context.workspaceState,
    ask: (message, ...actions) => ui.info(message, ...actions),
    create: update,
    cpptools: {
      installed: () => vscode.extensions.getExtension('ms-vscode.cpptools') !== undefined,
      isSet: (manifest) => {
        const found = cppSettings(manifest).inspect(COMPILE_COMMANDS);
        return [found?.globalValue, found?.workspaceValue, found?.workspaceFolderValue].some(
          (value) => value !== undefined,
        );
      },
      set: async (manifest) => {
        const folder = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(manifest));
        // In a workspace of several folders, `${workspaceFolder}` is right only
        // in the settings of the folder itself.
        const several = vscode.workspace.workspaceFile !== undefined;
        await cppSettings(manifest).update(
          COMPILE_COMMANDS,
          compileCommandsValue(manifest, folder?.uri.fsPath),
          several && folder
            ? vscode.ConfigurationTarget.WorkspaceFolder
            : vscode.ConfigurationTarget.Workspace,
        );
      },
    },
  });
  const consider = () => {
    offer.consider().catch((error: unknown) => failed('Forge code completion', error));
  };

  context.subscriptions.push(
    changed,
    vscode.workspace.registerTextDocumentContentProvider(SCHEME, {
      onDidChange: changed.event,
      // A tab that VS Code restored has no text any more.
      provideTextDocumentContent: (uri) =>
        texts.get(uri.toString()) ??
        'Run "Forge: Why Does This Rebuild?" on the source file again.\n',
    }),
    vscode.commands.registerCommand('forge.explain', explainSource),
    vscode.commands.registerCommand('forge.updateCompletion', async () => {
      const manifest = await current();
      if (store.trusted && manifest !== undefined) {
        await update(manifest);
      }
    }),
    vscode.commands.registerCommand('forge.clean', clean),
    store.onDidChange(consider),
  );
  consider();
}
