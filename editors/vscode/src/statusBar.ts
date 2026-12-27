// A button that builds, and the profile and target of the current project, in
// the status bar, where clicking one changes it.
import * as vscode from 'vscode';
import type { ProjectStore } from './projects';
import { selection, statusTexts } from './selection';

export interface StatusBar {
  build: vscode.StatusBarItem;
  profile: vscode.StatusBarItem;
  target: vscode.StatusBarItem;
}

export function showStatusBar(context: vscode.ExtensionContext, store: ProjectStore): StatusBar {
  const item = (id: string, name: string, command: string, priority: number) => {
    const made = vscode.window.createStatusBarItem(id, vscode.StatusBarAlignment.Left, priority);
    made.name = name;
    made.command = command;
    context.subscriptions.push(made);
    return made;
  };
  // The higher priority is further left, and they are this close so that no
  // other item comes between them.
  const items: StatusBar = {
    build: item('forge.build', 'Forge Build', 'forge.build', 1.03),
    profile: item('forge.profile', 'Forge Profile', 'forge.selectProfile', 1.02),
    target: item('forge.target', 'Forge Target', 'forge.selectTarget', 1.01),
  };
  items.build.text = '$(tools) Build';
  items.build.tooltip = 'Build the chosen target with forge';

  const update = () => {
    const state = store.current;
    if (!store.trusted || !state?.lastGood) {
      items.build.hide();
      items.profile.hide();
      items.target.hide();
      return;
    }
    const texts = statusTexts(selection(state));
    for (const [what, made] of [
      ['profile', items.profile],
      ['target', items.target],
    ] as const) {
      made.text = texts[what];
      made.tooltip = `Forge ${what}: ${texts[what]}. Click to change it.`;
    }
    items.build.show();
    items.profile.show();
    items.target.show();
  };
  context.subscriptions.push(store.onDidChange(update));
  update();
  return items;
}
