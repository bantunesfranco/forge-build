// The projects of the workspace: which there are, which one is current, and
// what forge last said about each. It runs forge through its host, and needs
// nothing of VS Code itself.
import * as path from 'node:path';
import { timeout, type Schedule } from './forge';
import type { Diagnostic, LoadResult, OptionSetting, Problem, Project } from './metadata';

export interface ProjectState {
  /** The path VS Code gave, which is what `-m` gets. */
  readonly manifest: string;
  /** Passed as `-p`; without one, forge's default. */
  readonly profile: string | undefined;
  /** The chosen library or program, which may be gone; without one, all. */
  readonly target: string | undefined;
  /** The project's root, which compilers' paths are relative to. */
  readonly root: string | undefined;
  /** What forge last made of the manifest; stays while it is broken. */
  readonly lastGood: Project | undefined;
  readonly diagnostics: readonly Diagnostic[];
  readonly problem: Problem | undefined;
}

export interface Host {
  /** The manifests of the workspace. */
  find(): PromiseLike<string[]>;
  exists(manifest: string): boolean;
  /** With `option`, forge saves that value if it accepts it. */
  load(
    manifest: string,
    profile: string | undefined,
    option?: OptionSetting,
  ): Promise<LoadResult>;
  /** Forge runs compilers, so in an untrusted workspace it is not started. */
  trusted(): boolean;
  /** `ExtensionContext.workspaceState`. */
  memento: {
    get<T>(key: string): T | undefined;
    update(key: string, value: unknown): PromiseLike<void>;
  };
  /** The diagnostics of a manifest have changed; none clears them. */
  report(manifest: string, diagnostics: readonly Diagnostic[]): void;
}

type Loaded = Omit<ProjectState, 'manifest' | 'profile' | 'target'>;

const CHOSEN = 'forge.project';
const PROFILES = 'forge.profiles';
const TARGETS = 'forge.targets';

/**
 * Runs `task` one at a time. Calls during a run share one more run after it;
 * `outdated` tells the task that there will be one, so its answer is not needed.
 */
function coalesce(task: (outdated: () => boolean) => Promise<void>): () => Promise<void> {
  let running: Promise<void> | undefined;
  let again = false;
  const run = async () => {
    try {
      do {
        again = false;
        await task(() => again);
      } while (again);
    } finally {
      running = undefined;
    }
  };
  return () => {
    if (running) {
      again = true;
      return running;
    }
    return (running = run());
  };
}

export class ProjectStore {
  private found: string[] = [];
  /** Every manifest that was asked for, current, opened or saved. */
  private readonly loaded = new Map<string, Loaded>();
  private readonly runs = new Map<string, () => Promise<void>>();
  private readonly listeners = new Set<() => void>();
  private readonly dropListeners = new Set<(manifest: string) => void>();
  /** The end of each manifest's line of runs. */
  private readonly turns = new Map<string, Promise<unknown>>();
  private hasSearched = false;
  private loading: Promise<unknown> = Promise.resolve();
  private disposed = false;

  constructor(private readonly host: Host) {}

  /** The manifests of the workspace, by path. */
  get manifests(): readonly string[] {
    return this.found;
  }

  /** Whether the first search has ended, so that no manifests means none. */
  get searched(): boolean {
    return this.hasSearched;
  }

  /** Every manifest that forge was asked about. */
  get known(): readonly string[] {
    return [...this.loaded.keys()];
  }

  get trusted(): boolean {
    return this.host.trusted();
  }

  /** The chosen project, else the first. */
  get current(): ProjectState | undefined {
    const chosen = this.host.memento.get<string>(CHOSEN);
    const manifest = chosen && this.found.includes(chosen) ? chosen : this.found[0];
    return manifest === undefined ? undefined : this.state(manifest);
  }

  /** Of the current project. */
  get lastGood(): Project | undefined {
    return this.current?.lastGood;
  }

  state(manifest: string): ProjectState {
    const profile = this.chosen(PROFILES, manifest);
    const target = this.chosen(TARGETS, manifest);
    const loaded = this.loaded.get(manifest);
    return {
      manifest,
      profile,
      target,
      root: loaded?.root,
      lastGood: loaded?.lastGood,
      diagnostics: loaded?.diagnostics ?? [],
      problem: loaded?.problem,
    };
  }

  onDidChange(listener: () => void): { dispose(): void } {
    this.listeners.add(listener);
    return { dispose: () => this.listeners.delete(listener) };
  }

