// Finds forge, runs it and stops it. It is never started through a shell, and
// never looked for in the project folder or the current directory.
import { spawn, type ChildProcess, type ChildProcessWithoutNullStreams } from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import type { Readable } from 'node:stream';
import { StringDecoder } from 'node:string_decoder';

/** What a `vscode.CancellationToken` is, as far as this needs one. */
export interface StopToken {
  readonly isCancellationRequested: boolean;
  onCancellationRequested(listener: () => void): { dispose(): void };
}

/** Calls `run` after `ms`; the result cancels that. */
export type Schedule = (run: () => void, ms: number) => () => void;

export const timeout: Schedule = (run, ms) => {
  const timer = setTimeout(run, ms);
  return () => clearTimeout(timer);
};

export interface RunOptions {
  cwd: string;
  /** Instead of this process's environment. */
  env?: NodeJS.ProcessEnv;
  /** Gets what `RunResult.command` will say, when forge is about to start. */
  onStart?: (command: string) => void;
  onStdout?: (text: string) => void;
  onStderr?: (text: string) => void;
  /** Stdout as forge wrote it, in the same pieces. */
  onStdoutBytes?: (chunk: Buffer) => void;
  /** Stderr as forge wrote it, in the same pieces. */
  onStderrBytes?: (chunk: Buffer) => void;
  /**
   * Stopping closes forge's stdin, which `--interrupt-on-stdin-close` takes as
   * Ctrl-C (the caller passes it), and kills forge, with what it started, if it
   * then does not end.
   */
  token?: StopToken;
  /** For a command without that flag: stopping kills it at once. */
  killOnStop?: boolean;
  /** For tests: the timers. */
  schedule?: Schedule;
  /** For tests: what to run instead of forge. */
  command?: readonly string[];
}

export interface RunResult {
  /** 128 plus the signal's number for a process that a signal ended. */
  code: number;
  /** What was run, for a log. */
  command: string;
}

export type RunForge = (args: string[], opts: RunOptions) => Promise<RunResult>;

export class ForgeStartError extends Error {
  constructor(
    message: string,
    /** There is no forge where `forge.path` says. */
    readonly missing: boolean,
  ) {
    super(message);
  }
}

const KILL_AFTER_MS = 10_000;
/** How long the output of an ended forge may stay open. */
const DRAIN_MS = 2_000;

let readSetting: () => string | undefined = () => undefined;
let found: { setting: string | undefined; file: string } | undefined;
/** Everything was stopped: nothing may start any more. */
let shutDown = false;

/** Where the `forge.path` setting is read from; the extension starts with it. */
export function useForgeSetting(read: () => string | undefined): void {
  readSetting = read;
  found = undefined;
  shutDown = false;
}

/** A program that a setting names, for `findProgram` and what it says. */
export interface Wanted {
  /** The setting, as `forge.path`. */
  key: string;
  /** What is looked up on the PATH when the setting is empty. */
  program: string;
}

/**
 * The absolute path of the forge that `setting` means: a path, which must be
 * absolute, or a name (`forge` if empty) to look up on the PATH.
 */
export function findForge(
  setting: string | undefined,
  /** For tests: the system this window runs on. */
  platform: NodeJS.Platform = process.platform,
): string {
  return findProgram(setting, { key: 'forge.path', program: 'forge' }, platform);
}

