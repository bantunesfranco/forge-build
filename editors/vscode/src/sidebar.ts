// The Forge view and its commands. What it shows is made in tree.ts.
import * as vscode from 'vscode';
import { checkInput, optionChoices } from './options';
import type { ProjectState, ProjectStore } from './projects';
import { profileChoices, projectChoices, targetChoices, type Choice } from './selection';
import { plain } from './text';
import { buildTree, contexts, type Node } from './tree';

/** The view's id in package.json. */
export const VIEW = 'forge.sidebar';

const RELEASES = 'https://github.com/bantunesfranco/forge-build/releases';

/** What a command asks the user; the tests answer for them. */
export interface Ui {
  pick<T extends vscode.QuickPickItem>(
    items: T[],
    options: vscode.QuickPickOptions,
  ): PromiseLike<T | undefined>;
  input(options: vscode.InputBoxOptions): PromiseLike<string | undefined>;
  /** With buttons, resolves with the one chosen. */
  error(message: string, ...actions: string[]): PromiseLike<unknown>;
  /** As `error`, for what may go wrong. */
  warn(message: string): PromiseLike<unknown>;
  /** As `error`, for what is no failure. */
  info(message: string, ...actions: string[]): PromiseLike<unknown>;
  /** Says it in the status bar, for a short while. */
  status(message: string): void;
  /** A question that must be answered: `true` for `action`. */
  confirm(message: string, action: string): PromiseLike<boolean>;
  /** A notification for as long as `task` runs, whose Cancel cancels its token. */
  progress<T>(
    title: string,
    task: (token: vscode.CancellationToken) => Promise<T>,
  ): PromiseLike<T>;
}

export const windowUi = (): Ui => ({
  pick: (items, options) => vscode.window.showQuickPick(items, options),
  input: (options) => vscode.window.showInputBox(options),
  error: (message, ...actions) => vscode.window.showErrorMessage(message, ...actions),
  warn: (message) => vscode.window.showWarningMessage(message),
  info: (message, ...actions) => vscode.window.showInformationMessage(message, ...actions),
  status: (message) => void vscode.window.setStatusBarMessage(message, 5000),
  confirm: async (message, action) =>
    (await vscode.window.showWarningMessage(message, { modal: true }, action)) === action,
  progress: (title, task) =>
    vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title, cancellable: true },
      (_progress, token) => task(token),
    ),
});

export interface Sidebar {
  store: ProjectStore;
  /** Reads the workspace's projects again, showing that it does. */
  refresh: () => PromiseLike<void>;
  output: vscode.OutputChannel;
  ui: Ui;
}

export interface Views {
  provider: vscode.TreeDataProvider<Node>;
  /** What clicking checkboxes does; VS Code has drawn the clicks already. */
  switchOptions: (event: vscode.TreeCheckboxChangeEvent<Node>) => Promise<void>;
}

