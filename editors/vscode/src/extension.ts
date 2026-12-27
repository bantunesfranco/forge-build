// VS Code calls these when it loads and unloads the extension. Highlighting
// needs no code: package.json contributes it.
import type * as vscode from 'vscode';
import { stopAllForge } from './forge';
import type { ProjectStore } from './projects';
import { watchProjects } from './workspace';

/** What `activate` returns, for the tests. */
export interface Api {
  store: ProjectStore;
}

let projects: ProjectStore | undefined;

export function activate(context: vscode.ExtensionContext): Api {
  projects = watchProjects(context);
  return { store: projects };
}

export function deactivate(): Promise<void> {
  // First, so that no run starts while the others stop.
  projects?.dispose();
  return stopAllForge();
}
