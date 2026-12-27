// `forge metadata`: what forge says a project is. The shapes are those of
// src/metadata.rs; fields that a later forge adds are ignored.
import * as path from 'node:path';
import { ForgeStartError, runForge, type RunForge } from './forge';

/** The `format` this reads. */
const FORMAT = 1;

export interface Metadata {
  format: number;
  forge: string;
  manifest: string;
  root: string;
  /** `null` when the manifest cannot be loaded; `diagnostics` says why. */
  project: Project | null;
  diagnostics: Diagnostic[];
}

export interface Project {
  name: string;
  version: string;
  profile: string;
  profiles: string[];
  platform: { os: string; arch: string; compiler: string };
  options: ProjectOption[];
  targets: Target[];
  tests: TestTable[];
}

export interface ProjectOption {
  name: string;
  type: 'bool' | 'enum' | 'string' | 'int';
  values: string[];
  value: string;
  /** The manifest's; `null` without one on this platform. */
  default: string | null;
  source: 'cli' | 'cache' | 'default';
  doc: string | null;
  line: number | null;
}

export interface Target {
  name: string;
  kind: 'static' | 'shared' | 'interface' | 'bin';
  line: number | null;
}

export interface TestTable {
  table: string;
  lib: string | null;
  labels: string[];
  line: number | null;
  /** What all of its programs are built from; a forge from before it says none. */
  sources?: string[];
  programs: { name: string; file: string }[];
}

export interface Diagnostic {
  severity: 'error' | 'warning' | 'info';
  message: string;
  file: string | null;
  line: number | null;
}

/** Why forge could not say what a project is. */
export interface Problem {
  kind: 'missing' | 'old' | 'newerFormat' | 'olderFormat' | 'failed';
  message: string;
  /** What was run, if forge was. */
  command?: string;
  stderr?: string;
}

export type LoadResult = { metadata: Metadata } | { problem: Problem };

export class MetadataError extends Error {
  constructor(
    readonly kind: 'invalid' | 'newerFormat' | 'olderFormat',
    message: string,
  ) {
    super(message);
  }
}

const isObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

export function parseMetadata(text: string): Metadata {
  const invalid = new MetadataError('invalid', 'forge printed no metadata');
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    throw invalid;
  }
  if (!isObject(value) || typeof value.format !== 'number') {
    throw invalid;
  }
  if (value.format !== FORMAT) {
    const newer = value.format > FORMAT;
    throw new MetadataError(
      newer ? 'newerFormat' : 'olderFormat',
      `forge writes metadata format ${value.format} and the extension reads format ${FORMAT}: ` +
        (newer ? 'update the Forge extension' : 'update forge'),
    );
  }
  const { project, diagnostics } = value;
  const shaped =
    project === null ||
    (isObject(project) &&
      [project.profiles, project.options, project.targets, project.tests].every(Array.isArray));
  if (!shaped || !Array.isArray(diagnostics)) {
    throw invalid;
  }
  return value as unknown as Metadata;
}

/** A value for an option, as `--opt NAME=VALUE` takes it. */
export interface OptionSetting {
  name: string;
  value: string;
}

/**
 * Asks forge about the manifest at `manifest`, in `profile` if one is chosen.
 * With `option`, forge saves that value first, or answers why it cannot.
 */
export async function readMetadata(
  manifest: string,
  {
    profile,
    option,
    run = runForge,
  }: { profile?: string; option?: OptionSetting; run?: RunForge } = {},
): Promise<LoadResult> {
  let stdout = '';
  let stderr = '';
  let result;
  try {
    const args = [
      '-m',
      manifest,
      ...(profile ? ['-p', profile] : []),
      ...(option ? ['--opt', `${option.name}=${option.value}`] : []),
      'metadata',
    ];
    result = await run(args, {
      cwd: path.dirname(manifest),
      killOnStop: true,
      onStdout: (text) => (stdout += text),
      onStderr: (text) => (stderr += text),
    });
  } catch (error) {
    if (!(error instanceof ForgeStartError)) {
      throw error;
    }
    return { problem: { kind: error.missing ? 'missing' : 'failed', message: error.message } };
  }

  // The exit code of a broken manifest is 1, with metadata that says so.
  try {
    return { metadata: parseMetadata(stdout) };
  } catch (error) {
    const { code, command } = result;
    const problem = (kind: Problem['kind'], message: string): LoadResult => ({
      problem: { kind, message, command, stderr: stderr.trim() },
    });
    if (error instanceof MetadataError && error.kind !== 'invalid') {
      return problem(error.kind, error.message);
    }
    // How clap refuses a command it does not have.
    if (code === 2 && !stdout.trimStart().startsWith('{')) {
      return problem('old', 'this forge has no `metadata` command: update forge to 0.5.0 or newer');
    }
    return problem(
      'failed',
      stderr.trim() || `forge metadata exited with code ${code} and printed no metadata`,
    );
  }
}
