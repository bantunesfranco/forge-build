import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';
import type { Node } from '../../src/tree';
import { activate, until, workspaceFile } from './support';

describe('sidebar', () => {
  let api: Api;
  let ui: Api['ui'];

  const manifest = (example: string) => workspaceFile(example, 'project.toml').fsPath;

  before(async () => {
    api = await activate();
    ui = { ...api.ui };
    await api.store.refresh();
  });
  afterEach(() => Object.assign(api.ui, ui));

  async function rows(parent?: Node): Promise<Node[]> {
    return (await api.sidebar.getChildren(parent)) ?? [];
  }

  const { Checked, Unchecked } = vscode.TreeItemCheckboxState;

  const itemOf = async (node: Node) => api.sidebar.getTreeItem(node);

  /** Of a row with a checkbox, what VS Code gets for it. */
  const boxOf = (item: vscode.TreeItem) => {
    assert.ok(typeof item.checkboxState === 'object', 'no checkbox');
    return item.checkboxState;
  };

  /** The rows as VS Code gets them, one line each, indented by depth. */
  async function sketch(parent?: Node, indent = ''): Promise<string[]> {
    const lines = [];
    for (const node of await rows(parent)) {
      const item = await itemOf(node);
      const box =
        item.checkboxState === undefined
          ? ''
          : boxOf(item).state === Checked
            ? ' [x]'
            : ' [ ]';
      // The rows have their texts as strings.
      const description = item.description ? ` (${item.description as string})` : '';
      lines.push(`${indent}${item.label as string}${box}${description}`);
      lines.push(...(await sketch(node, `${indent}  `)));
    }
    return lines;
  }

  /** Clicks the checkbox of an option, as VS Code reports that. */
  async function check(name: string, state: vscode.TreeItemCheckboxState): Promise<void> {
    await api.switchOptions({ items: [[await row(name), state]] });
  }

  /** The description of a row, as it is now. */
  const describes = async (name: string) => (await itemOf(await row(name))).description;

  const saved = () =>
    fs.readFileSync(workspaceFile('options', 'build', 'options.toml').fsPath, 'utf8');

  async function find(name: string, parent?: Node): Promise<Node | undefined> {
    for (const node of await rows(parent)) {
      const found = node.name === name ? node : await find(name, node);
      if (found) {
        return found;
      }
    }
    return undefined;
  }

  async function row(name: string): Promise<Node> {
    const node = await find(name);
    assert.ok(node, `no row "${name}"`);
    return node;
  }

  /** Makes `example` the current project, loaded. */
  async function show(example: string): Promise<void> {
    await api.store.select(manifest(example));
  }

  /** Picks the entry with this value, and remembers what there was. */
  function pick(value: unknown) {
    const seen: { items: vscode.QuickPickItem[]; options?: vscode.QuickPickOptions } = {
      items: [],
    };
    api.ui.pick = (items, options) => {
      seen.items = items;
      seen.options = options;
      return Promise.resolve(items.find((item) => 'value' in item && item.value === value));
    };
    return seen;
  }

  it('is a view of its own in the activity bar, with its buttons', async () => {
    const extension = vscode.extensions.getExtension('bantunesfranco.forge-build');
    assert.ok(extension);
    const { contributes } = extension.packageJSON as {
      contributes: {
        viewsContainers: { activitybar: { id: string; icon: string }[] };
        views: Record<string, { id: string }[]>;
        commands: { command: string; category: string }[];
        menus: Record<string, { command: string; when?: string; group?: string }[]>;
      };
    };
    const [container] = contributes.viewsContainers.activitybar;
    assert.equal(contributes.views[container.id][0].id, 'forge.sidebar');
    assert.ok(fs.existsSync(vscode.Uri.joinPath(extension.extensionUri, container.icon).fsPath));
    assert.deepEqual(
      contributes.menus['view/title'].map(({ command }) => command),
      ['forge.refresh'],
    );
    assert.deepEqual(contributes.menus['view/item/context'], [
      {
        command: 'forge.editOption',
        when: 'view == forge.sidebar && viewItem == option',
        group: 'inline',
      },
      {
        command: 'forge.run',
        when: 'view == forge.sidebar && viewItem == program',
        group: 'inline@1',
      },
      {
        // A header-only library has nothing to build.
        command: 'forge.build',
        when: 'view == forge.sidebar && viewItem =~ /^(library|program)$/',
        group: 'inline@2',
      },
    ]);
    const registered = await vscode.commands.getCommands(true);
    for (const { command, category } of contributes.commands) {
      assert.ok(registered.includes(command), command);
      assert.equal(category, 'Forge');
      // Each says when the palette has it.
      assert.ok(
        contributes.menus.commandPalette.some((one) => one.command === command && one.when),
        command,
      );
    }
  });

  it('shows examples/testing', async () => {
    await show('testing');
    assert.deepEqual(await sketch(), [
      'Project (testing)',
      'Profile (debug)',
      'Target (all)',
      'Libraries (1)',
      '  textkit (static)',
      'Programs (1)',
      '  testing',
    ]);
    const [project, , , libraries] = await rows();
    const group = await itemOf(libraries);
    assert.equal(group.collapsibleState, vscode.TreeItemCollapsibleState.Expanded);
    assert.equal(group.iconPath, undefined);
    const item = await itemOf(await row('textkit'));
    assert.equal(item.contextValue, 'library');
    assert.equal(item.id, (await row('textkit')).id);
    assert.equal(item.collapsibleState, vscode.TreeItemCollapsibleState.None);
    assert.deepEqual(item.iconPath, new vscode.ThemeIcon('library'));
    assert.equal(item.checkboxState, undefined);
    // Without a tooltip, VS Code reads the label and the description.
    assert.equal(item.accessibilityInformation, undefined);
    // With one, it would read only that.
    const { label } = (await itemOf(project)).accessibilityInformation ?? {};
    assert.equal(label, `Project, testing\n${manifest('testing')}`);
  });

  it('has build, profile and target together in the status bar, in that order', async () => {
    await show('testing');
    const { build, profile, target } = api.statusBar;
    assert.deepEqual(
      [build, profile, target].map(({ text, command }) => [text, command]),
      [
        ['$(tools) Build', 'forge.build'],
        ['debug', 'forge.selectProfile'],
        ['all', 'forge.selectTarget'],
      ],
    );
    assert.equal(profile.tooltip, 'Forge profile: debug. Click to change it.');
    assert.equal(target.tooltip, 'Forge target: all. Click to change it.');
    assert.equal(build.tooltip, 'Build the chosen target with forge');
    // The higher priority is further left, and no other item fits in between.
    const priorities = [build, profile, target].map((item) => item.priority ?? 0);
    const [first, second, third] = priorities;
    assert.ok(first > second && second > third && first - third < 0.1, String(priorities));
    for (const item of [profile, target]) {
      assert.equal(item.alignment, build.alignment);
    }
  });

  it('opens the manifest where a clicked row is written', async () => {
    await show('testing');
    const { command } = await api.sidebar.getTreeItem(await row('textkit'));
    assert.ok(command);
    await vscode.commands.executeCommand(command.command, ...((command.arguments ?? []) as unknown[]));
    const editor = vscode.window.activeTextEditor;
    assert.equal(editor?.document.uri.fsPath, manifest('testing'));
    assert.equal(editor.document.lineAt(editor.selection.active.line).text, '[lib.textkit]');

    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
    await vscode.commands.executeCommand('forge.openManifest', manifest('testing'), null);
    assert.equal(vscode.window.activeTextEditor?.document.uri.fsPath, manifest('testing'));
  });

  it('chooses the profile and the target of each project', async () => {
    await show('testing');
    const profiles = pick('release');
    await vscode.commands.executeCommand('forge.selectProfile');
    assert.deepEqual(
      profiles.items.map(({ label, description }) => [label, description]),
      [
        ['debug', 'current'],
        ['release', undefined],
        ['relwithdebinfo', undefined],
      ],
    );
    assert.equal(api.store.lastGood?.profile, 'release');
    pick('textkit');
    await vscode.commands.executeCommand('forge.selectTarget');
    assert.deepEqual((await sketch()).slice(1, 3), ['Profile (release)', 'Target (textkit)']);
    assert.equal(api.statusBar.profile.text, 'release');
    assert.equal(api.statusBar.target.text, 'textkit');
    assert.equal(api.statusBar.target.tooltip, 'Forge target: textkit. Click to change it.');

    // Closing a picker changes nothing.
    pick(undefined);
    await vscode.commands.executeCommand('forge.selectTarget');
    await vscode.commands.executeCommand('forge.selectProfile');
    assert.deepEqual((await sketch()).slice(1, 3), ['Profile (release)', 'Target (textkit)']);

    const projects = pick(manifest('c-library'));
    await vscode.commands.executeCommand('forge.selectProject');
    assert.equal(projects.items.length, api.store.manifests.length);
    assert.deepEqual((await sketch()).slice(0, 3), [
      'Project (c-library)',
      'Profile (debug)',
      'Target (all)',
    ]);
    assert.equal(api.statusBar.target.text, 'all');

    pick(manifest('testing'));
    await vscode.commands.executeCommand('forge.selectProject');
    assert.deepEqual((await sketch()).slice(1, 3), ['Profile (release)', 'Target (textkit)']);
    pick('debug');
    await vscode.commands.executeCommand('forge.selectProfile');
    pick(null);
    await vscode.commands.executeCommand('forge.selectTarget');
    assert.deepEqual((await sketch()).slice(1, 3), ['Profile (debug)', 'Target (all)']);
  });

  it('switches a bool option with its checkbox', async () => {
    await show('options');
    const box = async () => boxOf(await itemOf(await row('flag')));
    let item = await itemOf(await row('flag'));
    assert.equal(item.contextValue, 'boolOption');
    assert.equal(item.iconPath, undefined);
    assert.equal(item.description, 'default');
    // The text of the row still opens the manifest.
    assert.equal(item.command?.command, 'forge.openManifest');
    assert.deepEqual(await box(), {
      state: Unchecked,
      tooltip: 'flag is off. Click to switch it on.',
      accessibilityInformation: { label: 'flag' },
    });
    assert.equal(
      item.accessibilityInformation?.label,
      "flag, off, default\nbool\nThe manifest's default",
    );

    await check('flag', Checked);
    assert.match(saved(), /^flag = "true"$/m);
    assert.equal((await box()).state, Checked);
    assert.equal((await box()).tooltip, 'flag is on. Click to switch it off.');
    item = await itemOf(await row('flag'));
    assert.equal(item.description, 'changed');
    assert.equal(
      item.accessibilityInformation?.label,
      'flag, on, changed\nbool\nChanged from the default false, saved in build/options.toml',
    );

    await check('flag', Unchecked);
    assert.match(saved(), /^flag = "false"$/m);
    assert.equal((await box()).state, Unchecked);
    assert.equal(await describes('flag'), 'default');
  });

  it('ends in the state that forge has after quick clicks', async () => {
    await show('options');
    for (const states of [
      [Checked, Unchecked],
      [Checked, Unchecked, Checked],
      [Unchecked],
    ]) {
      // None waits for the one before, and the row is that of before the first.
      const node = await row('flag');
      await Promise.all(states.map((state) => api.switchOptions({ items: [[node, state]] })));
      const last = states[states.length - 1];
      assert.match(saved(), new RegExp(`^flag = "${last === Checked}"$`, 'm'));
      assert.equal(boxOf(await itemOf(await row('flag'))).state, last);
    }
  });

  it('draws a checkbox again when the option did not change', async () => {
    await show('options');
    const shown: string[] = [];
    api.ui.error = (message) => Promise.resolve(shown.push(message));
    const real = api.store.setOption.bind(api.store);
    let redrawn = 0;
    const listening = api.sidebar.onDidChangeTreeData?.(() => redrawn++);
    try {
      // VS Code has drawn the box as clicked, so it has to be drawn again.
      api.store.setOption = () => Promise.resolve('no $(zap) today');
      await check('flag', Checked);
      assert.equal(redrawn, 1);
      assert.equal(shown.length, 1);
      assert.equal(shown[0].replaceAll('\u200B', ''), 'forge did not set flag: no $(zap) today');
      assert.ok(!shown[0].includes('$('), shown[0]);
      assert.equal(boxOf(await itemOf(await row('flag'))).state, Unchecked);
      // As when the workspace is not trusted: nothing is changed, and nothing said.
      api.store.setOption = () => Promise.resolve(undefined);
      await check('flag', Checked);
      assert.equal(redrawn, 2);
      assert.equal(shown.length, 1);
    } finally {
      api.store.setOption = real;
      listening?.dispose();
    }
  });

  it('picks the value of an enum option, names as plain text', async () => {
    await show('options');
    const modes = pick('$(zap)');
    await vscode.commands.executeCommand('forge.editOption', await row('mode'));
    for (const { label } of modes.items) {
      assert.ok(!label.includes('$('), label);
    }
    assert.equal(modes.options?.placeHolder, 'Say $(bug) [here](command:x)');
    assert.equal(await describes('mode'), '$(zap) · changed');
    assert.match(saved(), /^mode = "\$\(zap\)"$/m);

    pick(undefined);
    await vscode.commands.executeCommand('forge.editOption', await row('mode'));
    assert.equal(await describes('mode'), '$(zap) · changed');
  });

  it('has a string or int option typed, where empty is a value', async () => {
    await show('options');
    let asked: vscode.InputBoxOptions | undefined;
    const type = (answer: string | undefined) => {
      api.ui.input = (options) => {
        asked = options;
        return Promise.resolve(answer);
      };
    };

    type(undefined);
    await vscode.commands.executeCommand('forge.editOption', await row('text'));
    assert.equal(asked?.value, 'x');
    // An input box draws icons and links in its prompt.
    assert.equal(asked?.prompt?.replaceAll('\u200B', ''), 'Say $(bug) [here](command:x)');
    assert.doesNotMatch(asked?.prompt ?? '', /\$\(|\]\(/);
    assert.equal(await describes('text'), 'x · default');

    type('');
    await vscode.commands.executeCommand('forge.editOption', await row('text'));
    assert.equal(await describes('text'), '"" · changed');

    type('12');
    await vscode.commands.executeCommand('forge.editOption', await row('count'));
    const complaint = await asked?.validateInput?.('1.5');
    assert.match(complaint as string, /whole number/);
    assert.equal(await asked?.validateInput?.('12'), undefined);
    assert.equal(await describes('count'), '12 · changed');
  });

  it('shows why forge refuses a value, and changes nothing', async () => {
    await show('options');
    const before = await sketch();
    const shown: string[] = [];
    api.ui.error = (message) => Promise.resolve(shown.push(message));
    // A whole number, but more than forge holds.
    api.ui.input = () => Promise.resolve('99999999999999999999');
    await vscode.commands.executeCommand('forge.editOption', await row('count'));
    assert.equal(shown.length, 1);
    assert.match(shown[0], /must be an integer/);
    assert.deepEqual(await sketch(), before);
    assert.deepEqual(vscode.languages.getDiagnostics(vscode.Uri.file(manifest('options'))), []);
  });

  it('forgets a chosen profile once the manifest no longer declares it', async () => {
    await show('options');
    pick('tiny');
    await vscode.commands.executeCommand('forge.selectProfile');
    assert.equal(api.statusBar.profile.text, 'tiny');

    const file = manifest('options');
    const good = fs.readFileSync(file, 'utf8');
    fs.writeFileSync(file, good.replace('[profile.tiny]', '[profile.small]'));
    await until(api.store, () => api.store.current?.profile === undefined);
    await until(api.store, () => api.store.lastGood?.profiles.includes('small') === true);
    assert.equal(api.statusBar.profile.text, 'debug');
    assert.deepEqual(vscode.languages.getDiagnostics(vscode.Uri.file(file)), []);
    fs.writeFileSync(file, good);
    await until(api.store, () => api.store.lastGood?.profiles.includes('tiny') === true);
  });
});
