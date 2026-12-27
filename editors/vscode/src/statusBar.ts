// The profile and target of the current project, in the status bar, where
// clicking one changes it, and a button that builds.
import * as vscode from 'vscode';
import type { ProjectStore } from './projects';
import { selection, statusTexts } from './selection';

export interface StatusBar {
  profile: vscode.StatusBarItem;
  target: vscode.StatusBarItem;
  build: vscode.StatusBarItem;
}

export function showStatusBar(context: vscode.ExtensionContext, store: ProjectStore): StatusBar {
  const item = (
    id: string,
    name: string,
    command: string,
    priority: number,
    tooltip = `Select the ${name.toLowerCase()}`,
  ) => {
    const made = vscode.window.createStatusBarItem(id, vscode.StatusBarAlignment.Left, priority);
    made.name = name;
    made.command = command;
    made.tooltip = tooltip;
    context.subscriptions.push(made);
    return made;
  };
  // Next to each other: the higher priority is further left.
  const items: StatusBar = {
    profile: item('forge.profile', 'Forge Profile', 'forge.selectProfile', 2),
    target: item('forge.target', 'Forge Target', 'forge.selectTarget', 1),
    build: item('forge.build', 'Forge Build', 'forge.build', 0, 'Build the chosen target'),
  };
  items.build.text = '$(tools) Build';

  const update = () => {
    const state = store.current;
    if (!store.trusted || !state?.lastGood) {
      items.profile.hide();
      items.target.hide();
      items.build.hide();
      return;
    }
    const texts = statusTexts(selection(state));
    items.profile.text = texts.profile;
    items.target.text = texts.target;
    items.profile.show();
    items.target.show();
    items.build.show();
  };
  context.subscriptions.push(store.onDidChange(update));
  update();
  return items;
}
