import * as assert from 'node:assert/strict';
import * as path from 'node:path';
import type { Project, TestTable } from '../../src/metadata';
import { testTree, type TestNode } from '../../src/testTree';
import { error, loaded, project, storeOf } from './support';

const A = '/w/a/project.toml';
const B = '/w/b/project.toml';

/** A table of the programs made of these files; without `programs`, of one. */
function table(
  name: string,
  files: string[] | null,
  more: Partial<TestTable> = {},
): TestTable {
  const lib = name.includes('/') ? name.split('/')[0] : null;
  return {
    table: name,
    lib,
    labels: [],
    line: null,
    sources: [],
    programs:
      files === null
        ? [{ name, file: `/w/a/tests/${name}.cpp` }]
        : files.map((file) => ({ name: `${name}/${file}`, file: `/w/a/tests/${file}.cpp` })),
    ...more,
  };
}

const TESTS: Project = project('a', {
  targets: [
    { name: 'engine', kind: 'static', line: 8 },
    { name: 'gui', kind: 'interface', line: 9 },
  ],
  tests: [
    table('engine/unit', ['pool', 'vec'], { labels: ['unit', 'fast'], line: 12 }),
    table('smoke', null, { line: 20 }),
    table('gui/unit', ['pool'], { labels: ['unit'], line: 24 }),
    table('engine/solo', null, { labels: ['slow'], line: 30 }),
    table('scenes', ['loader'], { line: 36 }),
  ],
});

/** The items as text, one line each, indented by depth. */
function sketch(nodes: readonly TestNode[], indent = ''): string[] {
  return nodes.flatMap((node) => {
    const tags = node.tags.length === 0 ? '' : ` [${node.tags.join(' ')}]`;
    const at = `${path.basename(node.file)}${node.line === null ? '' : `:${node.line}`}`;
    return [
      `${indent}${node.kind} ${node.label}${tags} ${at}`,
      ...sketch(node.children, `${indent}  `),
    ];
  });
}

const all = (nodes: readonly TestNode[]): TestNode[] =>
  nodes.flatMap((node) => [node, ...all(node.children)]);

describe('the tree of tests', () => {
  it('is library, then table, then program, in the manifest order', async () => {
    const { store } = await storeOf({ [A]: loaded(TESTS) });
    assert.deepEqual(sketch(testTree(store)), [
      'lib engine project.toml:8',
      '  table unit [unit fast] project.toml:12',
      '    program pool [unit fast] pool.cpp',
      '    program vec [unit fast] vec.cpp',
      // A table without `programs` is its program.
      '  program solo [slow] solo.cpp',
      'program smoke smoke.cpp',
      'lib gui project.toml:9',
      '  table unit [unit] project.toml:24',
      '    program pool [unit] pool.cpp',
      'table scenes project.toml:36',
      '  program loader loader.cpp',
    ]);
  });

  it('names each item as forge does, with an id that stays and is the project\'s', async () => {
    const answers = { [A]: loaded(TESTS), [B]: loaded(TESTS) };
    const { store } = await storeOf(answers);
    const nodes = all(testTree(store));
    assert.deepEqual(
      nodes.map(({ name }) => name),
      [
        'engine',
        'engine/unit',
        'engine/unit/pool',
        'engine/unit/vec',
        'engine/solo',
        'smoke',
        'gui',
        'gui/unit',
        'gui/unit/pool',
        'scenes',
        'scenes/loader',
      ],
    );
    const ids = nodes.map(({ id }) => id);
    assert.equal(new Set(ids).size, ids.length);
    assert.equal(nodes[2].file, path.resolve('/w/a/tests/pool.cpp'));
    assert.equal(nodes[0].file, A);

    answers[A] = loaded(project('a', { tests: [table('smoke', null)] }));
    await store.load(A);
    assert.deepEqual(
      testTree(store).map(({ id }) => id),
      [ids[5]],
    );
    await store.select(B);
    assert.ok(all(testTree(store)).every(({ id }) => !ids.includes(id)));
  });

  it('keeps the last good tests of a broken manifest', async () => {
    const answers = { [A]: loaded(TESTS) };
    const { store } = await storeOf(answers);
    const before = testTree(store);
    assert.equal(before.length, 4);
    answers[A] = loaded(null, [error('unknown key', 3)]);
    await store.load(A);
    assert.deepEqual(testTree(store), before);
  });

  it('has nothing without tests, without a project, or without trust', async () => {
    const empty = await storeOf({ [A]: loaded(project('a')) });
    assert.deepEqual(testTree(empty.store), []);
    const none = await storeOf({});
    assert.deepEqual(testTree(none.store), []);
    const untrusted = await storeOf({ [A]: loaded(TESTS) });
    assert.equal(testTree(untrusted.store).length, 4);
    untrusted.workspace.trusted = false;
    assert.deepEqual(testTree(untrusted.store), []);
  });
});