  /**
   * `listener` gets each manifest that is deleted or leaves the workspace, so
   * that whatever else was said of its project can be taken back.
   */
  onDidDrop(listener: (manifest: string) => void): { dispose(): void } {
    this.dropListeners.add(listener);
    return { dispose: () => this.dropListeners.delete(listener) };
  }

  /**
   * The manifest is no longer in the workspace. Its errors go, unless it is
   * still open.
   */
  leave(manifest: string, open: boolean): void {
    this.found = this.found.filter((one) => one !== manifest);
    if (!open) {
      this.forget(manifest);
    }
    this.dropped(manifest);
    this.changed();
  }

  private forget(manifest: string): void {
    this.loaded.delete(manifest);
    this.host.report(manifest, []);
  }

  private dropped(manifest: string): void {
    this.dropListeners.forEach((listener) => listener(manifest));
  }

  /** Looks for manifests again, then reloads the current one and those loaded before. */
  async refresh(): Promise<void> {
    if (!this.disposed) {
      await this.scan();
      await this.loading;
    }
  }

  private readonly scan = coalesce(async (outdated) => {
    const found = await this.host.find();
    if (outdated() || this.disposed) {
      return;
    }
    this.found = [...new Set(found)].sort();
    this.hasSearched = true;
    for (const manifest of [...this.loaded.keys()]) {
      if (!this.host.exists(manifest)) {
        this.forget(manifest);
        this.dropped(manifest);
      }
    }
    this.changed();
    const current = this.current?.manifest;
    const wanted = new Set([...this.loaded.keys(), ...(current === undefined ? [] : [current])]);
    // Not awaited here: a slow project must not hold up the next search.
    this.loading = Promise.all([...wanted].map((manifest) => this.load(manifest)));
  });

  /** Asks forge about `manifest`, and resolves once the state says what it answered. */
  load(manifest: string): Promise<void> {
    if (this.disposed) {
      return Promise.resolve();
    }
    this.entry(manifest);
    let run = this.runs.get(manifest);
    if (!run) {
      run = coalesce((outdated) =>
        this.inTurn(manifest, () => this.loadOnce(manifest, outdated)),
      );
      this.runs.set(manifest, run);
    }
    return run();
  }

  /**
   * Has forge save an option value. If it refuses, or cannot be asked, nothing
   * changes and the result says why.
   */
  setOption(manifest: string, option: OptionSetting): Promise<string | undefined> {
    return this.inTurn(manifest, async () => {
      if (this.disposed || !this.host.trusted()) {
        return undefined;
      }
      const entry = this.entry(manifest);
      const result = await this.ask(manifest, this.state(manifest).profile, option);
      if (this.disposed || this.loaded.get(manifest) !== entry) {
        return undefined;
      }
      if ('problem' in result) {
        return result.problem.message;
      }
      const { project, diagnostics } = result.metadata;
      if (!project) {
        const error = diagnostics.find(({ severity }) => severity === 'error');
        return error?.message ?? 'forge did not take the value';
      }
      this.apply(manifest, entry, result);
      return undefined;
    });
  }

  private entry(manifest: string): Loaded {
    let entry = this.loaded.get(manifest);
    if (!entry) {
      entry = { root: undefined, lastGood: undefined, diagnostics: [], problem: undefined };
      this.loaded.set(manifest, entry);
    }
    return entry;
  }

  /** Runs `task` after what was asked for `manifest` before. */
  private inTurn<T>(manifest: string, task: () => Promise<T>): Promise<T> {
    const turn = (this.turns.get(manifest) ?? Promise.resolve()).then(task);
    this.turns.set(
      manifest,
      turn.catch(() => {}),
    );
    return turn;
  }

  private async ask(
    manifest: string,
    profile: string | undefined,
    option?: OptionSetting,
  ): Promise<LoadResult> {
    try {
      return await this.host.load(manifest, profile, option);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      return { problem: { kind: 'failed', message } };
    }
  }

