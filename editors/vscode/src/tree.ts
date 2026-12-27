// The rows of the sidebar, as data.
import type { Problem, Target } from './metadata';
import { optionTooltip, valueText } from './options';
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
  | 'option';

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
    ...(contextValue === 'warning' && { icon: 'warning' }),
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
  if (store.manifests.length > 1) {
    rows.push({
      // One row, whichever project it names.
      id: 'project',
      contextValue: 'project',
      manifest,
      label: `Project: ${oneLine(projectName(state))}`,
      tooltip: manifest,
      command: { command: 'forge.selectProject' },
    });
  }
  if (!project) {
    return rows;
  }

  const { profile, target } = selection(state);
  const picker = (contextValue: 'profile' | 'target', label: string, command: string): Node => ({
    id: `${manifest}|${contextValue}`,
    contextValue,
    manifest,
    label,
    command: { command },
  });
  rows.push(
    picker('profile', `Profile: ${profile}`, 'forge.selectProfile'),
    picker('target', `Target: ${target ?? 'all'}`, 'forge.selectTarget'),
  );

  const named = (
    contextValue: RowKind,
    name: string,
    line: number | null,
    more: Partial<Node>,
  ): Node => ({
    id: `${manifest}|${contextValue}|${name}`,
    contextValue,
    manifest,
    name,
    label: name,
    command: { command: 'forge.openManifest', arguments: [manifest, line] },
    ...more,
  });
  const library = ({ name, kind, line }: Target) =>
    named(kind === 'interface' ? 'headerLibrary' : 'library', name, line, {
      ...(kind === 'interface' && { description: 'header-only' }),
      ...(kind === 'shared' && { description: 'shared' }),
    });
  const groups: [string, Node[]][] = [
    ['Libraries', project.targets.filter(({ kind }) => kind !== 'bin').map(library)],
    [
      'Programs',
      project.targets
        .filter(({ kind }) => kind === 'bin')
        .map(({ name, line }) => named('program', name, line, {})),
    ],
    [
      'Options',
      project.options.map((option) =>
        named('option', option.name, option.line, {
          label: `${option.name} = ${oneLine(valueText(option.value))}`,
          tooltip: optionTooltip(option),
        }),
      ),
    ],
  ];
  for (const [label, children] of groups) {
    if (children.length > 0) {
      rows.push({
        id: `${manifest}|${label}`,
        contextValue: 'group',
        manifest,
        label,
        children,
      });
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
