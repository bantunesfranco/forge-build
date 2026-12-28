// Finds forge-lsp, keeps the copy of it that runs on Windows, and watches it
// for updates. Needs nothing of VS Code.
import { createHash, randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { ForgeStartError, findProgram, isExecutable, timeout, type Schedule } from './forge';
import type { Problem } from './metadata';

const LSP = { key: 'forge.lspPath', program: 'forge-lsp' };
/** How long between two looks at a program. */
const LOOK_MS = 2_000;
/** How long a copy is left alone, as another window may be about to run it. */
const FRESH_MS = 60_000;

/** There is no forge-lsp to run. */
export class LspMissing extends Error {
  constructor(
    message: string,
    /** Whether `forge.lspPath` is what is wrong, or there is none to be found. */
    readonly kind: 'none' | 'setting',
  ) {
    super(message);
  }
}

/**
 * Where forge-lsp is looked for next to `forge`: with links followed, as a
 * package manager makes them, and then as given.
 */
export function besideForge(
  forge: string,
  platform: NodeJS.Platform = process.platform,
): string[] {
  const name = platform === 'win32' ? `${LSP.program}.exe` : LSP.program;
  let real = forge;
  try {
    real = fs.realpathSync(forge);
  } catch {
    // Gone: what is beside it may not be.
  }
  return [...new Set([real, forge].map((file) => path.join(path.dirname(file), name)))];
}

/**
 * The forge-lsp to run: the one `setting` (`forge.lspPath`) names and no other,
 * else the one beside `forge`, else the one on the PATH.
 */
export function findLsp(
  setting: string | undefined,
  forge: string,
  platform: NodeJS.Platform = process.platform,
): string {
  if (setting?.trim()) {
    try {
      return findProgram(setting, LSP, platform);
    } catch (error) {
      if (!(error instanceof ForgeStartError)) {
        throw error;
      }
      throw new LspMissing(error.message, 'setting');
    }
  }
  const beside = besideForge(forge, platform).find(isExecutable);
  if (beside) {
    return beside;
  }
  try {
    return findProgram('', LSP, platform);
  } catch (error) {
    if (!(error instanceof ForgeStartError)) {
      throw error;
    }
    throw new LspMissing(`there is none beside "${forge}", and ${error.message}`, 'none');
  }
}

/**
 * What to start for `program`. Windows does not let a running program be
 * replaced, so there it is a copy in a folder of `storage` named after its
 * bytes; the copies of other versions go, unless one is running or was asked for
 * just now.
 */
export async function runnable(
  program: string,
  storage: string,
  platform: NodeJS.Platform = process.platform,
): Promise<string> {
  if (platform !== 'win32') {
    return program;
  }
  const bytes = await fs.promises.readFile(program);
  const name = createHash('sha256').update(bytes).digest('hex').slice(0, 16);
  const folders = path.join(storage, 'lsp');
  const copy = path.join(folders, name, `${LSP.program}.exe`);
  const whole = () =>
    fs.promises.readFile(copy).then(
      (there) => there.equals(bytes),
      () => false,
    );
  if (!(await whole())) {
    await fs.promises.mkdir(path.dirname(copy), { recursive: true });
    // Another window may be making it: no one sees a half of it under its name.
    const made = `${copy}.${randomUUID()}`;
    await fs.promises.writeFile(made, bytes);
    try {
      await fs.promises.rename(made, copy);
    } catch (error) {
      await fs.promises.rm(made, { force: true });
      // The other window was first, and runs it.
      if (!(await whole())) {
        throw error;
      }
    }
  }
  // The time of a folder says when its copy was last asked for.
  const now = new Date();
  await fs.promises.utimes(path.dirname(copy), now, now).catch(() => {});
  for (const other of await fs.promises.readdir(folders)) {
    const folder = path.join(folders, other);
    const asked = await fs.promises.stat(folder).then(
      ({ mtimeMs }) => mtimeMs,
      () => 0,
    );
    if (other !== name && now.getTime() - asked > FRESH_MS) {
      await fs.promises.rm(folder, { recursive: true, force: true }).catch(() => {});
    }
  }
  return copy;
}

/** Changes when the file at `file` does; `undefined` while there is none. */
export function stampOf(file: string): string | undefined {
  try {
    const { mtimeMs, size, ino } = fs.statSync(file);
    return `${mtimeMs} ${size} ${ino}`;
  } catch {
    return undefined;
  }
}

/**
 * Calls `onChange` once `file` has become another and then stayed the same for
 * two looks. A file that is gone for a while, as during an update, is no
 * change.
 */
export function watchProgram(
  file: string,
  onChange: () => void,
  schedule: Schedule = timeout,
): { dispose(): void } {
  let known = stampOf(file);
  let last: string | undefined;
  let cancel: () => void;
  const look = () => {
    cancel = schedule(look, LOOK_MS);
    const now = stampOf(file);
    if (now !== undefined && now === last && now !== known) {
      known = now;
      onChange();
    }
    last = now;
  };
  cancel = schedule(look, LOOK_MS);
  return { dispose: () => cancel() };
}

/** What `forge metadata` last told of forge itself. */
export interface ForgeAnswer {
  /** The forge that was asked, and its stamp then. */
  file: string;
  stamp: string | undefined;
  version?: string;
  /** Why it could not say what a project is. */
  problem?: Problem['kind'];
}

/**
 * Whether the server of version `server` and `forge` are known to differ. What
 * another forge said, or this one before an update, tells nothing.
 */
export function versionsDiffer(
  answer: ForgeAnswer | undefined,
  server: string | undefined,
  forge: string,
): boolean {
  return (
    answer?.version !== undefined &&
    server !== undefined &&
    answer.file === forge &&
    answer.stamp === stampOf(forge) &&
    answer.version !== server
  );
}