export function showSidebar(
  context: vscode.ExtensionContext,
  { store, refresh, output, ui }: Sidebar,
): Views {
  const changed = new vscode.EventEmitter<void>();
  const provider: vscode.TreeDataProvider<Node> = {
    onDidChangeTreeData: changed.event,
    getChildren: (node) => (node ? (node.children ?? []) : buildTree(store)),
    getTreeItem: treeItem,
  };
  const update = () => {
    changed.fire();
    for (const [key, value] of Object.entries(contexts(store))) {
      void vscode.commands.executeCommand('setContext', key, value);
    }
  };

  /** Lets the user pick from what `choices` makes of the current project. */
  async function select<T>(
    title: string,
    choices: (state: ProjectState) => Choice<T>[],
    apply: (manifest: string, value: T) => Promise<void>,
  ): Promise<void> {
    const state = store.current;
    if (!state?.lastGood) {
      return;
    }
    const picked = await ui.pick(choices(state), { title });
    if (picked) {
      await apply(state.manifest, picked.value);
    }
  }

  async function editOption(row?: Node): Promise<void> {
    if (!row?.name) {
      return;
    }
    const { manifest, name } = row;
    // Not from the row, which may be older than the project.
    const option = store.state(manifest).lastGood?.options.find((one) => one.name === name);
    if (!option) {
      return;
    }
    const doc = option.doc ?? undefined;
    const choices = optionChoices(option);
    const value = choices
      ? (await ui.pick(choices, { title: name, placeHolder: doc }))?.value
      : await ui.input({
          title: name,
          // Unlike a placeholder, an input box draws icons and links here.
          prompt: doc && plain(doc),
          value: option.value,
          validateInput: (text) => checkInput(option.type, text),
        });
    // The empty string is a value; only `undefined` is a cancel.
    if (value === undefined) {
      return;
    }
    await setOption(manifest, name, value);
  }

  async function setOption(manifest: string, name: string, value: string): Promise<void> {
    const refusal = await vscode.window.withProgress({ location: { viewId: VIEW } }, () =>
      store.setOption(manifest, { name, value }),
    );
    if (refusal !== undefined) {
      // Not awaited: it resolves when the message is closed.
      void ui.error(plain(`forge did not set ${name}: ${refusal}`));
    }
  }

  async function switchOptions({
    items,
  }: vscode.TreeCheckboxChangeEvent<Node>): Promise<void> {
    await Promise.all(
      items.map(async ([{ manifest, name }, state]) => {
        if (name === undefined) {
          return;
        }
        // The store saves them in the order they are clicked.
        const on = state === vscode.TreeItemCheckboxState.Checked;
        await setOption(manifest, name, String(on));
        // Also when nothing changed: the box has to show what forge has.
        changed.fire();
      }),
    );
  }

  // A bool's box says what forge has, not what its parent or children show.
  const view = vscode.window.createTreeView(VIEW, {
    treeDataProvider: provider,
    manageCheckboxStateManually: true,
  });

  const command = (id: string, run: (...args: never[]) => unknown) =>
    vscode.commands.registerCommand(id, run);
  context.subscriptions.push(
    changed,
    view,
    view.onDidChangeCheckboxState(switchOptions),
    store.onDidChange(update),
    command('forge.refresh', () => refresh()),
    command('forge.selectProfile', () =>
      select('Select Profile', profileChoices, (manifest, profile) =>
        store.setProfile(manifest, profile),
      ),
    ),
    command('forge.selectTarget', () =>
      select('Select Target', targetChoices, (manifest, target) =>
        store.setTarget(manifest, target),
      ),
    ),
    command('forge.selectProject', async () => {
      const choices = projectChoices(store, (manifest) =>
        vscode.workspace.asRelativePath(manifest),
      );
      const picked = await ui.pick(choices, { title: 'Select Project' });
      if (picked) {
        await vscode.window.withProgress({ location: { viewId: VIEW } }, () =>
          store.select(picked.value),
        );
      }
    }),
    command('forge.editOption', editOption),
    command('forge.openManifest', async (manifest: string, line: number | null) => {
      const selection = line === null ? undefined : new vscode.Range(line - 1, 0, line - 1, 0);
      await vscode.window.showTextDocument(vscode.Uri.file(manifest), { selection });
    }),
    command('forge.openReleases', () => vscode.env.openExternal(vscode.Uri.parse(RELEASES))),
    command('forge.showOutput', () => output.show(true)),
  );
  update();
  return { provider, switchOptions };
}

const onOff = (on: boolean) => (on ? 'on' : 'off');

function treeItem(node: Node): vscode.TreeItem {
  const item = new vscode.TreeItem(
    node.label,
    node.children
      ? vscode.TreeItemCollapsibleState.Expanded
      : vscode.TreeItemCollapsibleState.None,
  );
  item.id = node.id;
  item.contextValue = node.contextValue;
  item.description = node.description;
  item.tooltip = node.tooltip;
  item.iconPath = node.icon === undefined ? undefined : new vscode.ThemeIcon(node.icon);
  item.command = node.command && { ...node.command, title: node.label };
  const { checked } = node;
  if (checked !== undefined) {
    item.checkboxState = {
      state: checked
        ? vscode.TreeItemCheckboxState.Checked
        : vscode.TreeItemCheckboxState.Unchecked,
      tooltip: `${node.label} is ${onOff(checked)}. Click to switch it ${onOff(!checked)}.`,
      accessibilityInformation: { label: node.label },
    };
  }
  // A screen reader gets a row's label and description, but of a row with a
  // tooltip only that, and of its checkbox nothing.
  if (node.description !== undefined && node.tooltip !== undefined) {
    const state = checked === undefined ? [] : [onOff(checked)];
    const row = [node.label, ...state, node.description].join(', ');
    item.accessibilityInformation = { label: `${row}\n${node.tooltip}` };
  }
  return item;
}
