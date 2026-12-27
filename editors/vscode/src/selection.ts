// What is chosen of a project, and what there is to choose from. The store
// remembers the choices; this says what they come to.
import * as path from 'node:path';
import type { Target } from './metadata';
import type { ProjectState, ProjectStore } from './projects';
import { plain } from './text';

/** Forge's profile when none is chosen. */
const DEFAULT_PROFILE = 'debug';

export interface Selection {
  profile: string;
  /** A library or program of the project, or all of them. */
  target: string | null;
}

/** An entry of a picker; its texts are ready to be shown. */
export interface Choice<T> {
  label: string;
  description?: string;
  value: T;
  current: boolean;
}

export function selection({ profile, target, lastGood }: ProjectState): Selection {
  // One that is gone stays remembered, for when it is back. Before forge has
  // answered there is nothing to check it against.
  const gone = lastGood !== undefined && !lastGood.targets.some(({ name }) => name === target);
  return {
    // Forge reports the chosen one, but not yet while it is asked, nor for a
    // manifest that is broken.
    profile: profile ?? lastGood?.profile ?? DEFAULT_PROFILE,
    target: target === undefined || gone ? null : target,
  };
}

export function choice<T>(label: string, value: T, current: boolean, about?: string): Choice<T> {
  const description = [about, current ? 'current' : undefined].filter(Boolean).join(', ');
  return {
    label: plain(label),
    value,
    ...(description && { description: plain(description) }),
    current,
  };
}

export function profileChoices(state: ProjectState): Choice<string>[] {
  const { profile } = selection(state);
  return (state.lastGood?.profiles ?? []).map((name) => choice(name, name, name === profile));
}

const KIND: Record<Target['kind'], string> = {
  static: 'library',
  shared: 'shared library',
  interface: 'header-only library',
  bin: 'program',
};

export function targetChoices(state: ProjectState): Choice<string | null>[] {
  const { target } = selection(state);
  const targets = state.lastGood?.targets ?? [];
  const libraries = targets.filter(({ kind }) => kind !== 'bin');
  const programs = targets.filter(({ kind }) => kind === 'bin');
  return [
    choice('all', null, target === null),
    ...[...libraries, ...programs].map(({ name, kind }) =>
      choice(name, name, name === target, KIND[kind]),
    ),
  ];
}

/** The programs of the project, the chosen one marked. */
export function programChoices(state: ProjectState): Choice<string>[] {
  const { target } = selection(state);
  return (state.lastGood?.targets ?? [])
    .filter(({ kind }) => kind === 'bin')
    .map(({ name }) => choice(name, name, name === target));
}

/** The chosen program, else the only one; `undefined` if one has to be picked. */
export function programToRun(state: ProjectState): string | undefined {
  const programs = programChoices(state);
  return (programs.find(({ current }) => current) ?? (programs.length === 1 ? programs[0] : undefined))
    ?.value;
}

/** What a project is called: by its manifest, once forge has read it. */
export function projectName({ manifest, lastGood }: ProjectState): string {
  return lastGood?.name ?? path.basename(path.dirname(manifest));
}

/** `where` says where a manifest is, to tell projects of one name apart. */
export function projectChoices(
  store: ProjectStore,
  where: (manifest: string) => string,
): Choice<string>[] {
  const current = store.current?.manifest;
  return store.manifests.map((manifest) =>
    choice(
      projectName(store.state(manifest)),
      manifest,
      manifest === current,
      where(manifest),
    ),
  );
}

export function statusTexts({ profile, target }: Selection): { profile: string; target: string } {
  return { profile: `Forge: ${plain(profile)}`, target: `$(target) ${plain(target ?? 'all')}` };
}
