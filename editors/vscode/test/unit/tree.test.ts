import * as assert from 'node:assert/strict';
import type { Project, ProjectOption, Target } from '../../src/metadata';
import { ProjectStore } from '../../src/projects';
import { buildTree, contexts, type Node } from '../../src/tree';
import { error, loaded, project, storeOf } from './support';

const A = '/w/a/project.toml';
const B = '/w/b/project.toml';

const target = (name: string, kind: Target['kind'], line: number | null = 1): Target => ({
  name,
  kind,
  line,
});

const option = (more: Partial<ProjectOption> = {}): ProjectOption => ({
  name: 'lib_kind',
  type: 'enum',
  values: ['static', 'shared'],
  value: 'static',
  source: 'default',
  doc: 'How the library is built.',
  line: 12,
  ...more,
});

const FULL: Project = project('testing', {
  targets: [target('textkit', 'static', 19), target('testing', 'bin', 25)],
  options: [option()],
});

/** The rows as text, one line each, indented by depth. */
function sketch(nodes: readonly Node[], indent = ''): string[] {
  return nodes.flatMap((node) => [
    `${indent}${node.label}${node.description ? ` (${node.description})` : ''}`,
    ...sketch(node.children ?? [], `${indent}  `),
  ]);
}

const flat = (nodes: readonly Node[]): Node[] =>
  nodes.flatMap((node) => [node, ...flat(node.children ?? [])]);

const row = (nodes: readonly Node[], label: string): Node => {
  const found = flat(nodes).find((node) => node.label === label);
  assert.ok(found, `no row "${label}" in ${sketch(nodes).join('\n')}`);
  return found;
};

