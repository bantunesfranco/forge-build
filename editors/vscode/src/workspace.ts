// Gives the project store what VS Code knows: where the manifests are, what
// happens to them, whether forge may run, its settings, and where errors go.
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as vscode from 'vscode';
import { useForgeSetting } from './forge';
import { readMetadata, type Diagnostic, type Problem } from './metadata';
import { underlines } from './problems';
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

export interface Workspace {
  store: ProjectStore;
  /** Reads the workspace's projects again, showing that it does. */
  refresh: () => PromiseLike<void>;
  /** The `Forge` channel. */
  output: vscode.OutputChannel;
}

export function watchProjects(context: vscode.ExtensionContext): Workspace {
  const output = vscode.window.createOutputChannel('Forge');
  const problems = vscode.languages.createDiagnosticCollection('forge');
  useForgeSetting(() => vscode.workspace.getConfiguration('forge').get<string>('path'));

  const store = new ProjectStore({
    find: findManifests,
    exists: fs.existsSync,
    trusted: () => vscode.workspace.isTrusted,
    memento: context.workspaceState,
    load: async (manifest, profile, option) => {
      const result = await readMetadata(manifest, { profile, option });
      if ('problem' in result) {
        log(output, result.problem);
      }
      return result;
    },
    report: (manifest, diagnostics) => report(problems, manifest, diagnostics),
  });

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
    problems,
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
  return { store, refresh, output };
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
function manifestsOf(tabs: readonly vscode.Tab[]): string[] {
  return tabs.flatMap(({ input }) =>
    input instanceof vscode.TabInputText &&
    input.uri.scheme === 'file' &&
    path.basename(input.uri.fsPath) === 'project.toml'
      ? [input.uri.fsPath]
      : [],
  );
}

/** Whether an editor has the file, in a tab that may be hidden. */
function isOpen(file: string): boolean {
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

function report(
  problems: vscode.DiagnosticCollection,
  manifest: string,
  diagnostics: readonly Diagnostic[],
): void {
  const uri = vscode.Uri.file(manifest);
  if (diagnostics.length === 0) {
    problems.delete(uri);
    return;
  }
  let text = '';
  try {
    text = fs.readFileSync(manifest, 'utf8');
  } catch {
    // Gone since forge read it: the errors go on the first line.
  }
  problems.set(
    uri,
    underlines(text, diagnostics).map(({ line, start, end, severity, message }) => {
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