/** As `findForge`, for any program that a setting names. */
export function findProgram(
  setting: string | undefined,
  { key, program }: Wanted,
  platform: NodeJS.Platform = process.platform,
): string {
  const windows = platform === 'win32';
  const name = setting?.trim() || program;
  // On Windows a path without a drive depends on the current directory too.
  const absolute = (file: string) =>
    windows ? /^([a-z]:[\\/]|[\\/]{2})/i.test(file) : path.isAbsolute(file);
  const missing = (why: string) => new ForgeStartError(why, true);

  if (/[\\/]/.test(name)) {
    // A drive or a share where there are none, or a path from the root of
    // Linux or macOS on Windows.
    if (windows ? /^\/(?!\/)/.test(name) : /^([a-z]:[\\/]|\\\\)/i.test(name)) {
      throw missing(ofAnotherSystem(name, { key, program }, platform));
    }
    if (!absolute(name)) {
      throw missing(`${key} must be an absolute path or a name on the PATH, not "${name}"`);
    }
    // Anything else would need a shell.
    if (windows && !/\.exe$/i.test(name)) {
      throw missing(`${key} must name an .exe, not "${name}"`);
    }
    if (!isExecutable(name)) {
      throw missing(`there is no ${program} at "${name}"`);
    }
    return name;
  }
  const file = windows && !/\.exe$/i.test(name) ? `${name}.exe` : name;
  for (const entry of (process.env.PATH ?? '').split(path.delimiter)) {
    const dir = entry.replaceAll('"', '');
    // A relative entry is relative to the current directory.
    if (absolute(dir) && isExecutable(path.join(dir, file))) {
      return path.join(dir, file);
    }
  }
  throw missing(`"${file}" is not on the PATH`);
}

/**
 * For a path that no window of this system can use. VS Code can give a remote
 * window the user settings of the local one; its Remote settings win over them.
 * The first words are what the sidebar's row has room for.
 */
function ofAnotherSystem(
  name: string,
  { key, program }: Wanted,
  platform: NodeJS.Platform,
): string {
  const why =
    platform === 'win32'
      ? `${key} is a Linux or macOS path, but this window runs on Windows. ` +
        `Set it to a Windows path or to "${program}" (the one on the PATH): in the user ` +
        'settings, or in a remote window in its Remote settings.'
      : `${key} is a Windows path, but this window runs on ` +
        `${platform === 'darwin' ? 'macOS' : 'Linux'}. Set it in this window's Remote ` +
        `settings ("${program}" finds the one on the PATH); VS Code can apply user ` +
        'settings to remote windows too.';
  return `${why} It is "${name}".`;
}

