// Gives the project store what VS Code knows: where the manifests are, what
// happens to them, whether forge may run, its settings, and where errors go.
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import { forgePath, useForgeSetting } from './forge';
import { stampOf, type ForgeAnswer } from './lspProgram';
import { readMetadata, type Problem } from './metadata';
import { ManifestProblems, isServed, type Underline } from './problems';
import {
  ProjectStore,
  affectsProjects,
  debounce,
  isInside,
  isProjectManifest,
} from './projects';
import { VIEW } from './sidebar';

/** How long the files have to be quiet before forge is asked again. */
const QUIET_MS = 500;

const SEVERITY = {
  error: vscode.DiagnosticSeverity.Error,
  warning: vscode.DiagnosticSeverity.Warning,
  info: vscode.DiagnosticSeverity.Information,
};

/** What forge says of itself when it is asked about a project. */
export interface ForgeAnswers {
  readonly last: ForgeAnswer | undefined;
  readonly onDidAnswer: vscode.Event<ForgeAnswer>;
}

export interface Workspace {
  store: ProjectStore;
  /** Reads the workspace's projects again, showing that it does. */
  refresh: () => PromiseLike<void>;
  /** The `Forge` channel. */
  output: vscode.OutputChannel;
  forge: ForgeAnswers;
  /** Forge's problems of the manifests, which forge-lsp also has a say in. */
  problems: ManifestProblems;
}

export function watchProjects(context: vscode.ExtensionContext): Workspace {
  const output = vscode.window.createOutputChannel('Forge');
  const collection = vscode.languages.createDiagnosticCollection('forge');
  const problems = new ManifestProblems({
    document: (manifest) => {
      const document = servedDocument(manifest);
      return document && { text: document.getText(), dirty: document.isDirty };
    },
    file: readText,
    show: (manifest, underlines) => show(collection, manifest, underlines),
  });
  /** The text of each manifest that forge was last asked about. */
  const asked = new Map<string, string>();
  useForgeSetting(() => vscode.workspace.getConfiguration('forge').get<string>('path'));
  const answered = new vscode.EventEmitter<ForgeAnswer>();
  let last: ForgeAnswer | undefined;

  const store = new ProjectStore({
    find: findManifests,
    exists: fs.existsSync,
    trusted: () => vscode.workspace.isTrusted,
    memento: context.workspaceState,
    load: async (manifest, profile, option) => {
      // Looked at before it runs: what replaces it meanwhile has not answered.
      const ran = forgeNow();
      // Gone since: the errors go on the first line.
      asked.set(manifest, readText(manifest) ?? '');
      const result = await readMetadata(manifest, { profile, option });
      if ('problem' in result) {
        log(output, result.problem);
      }
      if (ran) {
        last = {
          ...ran,
          ...('metadata' in result
            ? { version: result.metadata.forge }
            : { problem: result.problem.kind }),
        };
        answered.fire(last);
      }
      return result;
    },
    report: (manifest, diagnostics) =>
      problems.report(manifest, diagnostics, asked.get(manifest) ?? ''),
  });
  const update = ({ uri }: vscode.TextDocument) => {
    if (uri.scheme === 'file') {
      problems.update(uri.fsPath);
    }
  };

  const refresh = () =>
    vscode.window.withProgress({ location: { viewId: VIEW } }, () => store.refresh());
  const later = debounce(() => void refresh(), QUIET_MS);
  const onDisk = (kind: 'create' | 'change' | 'delete') => (uri: vscode.Uri) => {
    if (affectsProjects(vscode.workspace.asRelativePath(uri, false), kind)) {
      later();
    }
  };
  const loadManifest = ({ uri }: vscode.TextDocument) => {
    if (uri.scheme === 'file' && path.basename(uri.fsPath) === 'project.toml') {
      void store.load(uri.fsPath);
    }
  };
  const watcher = vscode.workspace.createFileSystemWatcher('**/*');

  context.subscriptions.push(
    output,
    answered,
    // Before what it sets.
    problems,
    collection,
    store,
    later,
    watcher,
    watcher.onDidCreate(onDisk('create')),
    watcher.onDidChange(onDisk('change')),
    watcher.onDidDelete(onDisk('delete')),
    vscode.window.tabGroups.onDidChangeTabs(({ opened, closed }) => {
      closeOutside(store, closed);
      // VS Code keeps a closed document for a while, and then tells of no opening.
      for (const file of manifestsOf(opened)) {
        if (!store.known.includes(file)) {
          void store.load(file);
        }
      }
    }),
    vscode.workspace.onDidOpenTextDocument(loadManifest),
    vscode.workspace.onDidSaveTextDocument(loadManifest),
    vscode.workspace.onDidOpenTextDocument(update),
    vscode.workspace.onDidCloseTextDocument(update),
    // Also when it is saved, as it then has no changes.
    vscode.workspace.onDidChangeTextDocument(({ document }) => update(document)),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration('forge.path')) {
        refresh();
      }
    }),
    vscode.workspace.onDidChangeWorkspaceFolders(({ removed }) => {
      leave(store, removed);
      void refresh();
    }),
    vscode.workspace.onDidGrantWorkspaceTrust(refresh),
  );
  void refresh();
  vscode.workspace.textDocuments.forEach(loadManifest);
  const forge: ForgeAnswers = {
    get last() {
      return last;
    },
    onDidAnswer: answered.event,
  };
  return { store, refresh, output, forge, problems };
}

