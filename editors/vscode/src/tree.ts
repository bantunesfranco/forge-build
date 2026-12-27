// The rows of the sidebar, as data.
import type { Problem, Target } from './metadata';
import { optionState, optionTooltip, valueText } from './options';
import type { ProjectState, ProjectStore } from './projects';
import { projectName, selection } from './selection';
import { oneLine } from './text';

/** Says which menus and buttons a row has. */
export type RowKind =
  | 'warning'
  | 'link'
  | 'project'
  | 'profile'
  | 'target'
  | 'group'
  | 'library'
  | 'headerLibrary'
  | 'program'
  | 'option'
  | 'boolOption';

/** The codicon of each kind of row; a group has its arrow, a bool its checkbox. */
const ICONS: Partial<Record<RowKind, string>> = {
  warning: 'warning',
  project: 'project',
  profile: 'dashboard',
  target: 'target',
  library: 'library',
  headerLibrary: 'file-code',
  program: 'terminal',
  option: 'settings',
};

const LIBRARY: Record<Exclude<Target['kind'], 'bin'>, string> = {
  static: 'static',
  shared: 'shared',
  interface: 'header-only',
};

export interface Node {
  /** Stays the same across refreshes, so VS Code keeps the row as it was. */
  id: string;
  contextValue: RowKind;
  /** Of the project the row is about. */
  manifest: string;
  /** Of a library, program or option. */
  name?: string;
  label: string;
  description?: string;
  tooltip?: string;
  /** A codicon. */
  icon?: string;
  /** Of a row with a checkbox. */
  checked?: boolean;
  /** Run when the row is clicked. */
  command?: { command: string; arguments?: unknown[] };
  children?: Node[];
}

/** The problems that another forge would not have. */
const WANTS_FORGE: readonly Problem['kind'][] = ['missing', 'old', 'olderFormat'];

/** What is wrong, and where to go about it. */
function warnings({ manifest, problem, diagnostics }: ProjectState): Node[] {
  const row = (
    key: string,
    contextValue: 'warning' | 'link',
    message: string,
    command: Node['command'],
  ): Node => ({
    id: `${manifest}|${key}`,
    contextValue,
    manifest,
    label: message.split(/\r?\n/)[0],
    tooltip: message,
    icon: ICONS[contextValue],
    command,
  });

  if (problem) {
    const links = WANTS_FORGE.includes(problem.kind)
      ? [
          row('releases', 'link', 'Get forge 0.5.0 or newer', { command: 'forge.openReleases' }),
          row('setting', 'link', 'Set the path to forge', {
            command: 'workbench.action.openSettings',
            arguments: ['forge.path'],
          }),
        ]
      : [];
    return [
      row('warning', 'warning', problem.message, { command: 'forge.showOutput' }),
      ...links,
    ];
  }
  const error = diagnostics.find(({ severity }) => severity === 'error');
  return error
    ? [
        row('warning', 'warning', error.message, {
          command: 'forge.openManifest',
          arguments: [manifest, error.line],
        }),
      ]
    : [];
}

export function buildTree(store: ProjectStore): Node[] {
  const state = store.current;
  // Without rows VS Code shows the welcome text, which says why.
  if (!store.trusted || !state) {
    return [];
  }
  const { manifest, lastGood: project } = state;
  const rows = warnings(state);
  /** A row about the whole project: a picker or a group. */
  const top = (
    contextValue: 'project' | 'profile' | 'target' | 'group',
    label: string,
    description: string,
    more: Partial<Node>,
  ): Node => ({
    id: `${manifest}|${contextValue === 'group' ? label : contextValue}`,
    contextValue,
    manifest,
    label,
    description,
    icon: ICONS[contextValue],
    ...more,
  });
  if (store.manifests.length > 1) {
    rows.push(
      top('project', 'Project', oneLine(projectName(state)), {
        // One row, whichever project it names.
        id: 'project',
        tooltip: manifest,
        command: { command: 'forge.selectProject' },
      }),
    );
  }
  if (!project) {
    return rows;
  }

  const { profile, target } = selection(state);
  rows.push(
    top('profile', 'Profile', profile, { command: { command: 'forge.selectProfile' } }),
    top('target', 'Target', target ?? 'all', { command: { command: 'forge.selectTarget' } }),
  );

  const named = (
    contextValue: RowKind,
    name: string,
    line: number | null,
    more: Partial<Node> = {},
  ): Node => ({
    // A bool is an option with another menu.
    id: `${manifest}|${contextValue === 'boolOption' ? 'option' : contextValue}|${name}`,
    contextValue,
    manifest,
    name,
    label: name,
    icon: ICONS[contextValue],
    command: { command: 'forge.openManifest', arguments: [manifest, line] },
    ...more,
  });
  const libraries = project.targets.flatMap(({ name, kind, line }) =>
    kind === 'bin'
      ? []
      : [
          named(kind === 'interface' ? 'headerLibrary' : 'library', name, line, {
            description: LIBRARY[kind],
          }),
        ],
  );
  const programs = project.targets
    .filter(({ kind }) => kind === 'bin')
    .map(({ name, line }) => named('program', name, line));
  const options = project.options.map((option) => {
    const { name, type, value, line } = option;
    const bool = type === 'bool';
    return named(bool ? 'boolOption' : 'option', name, line, {
      description: bool
        ? optionState(option)
        : `${oneLine(valueText(value))} · ${optionState(option)}`,
      tooltip: optionTooltip(option),
      ...(bool && { checked: value === 'true' }),
    });
  });
  const groups: [string, Node[]][] = [
    ['Libraries', libraries],
    ['Programs', programs],
    ['Options', options],
  ];
  for (const [label, children] of groups) {
    if (children.length > 0) {
      rows.push(top('group', label, String(children.length), { children }));
    }
  }
  return rows;
}

/** The `when` contexts of the commands and the welcome texts. */
export function contexts(store: ProjectStore): Record<string, boolean> {
  return {
    'forge.noProject': store.searched && store.manifests.length === 0,
    'forge.canSelect': store.trusted && store.lastGood !== undefined,
    'forge.severalProjects': store.trusted && store.manifests.length > 1,
  };
}
