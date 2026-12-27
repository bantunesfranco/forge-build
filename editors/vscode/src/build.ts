// What happens between a request to build and forge's exit. Run and test start
// the same way, with `prepare`. It needs nothing of VS Code.
import * as path from 'node:path';
import { CompilerOutputParser, type Problem } from './compilerOutput';
import { runForge, type RunForge, type StopToken } from './forge';
import { unlessStopped } from './operations';
import type { ProjectState } from './projects';
import { selection } from './selection';

/** How forge ends when it is interrupted. */
const STOPPED = 130;

export interface BuildHost {
  trusted(): boolean;
  /** Saves every changed file; `false` if one was not saved. */
  save(): PromiseLike<boolean>;
  /** Asks forge about the manifest again, and gives what it is now. */
  read(manifest: string): Promise<ProjectState>;
  /** `VisualStudio.visualStudioEnv`. */
  environment(compiler: string): Promise<NodeJS.ProcessEnv | undefined>;
}

export interface Ready {
  state: ProjectState;
  /** For forge, instead of this process's environment. */
  env: NodeJS.ProcessEnv | undefined;
}

/**
 * What every build, run and test does before it starts forge: the files are
 * saved, forge is asked about the project and the environment that its compiler
 * needs is loaded. `undefined` if `token` stopped it meanwhile; it rejects with
 * why forge must not be started.
 */
export async function prepare(
  host: BuildHost,
  manifest: string,
  token: StopToken,
): Promise<Ready | undefined> {
  if (!host.trusted()) {
    throw new Error('forge runs only in trusted workspaces');
  }
  const saved = await unlessStopped(host.save(), token);
  if (token.isCancellationRequested) {
    return undefined;
  }
  if (!saved) {
    throw new Error('not every file could be saved');
  }
  const state = await unlessStopped(host.read(manifest), token);
  const compiler = state?.lastGood?.platform.compiler;
  // Without a compiler the manifest is broken, which forge will say.
  const env =
    compiler === undefined
      ? undefined
      : await unlessStopped(host.environment(compiler), token);
  return state && !token.isCancellationRequested ? { state, env } : undefined;
}

/** The arguments of a forge command for the project, in its chosen profile. */
export function forgeArgs({ manifest, profile }: ProjectState, ...command: string[]): string[] {
  return ['-m', manifest, ...(profile ? ['-p', profile] : []), ...command];
}

export interface BuildOutput {
  /** What forge prints, as it comes. */
  text(chunk: string): void;
  /** Every problem of this build so far: at its start, none. */
  problems(all: readonly Problem[]): void;
}

/**
 * Reads the stderr of a build of the project at `root`, where forge writes what
 * compilers print, and gives `publish` every problem so far whenever there are
 * more: at once none, and at the end all.
 */
export function readProblems(root: string, publish: (all: readonly Problem[]) => void) {
  // Forge writes each task's output in one piece, so no line is cut by another.
  const parser = new CompilerOutputParser(root);
  const all: Problem[] = [];
  const add = (found: Problem[]) => {
    all.push(...found);
    if (found.length > 0) {
      publish(all);
    }
  };
  publish(all);
  return {
    push: (chunk: Uint8Array) => add(parser.push(chunk)),
    end: () => {
      all.push(...parser.end());
      // Also for the notes that came after their problem was given.
      publish(all);
    },
  };
}

/**
 * Builds the target `name` of the project, else the chosen one, and returns
 * forge's exit code.
 */
export async function buildProject(
  host: BuildHost,
  manifest: string,
  name: string | undefined,
  output: BuildOutput,
  token: StopToken,
  run: RunForge = runForge,
): Promise<number> {
  const ready = await prepare(host, manifest, token);
  if (!ready) {
    return STOPPED;
  }
  const { state, env } = ready;
  const target = name ?? selection(state).target;
  const args = forgeArgs(
    state,
    'build',
    ...(target === null ? [] : [target]),
    '--interrupt-on-stdin-close',
  );
  const problems = readProblems(state.root ?? path.dirname(manifest), (all) =>
    output.problems(all),
  );
  const text = (chunk: string) => output.text(chunk);
  const { code } = await run(args, {
    cwd: path.dirname(manifest),
    env,
    token,
    onStdout: text,
    onStderr: text,
    onStderrBytes: problems.push,
  });
  problems.end();
  return code;
}
