// The items of the Testing panel, as data.
import * as path from 'node:path';
import type { ProjectStore } from './projects';

export type TestKind = 'lib' | 'table' | 'program';

export interface TestNode {
  /** Stays the same across refreshes, so that results stay too. */
  id: string;
  kind: TestKind;
  /** Of the library, table or program, as forge knows it. */
  name: string;
  label: string;
  tags: string[];
  /** Absolute: a program's source, else the manifest. */
  file: string;
  /** Of the manifest, from 1; `null` without one, and for a source. */
  line: number | null;
  children: TestNode[];
}

export const testId = (manifest: string, kind: TestKind, name: string): string =>
  `${manifest}|${kind}|${name}`;

/** The current project's tests: library, then test table, then program. */
export function testTree(store: ProjectStore): TestNode[] {
  const state = store.current;
  if (!store.trusted || !state?.lastGood) {
    return [];
  }
  const { manifest, lastGood } = state;
  const root = state.root ?? path.dirname(manifest);
  const node = (
    kind: TestKind,
    name: string,
    label: string,
    more: Partial<TestNode>,
  ): TestNode => ({
    id: testId(manifest, kind, name),
    kind,
    name,
    label,
    tags: [],
    file: manifest,
    line: null,
    children: [],
    ...more,
  });

  const roots: TestNode[] = [];
  const libraries = new Map<string, TestNode>();
  for (const { table, lib, labels, line, programs } of lastGood.tests) {
    const label = lib === null ? table : table.slice(lib.length + 1);
    const program = ({ name, file }: { name: string; file: string }, label: string) =>
      node('program', name, label, { tags: labels, file: path.resolve(root, file) });
    // A table without `programs` is one program, which has the table's name.
    const made =
      programs.length === 1 && programs[0].name === table
        ? program(programs[0], label)
        : node('table', table, label, {
            tags: labels,
            line,
            children: programs.map((one) => program(one, one.name.slice(table.length + 1))),
          });
    if (lib === null) {
      roots.push(made);
      continue;
    }
    let parent = libraries.get(lib);
    if (!parent) {
      const declared = lastGood.targets.find(({ name }) => name === lib);
      parent = node('lib', lib, lib, { line: declared?.line ?? null });
      libraries.set(lib, parent);
      roots.push(parent);
    }
    parent.children.push(made);
  }
  return roots;
}
