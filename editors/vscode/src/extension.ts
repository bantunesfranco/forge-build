// VS Code calls these when it loads and unloads the extension. Highlighting
// needs no code: package.json contributes it.
import type * as vscode from 'vscode';
import { showCommands } from './commands';
import { stopAllForge } from './forge';
import type { ProjectStore } from './projects';
import { showSidebar, windowUi, type Ui, type Views } from './sidebar';
import { showStatusBar, type StatusBar } from './statusBar';
import { showTasks, type Builds } from './tasks';
import { showTesting, type Testing } from './testing';
import type { Node } from './tree';
import { watchProjects } from './workspace';

/** What `activate` returns, for the tests. */
export interface Api {
  store: ProjectStore;
  sidebar: vscode.TreeDataProvider<Node>;
  /** What clicking a checkbox of the sidebar does. */
  switchOptions: Views['switchOptions'];
  statusBar: StatusBar;
  /** Building and running, and what tests need of it. */
  builds: Builds;
  /** The Testing panel. */
  testing: Testing;
  /** What the commands ask the user; a test may replace its methods. */
  ui: Ui;
}

let projects: ProjectStore | undefined;

export function activate(context: vscode.ExtensionContext): Api {
  const { store, refresh, output } = watchProjects(context);
  projects = store;
  const ui = windowUi();
  const { provider: sidebar, switchOptions } = showSidebar(context, {
    store,
    refresh,
    output,
    ui,
  });
  const statusBar = showStatusBar(context, store);
  const builds = showTasks(context, { store, output, ui });
  const testing = showTesting(context, { store, builds });
  showCommands(context, { store, builds, output, ui });
  return { store, sidebar, switchOptions, statusBar, builds, testing, ui };
}

export function deactivate(): Promise<void> {
  // First, so that no run starts while the others stop.
  projects?.dispose();
  return stopAllForge();
}