  private async loadOnce(manifest: string, outdated: () => boolean): Promise<void> {
    const entry = this.loaded.get(manifest);
    if (!entry || this.disposed || !this.host.trusted()) {
      return;
    }
    // Deleted meanwhile, or about to be asked again.
    const unwanted = () => outdated() || this.disposed || this.loaded.get(manifest) !== entry;
    const { profile } = this.state(manifest);
    let result = await this.ask(manifest, profile);
    if (unwanted()) {
      return;
    }
    // The chosen profile may be one that the manifest no longer declares, which
    // is for forge to say: without it, the project loads and does not list it.
    if (profile !== undefined && 'metadata' in result && !result.metadata.project) {
      const without = await this.ask(manifest, undefined);
      if (unwanted() || this.state(manifest).profile !== profile) {
        return;
      }
      const project = 'metadata' in without ? without.metadata.project : null;
      if (project && !project.profiles.includes(profile)) {
        await this.choose(PROFILES, manifest, undefined);
        // It may have left the workspace while that was stored.
        if (unwanted()) {
          return;
        }
        result = without;
      }
    }
    this.apply(manifest, entry, result);
  }

  private apply(manifest: string, entry: Loaded, result: LoadResult): void {
    const answered = 'metadata' in result ? result.metadata : undefined;
    Object.assign(entry, {
      root: answered?.project ? answered.root : entry.root,
      lastGood: answered?.project ?? entry.lastGood,
      // Without an answer nothing is known to be wrong with the manifest.
      diagnostics: answered?.diagnostics ?? [],
      problem: 'problem' in result ? result.problem : undefined,
    });
    this.host.report(manifest, entry.diagnostics);
    this.changed();
  }

  /** Makes one of `manifests` the current project. */
  async select(manifest: string): Promise<void> {
    if (this.found.includes(manifest)) {
      await this.host.memento.update(CHOSEN, manifest);
      this.changed();
      await this.load(manifest);
    }
  }

  /** `undefined` goes back to forge's default. */
  async setProfile(manifest: string, profile: string | undefined): Promise<void> {
    await this.choose(PROFILES, manifest, profile);
    this.changed();
    await this.load(manifest);
  }

  /** `null` is all of them. */
  async setTarget(manifest: string, target: string | null): Promise<void> {
    await this.choose(TARGETS, manifest, target ?? undefined);
    this.changed();
  }

  private chosen(key: string, manifest: string): string | undefined {
    return this.host.memento.get<Record<string, string>>(key)?.[manifest];
  }

  private async choose(key: string, manifest: string, value: string | undefined): Promise<void> {
    const all = { ...this.host.memento.get<Record<string, string>>(key) };
    if (value === undefined) {
      delete all[manifest];
    } else {
      all[manifest] = value;
    }
    await this.host.memento.update(key, all);
  }

  dispose(): void {
    this.disposed = true;
    this.listeners.clear();
    this.dropListeners.clear();
  }

  private changed(): void {
    this.listeners.forEach((listener) => listener());
  }
}

/** Whether `file` is somewhere in `folder`. */
export function isInside(folder: string, file: string): boolean {
  const relative = path.relative(folder, file);
  // Nothing is relative to another drive, and `..` leads out.
  return relative !== '' && relative.split(path.sep)[0] !== '..' && !path.isAbsolute(relative);
}

/** Forge's own output, and what a JavaScript project next to it installs. */
const IGNORED = ['build', 'node_modules'];

/** Whether the file at this path in a workspace folder is a project's manifest. */
export function isProjectManifest(relative: string): boolean {
  const parts = relative.split(/[\\/]/);
  return parts.pop() === 'project.toml' && !parts.some((part) => IGNORED.includes(part));
}

const SOURCE = /\.(c|cc|cpp|cxx|h|hh|hpp|hxx|inl)$/;

/** Whether what happened at this path can change what forge says about a project. */
export function affectsProjects(relative: string, kind: 'create' | 'change' | 'delete'): boolean {
  const parts = relative.split(/[\\/]/);
  if (parts.some((part) => part === '.git' || IGNORED.includes(part))) {
    return false;
  }
  const name = parts[parts.length - 1];
  // A folder is reported without the files in it. A deleted one cannot be told
  // from a file, whatever its name; a new one mostly has no dot.
  if (name === 'project.toml' || kind === 'delete') {
    return true;
  }
  return kind === 'create' && (SOURCE.test(name) || !name.includes('.'));
}

/** `run` once, `ms` after the last call. */
export function debounce(
  run: () => void,
  ms: number,
  schedule: Schedule = timeout,
): { (): void; dispose(): void } {
  let cancel: (() => void) | undefined;
  const later = () => {
    cancel?.();
    cancel = schedule(run, ms);
  };
  return Object.assign(later, { dispose: () => cancel?.() });
}