describe('tree', () => {
  it('has the layout of the spec', async () => {
    const { store } = await storeOf({ [A]: loaded(FULL) });
    assert.deepEqual(sketch(buildTree(store)), [
      'Profile: debug',
      'Target: all',
      'Libraries',
      '  textkit',
      'Programs',
      '  testing',
      'Options',
      '  lib_kind = static',
    ]);
    assert.deepEqual(
      flat(buildTree(store)).map((node) => node.contextValue),
      ['profile', 'target', 'group', 'library', 'group', 'program', 'group', 'option'],
    );
  });

  it('marks header-only and shared libraries', async () => {
    const targets = [target('hdr', 'interface'), target('dyn', 'shared')];
    const { store } = await storeOf({ [A]: loaded(project('p', { targets })) });
    const rows = buildTree(store);
    assert.deepEqual(sketch(rows).slice(2), ['Libraries', '  hdr (header-only)', '  dyn (shared)']);
    assert.equal(row(rows, 'hdr').contextValue, 'headerLibrary');
    assert.equal(row(rows, 'dyn').contextValue, 'library');
  });

  it('hides an empty group', async () => {
    const { store } = await storeOf({
      [A]: loaded(project('p', { targets: [target('app', 'bin')] })),
    });
    assert.deepEqual(sketch(buildTree(store)).slice(2), ['Programs', '  app']);
    const bare = await storeOf({ [A]: loaded(project('p')) });
    assert.deepEqual(sketch(buildTree(bare.store)), ['Profile: debug', 'Target: all']);
  });

  it('has a Project row only with several projects', async () => {
    const { store } = await storeOf({ [A]: loaded(project('one')), [B]: loaded(project('two')) });
    assert.deepEqual(sketch(buildTree(store)), ['Project: one', 'Profile: debug', 'Target: all']);
    assert.equal(row(buildTree(store), 'Project: one').contextValue, 'project');
    await store.select(B);
    assert.equal(buildTree(store)[0].label, 'Project: two');
  });

  it('shows each project its own selection', async () => {
    const { store } = await storeOf({ [A]: loaded(FULL), [B]: loaded(FULL) });
    await store.setProfile(A, 'release');
    await store.setTarget(A, 'textkit');
    await store.select(B);
    assert.deepEqual(sketch(buildTree(store)).slice(1, 3), ['Profile: debug', 'Target: all']);
    await store.select(A);
    assert.deepEqual(sketch(buildTree(store)).slice(1, 3), [
      'Profile: release',
      'Target: textkit',
    ]);
  });

  it('puts a warning over the last good content of a broken manifest', async () => {
    const answers = { [A]: loaded(FULL) };
    const { store } = await storeOf(answers);
    const good = sketch(buildTree(store));

    answers[A] = loaded(null, [error('first line\nsecond line', 7), error('another', 9)]);
    await store.load(A);
    const rows = buildTree(store);
    assert.deepEqual(sketch(rows), ['first line', ...good]);
    assert.equal(rows[0].contextValue, 'warning');
    assert.equal(rows[0].icon, 'warning');
    assert.equal(rows[0].tooltip, 'first line\nsecond line');
    assert.deepEqual(rows[0].command, { command: 'forge.openManifest', arguments: [A, 7] });
  });

  it('shows only the warning for a manifest that never loaded, with no line if forge gave none', async () => {
    const { store } = await storeOf({ [A]: loaded(null, [error('unknown toolchain')]) });
    const rows = buildTree(store);
    assert.deepEqual(sketch(rows), ['unknown toolchain']);
    assert.deepEqual(rows[0].command, { command: 'forge.openManifest', arguments: [A, null] });
  });

  it('has no warning row for warnings alone', async () => {
    const { store } = await storeOf({
      [A]: loaded(project('p'), [{ ...error('careful'), severity: 'warning' }]),
    });
    assert.deepEqual(sketch(buildTree(store)), ['Profile: debug', 'Target: all']);
  });

  it('says what is wrong with forge, and where to go', async () => {
    const releases = 'Get forge 0.5.0 or newer';
    const setting = 'Set the path to forge';
    for (const [kind, links] of [
      ['missing', [releases, setting]],
      ['old', [releases, setting]],
      ['olderFormat', [releases, setting]],
      ['newerFormat', []],
      ['failed', []],
    ] as const) {
      const answers = { [A]: loaded(FULL) };
      const { store, host } = await storeOf(answers);
      host.load = () => Promise.resolve({ problem: { kind, message: `it is ${kind}` } });
      await store.load(A);
      const rows = buildTree(store);
      assert.deepEqual(
        sketch(rows).slice(0, links.length + 2),
        [`it is ${kind}`, ...links, 'Profile: debug'],
        kind,
      );
      assert.deepEqual(rows[0].command, { command: 'forge.showOutput' }, kind);
      if (links.length > 0) {
        assert.deepEqual(rows[1].command, { command: 'forge.openReleases' });
        assert.deepEqual(rows[2].command, {
          command: 'workbench.action.openSettings',
          arguments: ['forge.path'],
        });
      }
    }
  });

  it('shows nothing while loading, without a project, or in an untrusted workspace', async () => {
    const none = await storeOf({});
    assert.deepEqual(buildTree(none.store), []);

    const slow = await storeOf({ [A]: loaded(FULL) });
    slow.host.load = () => new Promise(() => {});
    const store = new ProjectStore(slow.host);
    void store.refresh();
    await new Promise(setImmediate);
    assert.deepEqual(store.manifests, [A]);
    assert.deepEqual(buildTree(store), []);

    const untrusted = await storeOf({ [A]: loaded(FULL), [B]: loaded(FULL) });
    untrusted.workspace.trusted = false;
    assert.deepEqual(buildTree(untrusted.store), []);
  });

  it('gives rows ids that stay, and are those of one project only', async () => {
    const answers = { [A]: loaded(FULL), [B]: loaded(FULL) };
    const { store } = await storeOf(answers);
    const ids = () => flat(buildTree(store)).map((node) => node.id);
    const before = ids();
    assert.equal(new Set(before).size, before.length);
    await store.load(A);
    assert.deepEqual(ids(), before);

    // A warning and another value do not move the other rows.
    const changed = { ...FULL, options: [option({ value: 'shared' })] };
    answers[A] = loaded(changed, []);
    await store.load(A);
    assert.deepEqual(ids(), before);

    // Another project has other rows, but for the one that names it.
    await store.select(B);
    assert.deepEqual(
      ids().filter((id) => before.includes(id)),
      ['project'],
    );
  });

  it('opens the manifest at a row, and the pickers from the first rows', async () => {
    const targets = [target('textkit', 'static', 19), target('app', 'bin', null)];
    const { store } = await storeOf({
      [A]: loaded(project('p', { targets, options: [option()] })),
      [B]: loaded(FULL),
    });
    const rows = buildTree(store);
    const open = (line: number | null) => ({
      command: 'forge.openManifest',
      arguments: [A, line],
    });
    assert.deepEqual(row(rows, 'textkit').command, open(19));
    assert.deepEqual(row(rows, 'app').command, open(null));
    assert.deepEqual(row(rows, 'lib_kind = static').command, open(12));
    assert.deepEqual(row(rows, 'Project: p').command, { command: 'forge.selectProject' });
    assert.deepEqual(row(rows, 'Profile: debug').command, { command: 'forge.selectProfile' });
    assert.deepEqual(row(rows, 'Target: all').command, { command: 'forge.selectTarget' });
    for (const label of ['textkit', 'app', 'lib_kind = static']) {
      const node = row(rows, label);
      assert.equal(node.manifest, A);
      assert.equal(node.name, label.split(' ')[0]);
    }
  });

  it('keeps the names and texts of a manifest as they are written', async () => {
    const doc = 'Say $(bug) here\nand [click](command:x)';
    const { store } = await storeOf({
      [A]: loaded(
        project('p', { options: [option({ value: '$(zap)', doc }), option({ name: 'e', value: '' })] }),
      ),
    });
    const rows = buildTree(store);
    // Tree labels and string tooltips show their text as it is.
    const zap = row(rows, 'lib_kind = $(zap)');
    assert.ok(zap.tooltip?.startsWith(`${doc}\n`), zap.tooltip);
    row(rows, 'e = ""');
  });

  it('tells VS Code which commands can work', async () => {
    const none = await storeOf({});
    assert.deepEqual(contexts(none.store), {
      'forge.noProject': true,
      'forge.canSelect': false,
      'forge.severalProjects': false,
    });
    const two = await storeOf({ [A]: loaded(FULL), [B]: loaded(FULL) });
    assert.deepEqual(contexts(two.store), {
      'forge.noProject': false,
      'forge.canSelect': true,
      'forge.severalProjects': true,
    });
    two.workspace.trusted = false;
    assert.deepEqual(contexts(two.store), {
      'forge.noProject': false,
      'forge.canSelect': false,
      'forge.severalProjects': false,
    });
    // Before the first search, that there is no project is not known.
    const unsearched = new ProjectStore(none.host);
    assert.equal(contexts(unsearched)['forge.noProject'], false);
  });
});
