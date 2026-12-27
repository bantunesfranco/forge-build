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
  default: 'static',
  source: 'default',
  doc: 'How the library is built.',
  line: 12,
  ...more,
});

const FULL: Project = project('testing', {
  targets: [target('textkit', 'static', 19), target('testing', 'bin', 25)],
  options: [option()],
});

const flag = (more: Partial<ProjectOption> = {}): ProjectOption =>
  option({
    name: 'use_simd',
    type: 'bool',
    values: [],
    value: 'true',
    default: 'true',
    doc: null,
    line: 16,
    ...more,
  });

/** The rows as text, one line each, indented by depth; a checkbox after the label. */
function sketch(nodes: readonly Node[], indent = ''): string[] {
  return nodes.flatMap((node) => {
    const box = node.checked === undefined ? '' : node.checked ? ' [x]' : ' [ ]';
    const description = node.description === undefined ? '' : ` (${node.description})`;
    return [
      `${indent}${node.label}${box}${description}`,
      ...sketch(node.children ?? [], `${indent}  `),
    ];
  });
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
    const targets = [
      target('vec', 'static'),
      target('geometry', 'shared'),
      target('hdr', 'interface'),
      target('shared-library', 'bin'),
    ];
    const options = [option({ value: 'shared' }), flag()];
    const { store } = await storeOf({ [A]: loaded(project('p', { targets, options })) });
    assert.deepEqual(sketch(buildTree(store)), [
      'Profile (debug)',
      'Target (all)',
      'Libraries (3)',
      '  vec (static)',
      '  geometry (shared)',
      '  hdr (header-only)',
      'Programs (1)',
      '  shared-library',
      'Options (2)',
      '  lib_kind (shared · changed)',
      '  use_simd [x] (default)',
    ]);
    assert.deepEqual(
      flat(buildTree(store)).map((node) => node.contextValue),
      [
        'profile',
        'target',
        'group',
        'library',
        'library',
        'headerLibrary',
        'group',
        'program',
        'group',
        'option',
        'boolOption',
      ],
    );
    // A bool is still an option in its id, so that VS Code keeps the row.
    assert.equal(row(buildTree(store), 'use_simd').id, `${A}|option|use_simd`);
    assert.equal(row(buildTree(store), 'lib_kind').id, `${A}|option|lib_kind`);
  });

  it('has an icon for every kind of row, but a checkbox and the groups', async () => {
    const targets = [target('s', 'static'), target('h', 'interface'), target('app', 'bin')];
    const full = project('p', { targets, options: [option(), flag()] });
    const { store } = await storeOf({ [A]: loaded(full), [B]: loaded(FULL) });
    assert.deepEqual(
      Object.fromEntries(flat(buildTree(store)).map((node) => [node.contextValue, node.icon])),
      {
        project: 'project',
        profile: 'dashboard',
        target: 'target',
        group: undefined,
        library: 'library',
        headerLibrary: 'file-code',
        program: 'terminal',
        option: 'settings',
        boolOption: undefined,
      },
    );
  });

  it('says of each option whether its value is the default or was changed', async () => {
    const options = [
      option({ name: 'a' }),
      // Saved, and the same as the default.
      option({ name: 'b', source: 'cache' }),
      option({ name: 'c', value: 'shared', source: 'cache' }),
      option({ name: 'd', value: 'shared', default: null, source: 'cache' }),
      option({ name: 'e', value: '', default: '' }),
      option({ name: 'f', value: 'one\ntwo', default: '' }),
      flag({ name: 'g', value: 'false' }),
      flag({ name: 'h', value: 'false', default: 'false', source: 'cli' }),
      flag({ name: 'i', default: null, source: 'cache' }),
    ];
    const { store } = await storeOf({ [A]: loaded(project('p', { options })) });
    assert.deepEqual(sketch(buildTree(store)).slice(3), [
      '  a (static · default)',
      '  b (static · default)',
      '  c (shared · changed)',
      '  d (shared · no default)',
      '  e ("" · default)',
      '  f (one two · changed)',
      '  g [ ] (changed)',
      '  h [ ] (default)',
      '  i [x] (no default)',
    ]);
  });

  it('marks header-only and shared libraries', async () => {
    const targets = [target('hdr', 'interface'), target('dyn', 'shared')];
    const { store } = await storeOf({ [A]: loaded(project('p', { targets })) });
    const rows = buildTree(store);
    assert.deepEqual(sketch(rows).slice(2), [
      'Libraries (2)',
      '  hdr (header-only)',
      '  dyn (shared)',
    ]);
    assert.equal(row(rows, 'hdr').contextValue, 'headerLibrary');
    assert.equal(row(rows, 'dyn').contextValue, 'library');
  });

  it('hides an empty group', async () => {
    const { store } = await storeOf({
      [A]: loaded(project('p', { targets: [target('app', 'bin')] })),
    });
    assert.deepEqual(sketch(buildTree(store)).slice(2), ['Programs (1)', '  app']);
    const bare = await storeOf({ [A]: loaded(project('p')) });
    assert.deepEqual(sketch(buildTree(bare.store)), ['Profile (debug)', 'Target (all)']);
  });

  it('has a Project row only with several projects', async () => {
    const { store } = await storeOf({ [A]: loaded(project('one')), [B]: loaded(project('two')) });
    assert.deepEqual(sketch(buildTree(store)), [
      'Project (one)',
      'Profile (debug)',
      'Target (all)',
    ]);
    assert.equal(row(buildTree(store), 'Project').contextValue, 'project');
    await store.select(B);
    assert.equal(buildTree(store)[0].description, 'two');
  });

  it('shows each project its own selection', async () => {
    const { store } = await storeOf({ [A]: loaded(FULL), [B]: loaded(FULL) });
    await store.setProfile(A, 'release');
    await store.setTarget(A, 'textkit');
    await store.select(B);
    assert.deepEqual(sketch(buildTree(store)).slice(1, 3), ['Profile (debug)', 'Target (all)']);
    await store.select(A);
    assert.deepEqual(sketch(buildTree(store)).slice(1, 3), [
      'Profile (release)',
      'Target (textkit)',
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
    assert.deepEqual(sketch(buildTree(store)), ['Profile (debug)', 'Target (all)']);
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
        [`it is ${kind}`, ...links, 'Profile (debug)'],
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
      [A]: loaded(project('p', { targets, options: [option(), flag()] })),
      [B]: loaded(FULL),
    });
    const rows = buildTree(store);
    const open = (line: number | null) => ({
      command: 'forge.openManifest',
      arguments: [A, line],
    });
    assert.deepEqual(row(rows, 'textkit').command, open(19));
    assert.deepEqual(row(rows, 'app').command, open(null));
    assert.deepEqual(row(rows, 'lib_kind').command, open(12));
    assert.deepEqual(row(rows, 'use_simd').command, open(16));
    assert.deepEqual(row(rows, 'Project').command, { command: 'forge.selectProject' });
    assert.deepEqual(row(rows, 'Profile').command, { command: 'forge.selectProfile' });
    assert.deepEqual(row(rows, 'Target').command, { command: 'forge.selectTarget' });
    for (const name of ['textkit', 'app', 'lib_kind', 'use_simd']) {
      const node = row(rows, name);
      assert.equal(node.manifest, A);
      assert.equal(node.name, name);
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
    const zap = row(rows, 'lib_kind');
    assert.equal(zap.description, '$(zap) · changed');
    assert.ok(zap.tooltip?.startsWith(`${doc}\n`), zap.tooltip);
    assert.equal(row(rows, 'e').description, '"" · changed');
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