export function isExecutable(file: string): boolean {
  try {
    fs.accessSync(file, fs.constants.X_OK);
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
}

/**
 * The forge to run, for what starts it itself, such as a terminal. It looks
 * again when the setting changed, or forge was not there the last time.
 */
export function forgePath(): string {
  const setting = readSetting();
  if (!found || found.setting !== setting) {
    found = { setting, file: findForge(setting) };
  }
  return found.file;
}

const running = new Set<{ stop(): void; ended: Promise<void> }>();

/**
 * Stops everything that runs, and waits until it has ended. What is run after
 * this ends at once, as if it was stopped.
 */
export async function stopAllForge(): Promise<void> {
  shutDown = true;
  const all = [...running];
  all.forEach((one) => one.stop());
  await Promise.all(all.map((one) => one.ended));
}

/** Gives what a stream holds as bytes, and decoded with characters kept whole. */
function listen(
  stream: Readable,
  onText?: (text: string) => void,
  onBytes?: (chunk: Buffer) => void,
): void {
  const decoder = new StringDecoder('utf8');
  const give = (text: string) => {
    if (text) {
      onText?.(text);
    }
  };
  stream.on('data', (chunk: Buffer) => {
    onBytes?.(chunk);
    give(decoder.write(chunk));
  });
  stream.on('end', () => give(decoder.end()));
}

/**
 * Kills forge and what it started: a compiler that went on would write into the
 * build folder while the next build does. Resolves once it is done.
 */
function killTree(child: ChildProcess): Promise<void> {
  const { pid } = child;
  // Once it has ended, its id may be another's.
  if (pid === undefined || child.exitCode !== null || child.signalCode !== null) {
    return Promise.resolve();
  }
  if (process.platform !== 'win32') {
    try {
      // The group that forge leads, which its compilers are in.
      process.kill(-pid, 'SIGKILL');
    } catch {
      child.kill('SIGKILL');
    }
    return Promise.resolve();
  }
  // Windows ends one process at a time; taskkill follows the tree.
  const root = process.env.SystemRoot ?? 'C:\\Windows';
  const taskkill = path.join(root, 'System32', 'taskkill.exe');
  return new Promise((done) => {
    const end = (failed: boolean) => {
      if (failed) {
        child.kill('SIGKILL');
      }
      done();
    };
    const args = ['/pid', String(pid), '/t', '/f'];
    spawn(taskkill, args, { stdio: 'ignore', windowsHide: true })
      .on('error', () => end(true))
      .on('exit', (code) => end(code !== 0));
  });
}

/**
 * Runs forge with `args`. Its stdin stays open until it ends or is stopped.
 * Any exit code is a result; it rejects with a `ForgeStartError` when forge
 * cannot be started.
 */
export function runForge(args: string[], opts: RunOptions): Promise<RunResult> {
  return new Promise((resolve, reject) => {
    const [file, ...rest] = [...(opts.command ?? [forgePath()]), ...args];
    const command = [file, ...rest]
      .map((arg) => (/^[^\s"]+$/.test(arg) ? arg : `"${arg}"`))
      .join(' ');
    if (shutDown || opts.token?.isCancellationRequested) {
      // As forge ends when it is interrupted.
      resolve({ code: 130, command });
      return;
    }

    const cannotStart = (error: NodeJS.ErrnoException) => {
      // Node.js says ENOENT for a missing cwd as well.
      const missing = error.code === 'ENOENT' && !fs.existsSync(file);
      if (missing) {
        found = undefined;
      }
      return new ForgeStartError(`cannot start ${command}: ${error.message}`, missing);
    };
    opts.onStart?.(command);
    let child: ChildProcessWithoutNullStreams;
    try {
      child = spawn(file, rest, {
        cwd: opts.cwd,
        env: opts.env,
        windowsHide: true,
        // On Unix a process group of its own, to kill it with its compilers.
        detached: process.platform !== 'win32',
      });
    } catch (error) {
      reject(cannotStart(error as NodeJS.ErrnoException));
      return;
    }

    const schedule = opts.schedule ?? timeout;
    let cancelKill: (() => void) | undefined;
    let cancelDrain: (() => void) | undefined;
    let stopped = false;
    let killed = Promise.resolve();
    const kill = () => {
      killed = killTree(child);
    };
    const stop = () => {
      if (stopped) {
        return;
      }
      stopped = true;
      if (opts.killOnStop) {
        kill();
      } else {
        child.stdin.end();
        cancelKill = schedule(kill, KILL_AFTER_MS);
      }
    };
    let end!: () => void;
    const run = { stop, ended: new Promise<void>((done) => (end = done)) };
    running.add(run);
    const listening = opts.token?.onCancellationRequested(stop);
    const forget = () => {
      cancelKill?.();
      cancelDrain?.();
      listening?.dispose();
      running.delete(run);
      end();
    };

    // It may end without reading its stdin.
    child.stdin.on('error', () => {});
    listen(child.stdout, opts.onStdout, opts.onStdoutBytes);
    listen(child.stderr, opts.onStderr, opts.onStderrBytes);
    child.on('error', (error) => {
      // Without a pid it never started; else a kill failed.
      if (child.pid === undefined) {
        forget();
        reject(cannotStart(error));
      }
    });
    child.on('exit', () => {
      cancelKill?.();
      // A process it started can hold the pipes open, and 'close' waits for them.
      cancelDrain = schedule(() => {
        child.stdout.destroy();
        child.stderr.destroy();
      }, DRAIN_MS);
    });
    child.on('close', (code, signal) => {
      // Not before what was killed with it has been.
      void killed.then(() => {
        forget();
        resolve({ code: code ?? 128 + (signal ? os.constants.signals[signal] : 0), command });
      });
    });
  });
}
