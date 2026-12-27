import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

// This runs from out/unit/ (and, for the VS Code tests, out/vscode/).
export const root = path.resolve(__dirname, '..', '..');

export const exe = (name: string): string => (process.platform === 'win32' ? `${name}.exe` : name);

/** The forge the tests run: FORGE_BIN, else the debug build of this repository. */
export function forgeBin(): string {
  const bin = path.resolve(
    process.env.FORGE_BIN || path.join(root, '..', '..', 'target', 'debug', exe('forge')),
  );
  if (!fs.existsSync(bin)) {
    throw new Error(
      `no forge at ${bin}: run \`cargo build --locked\` in the repository root, or set FORGE_BIN`,
    );
  }
  return bin;
}

/** A new directory, by the name the file system has for it, not a short or linked one. */
export function tempDir(): string {
  return fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'forge-vscode-')));
}

/** Removes a `tempDir`; Windows lets go of a process's files a moment after it ends. */
export function remove(dir: string): void {
  fs.rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
}

export interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
}

export function deferred<T = void>(): Deferred<T> {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}
