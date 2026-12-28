import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { prepare, type BuildHost } from '../../src/build';
import { useForgeSetting, type Schedule } from '../../src/forge';
import { readMetadata, type Diagnostic, type LoadResult, type Project } from '../../src/metadata';
import { Stopper } from '../../src/operations';
import { ProjectStore, type Host } from '../../src/projects';
import { VisualStudio, VisualStudioError } from '../../src/visualStudio';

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

/** The forge-lsp of the same build, which cargo puts beside forge. */
export function lspBin(): string {
  const bin = path.join(path.dirname(forgeBin()), exe('forge-lsp'));
  if (!fs.existsSync(bin)) {
    throw new Error(`no forge-lsp at ${bin}: run \`cargo build --locked\` in the repository root`);
  }
  return bin;
}

// A test uses nothing of the user's PC by accident: not the forge on the PATH,
// and not the compilers that CC, CXX, AR or a toolchain file of the user name.
// Each test file that runs forge is a bundle of its own and imports this one.
useForgeSetting(forgeBin);
for (const name of ['CC', 'CXX', 'AR']) {
  delete process.env[name];
}
// A file that is not there: forge takes its defaults.
process.env.FORGE_TOOLCHAIN = path.join(root, 'no-toolchain.toml');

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

export const project = (name: string, more: Partial<Project> = {}): Project => ({
  name,
  version: '0.1.0',
  profile: 'debug',
  profiles: ['debug', 'release', 'relwithdebinfo'],
  platform: { os: 'linux', arch: 'x86_64', compiler: 'gcc' },
  options: [],
  targets: [],
  tests: [],
  ...more,
});

export function loaded(
  answered: Project | null,
  diagnostics: Diagnostic[] = [],
): LoadResult {
  return {
    metadata: {
      format: 1,
      forge: '0.5.0',
      manifest: '',
      root: '',
      project: answered,
      diagnostics,
    },
  };
}

export const error = (message: string, line: number | null = null): Diagnostic => ({
  severity: 'error',
  message,
  file: null,
  line,
});

/**
 * A store whose forge answers at once, with what `answers` says now for each
 * manifest.
 */
export async function storeOf(answers: Record<string, LoadResult>) {
  const saved = new Map<string, unknown>();
  const workspace = { trusted: true };
  const host: Host = {
    find: () => Promise.resolve(Object.keys(answers)),
    exists: (manifest) => manifest in answers,
    load: (manifest) => Promise.resolve(answers[manifest]),
    trusted: () => workspace.trusted,
    memento: {
      get: <T>(key: string) => saved.get(key) as T | undefined,
      update: (key, value) => Promise.resolve(void saved.set(key, value)),
    },
    report: () => {},
  };
  const store = new ProjectStore(host);
  await store.refresh();
  return { store, host, workspace };
}

/** What the extension does, with the first Visual Studio where one is needed. */
export function realHost(): BuildHost {
  const studio = new VisualStudio({
    setting: () => '',
    save: () => Promise.resolve(),
    pick: ([first]) => Promise.resolve(first),
    log: () => {},
  });
  const store = new ProjectStore({
    find: () => Promise.resolve([]),
    exists: fs.existsSync,
    trusted: () => true,
    memento: { get: () => undefined, update: () => Promise.resolve() },
    load: (manifest, profile) => readMetadata(manifest, { profile }),
    report: () => {},
  });
  return {
    trusted: () => true,
    save: () => Promise.resolve(true),
    read: async (manifest) => {
      await store.load(manifest);
      return store.state(manifest);
    },
    environment: (compiler) => studio.visualStudioEnv(compiler),
  };
}

/** Skips a test that needs a compiler on a Windows without Visual Studio. */
export async function skipWithoutCompiler(
  test: Mocha.Context,
  host: BuildHost,
  manifest: string,
): Promise<void> {
  try {
    await prepare(host, manifest, new Stopper());
  } catch (error) {
    if (error instanceof VisualStudioError && /No Visual Studio/.test(error.message)) {
      console.log(`      skipped: ${error.message}`);
      test.skip();
    }
    throw error;
  }
}

/** Timers that fire only when a test says so. */
export function timers() {
  const pending = new Set<{ run: () => void; ms: number }>();
  const schedule: Schedule = (run, ms) => {
    const timer = { run, ms };
    pending.add(timer);
    return () => pending.delete(timer);
  };
  return {
    schedule,
    pending: () => [...pending].map((timer) => timer.ms),
    fire(ms: number) {
      const timer = [...pending].find((one) => one.ms === ms);
      assert.ok(timer, `no timer of ${ms} ms`);
      pending.delete(timer);
      timer.run();
    },
  };
}
