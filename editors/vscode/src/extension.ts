// VS Code calls these when it loads and unloads the extension. Highlighting
// needs no code: package.json contributes it.
import type * as vscode from 'vscode';
import { stopAllForge } from './forge';
import type { ProjectStore } from './projects';
import { showSidebar, windowUi, type Ui } from './sidebar';
import { showStatusBar, type StatusBar } from './statusBar';
import { showTasks, type Builds } from './tasks';
import type { Node } from './tree';
import { watchProjects } from './workspace';

/** What `activate` returns, for the tests. */
export interface Api {
  store: ProjectStore;
  sidebar: vscode.TreeDataProvider<Node>;
  statusBar: StatusBar;
  /** Building and running, and what tests need of it. */
  builds: Builds;
  /** What the commands ask the user; a test may replace its methods. */
  ui: Ui;
}

let projects: ProjectStore | undefined;

export function activate(context: vscode.ExtensionContext): Api {
  const { store, refresh, output } = watchProjects(context);
  projects = store;
  const ui = windowUi();
  const sidebar = showSidebar(context, { store, refresh, output, ui });
  const statusBar = showStatusBar(context, store);
  const builds = showTasks(context, { store, output, ui });
  return { store, sidebar, statusBar, builds, ui };
}

export function deactivate(): Promise<void> {
  // First, so that no run starts while the others stop.
  projects?.dispose();
  return stopAllForge();
}
