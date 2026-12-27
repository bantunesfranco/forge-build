// Why does this rebuild: which project a source is of, and what `forge explain`
// says about it. It needs nothing of VS Code.
import * as path from 'node:path';
import { forgeArgs, forgeOutput, pathArg, prepare, type BuildHost } from './build';
import { runForge, type RunForge, type StopToken } from './forge';
import { isInside } from './projects';

/** What forge compiles, by case (src/lang.rs); package.json's menus say the same. */
const SOURCE = /[^\\/]\.(c|cc|cpp|cxx)$/;

export function isSource(file: string): boolean {
  return SOURCE.test(file);
}

/** The manifest of the deepest project folder that contains the file. */
export function projectOf(manifests: readonly string[], file: string): string | undefined {
  const depth = (manifest: string) => path.dirname(manifest).length;
  return manifests
    .filter((manifest) => isInside(path.dirname(manifest), file))
    .sort((a, b) => depth(b) - depth(a))[0];
}

/**
 * The path of the tab for a source: its name is the tab's title, and ends so
 * that VS Code does not take the tab for C or C++.
 */
export function explainTitle(file: string): string {
  return `${file} (explain)`;
}

/**
 * What `forge explain` says about the source in the project; `undefined` if
 * `token` stopped it. It may fetch dependencies and writes into `build/`, so
 * it takes the project's turn like a build.
 */
export async function explain(
  host: BuildHost,
  manifest: string,
  file: string,
  token: StopToken,
  log: (text: string) => void,
  run: RunForge = runForge,
): Promise<string | undefined> {
  // Saved files and the compiler's environment: without it, forge would say
  // that the compiler or a variable it watches has changed.
  const ready = await prepare(host, manifest, token);
  if (!ready) {
    return undefined;
  }
  const cwd = path.dirname(manifest);
  // A path even for `bin.c`, which forge would else take for the program `c`.
  const args = forgeArgs(ready.state, 'explain', pathArg(cwd, file));
  return forgeOutput(args, { cwd, env: ready.env, token }, log, run);
}