/** The forge that would run now, and its stamp. */
function forgeNow(): { file: string; stamp: string | undefined } | undefined {
  try {
    const file = forgePath();
    return { file, stamp: stampOf(file) };
  } catch {
    return undefined;
  }
}

/** Drops the manifests that the removed folders took out of the workspace. */
function leave(store: ProjectStore, removed: readonly vscode.WorkspaceFolder[]): void {
  for (const manifest of store.known) {
    if (
      removed.some(({ uri }) => isInside(uri.fsPath, manifest)) &&
      !vscode.workspace.getWorkspaceFolder(vscode.Uri.file(manifest))
    ) {
      store.leave(manifest, isOpen(manifest));
    }
  }
}

/** Drops the manifests outside the workspace whose last tab was closed. */
function closeOutside(store: ProjectStore, closed: readonly vscode.Tab[]): void {
  for (const manifest of manifestsOf(closed)) {
    if (
      store.known.includes(manifest) &&
      !vscode.workspace.getWorkspaceFolder(vscode.Uri.file(manifest)) &&
      !isOpen(manifest)
    ) {
      store.leave(manifest, false);
    }
  }
}

/** The manifests that these tabs have. */
export function manifestsOf(tabs: readonly vscode.Tab[]): string[] {
  return tabs.flatMap(({ input }) =>
    input instanceof vscode.TabInputText &&
    input.uri.scheme === 'file' &&
    path.basename(input.uri.fsPath) === 'project.toml'
      ? [input.uri.fsPath]
      : [],
  );
}

/** The document of the manifest that forge-lsp is given, if there is one. */
export function servedDocument(manifest: string): vscode.TextDocument | undefined {
  return vscode.workspace.textDocuments.find(
    (document) =>
      !document.isClosed && isServed(document) && document.uri.fsPath === manifest,
  );
}

/** Whether an editor has the file, in a tab that may be hidden. */
export function isOpen(file: string): boolean {
  return vscode.window.tabGroups.all.some(({ tabs }) =>
    tabs.some(
      ({ input }) => input instanceof vscode.TabInputText && input.uri.fsPath === file,
    ),
  );
}

async function findManifests(): Promise<string[]> {
  const files = await vscode.workspace.findFiles(
    '**/project.toml',
    '**/{build,node_modules}/**',
  );
  // The search may ignore case: Julia's Project.toml is not one.
  return files
    .filter(
      (uri) =>
        uri.scheme === 'file' && isProjectManifest(vscode.workspace.asRelativePath(uri, false)),
    )
    .map((uri) => uri.fsPath);
}

function readText(file: string): string | undefined {
  try {
    return fs.readFileSync(file, 'utf8');
  } catch {
    return undefined;
  }
}

function show(
  problems: vscode.DiagnosticCollection,
  manifest: string,
  underlines: readonly Underline[],
): void {
  const uri = vscode.Uri.file(manifest);
  if (underlines.length === 0) {
    problems.delete(uri);
    return;
  }
  problems.set(
    uri,
    underlines.map(({ line, start, end, severity, message }) => {
      const range = new vscode.Range(line, start, line, end);
      const diagnostic = new vscode.Diagnostic(range, message, SEVERITY[severity]);
      diagnostic.source = 'forge';
      return diagnostic;
    }),
  );
}

function log(output: vscode.OutputChannel, { command, stderr, message }: Problem): void {
  const lines = new Set([command && `$ ${command}`, stderr, message]);
  for (const line of lines) {
    if (line) {
      output.appendLine(line);
    }
  }
}
