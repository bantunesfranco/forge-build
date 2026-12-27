// The projects of the workspace: which there are, which one is current, and
// what forge last said about each. It runs forge through its host, and needs
// nothing of VS Code itself.
import { timeout, type Schedule } from './forge';
import type { Diagnostic, LoadResult, Problem, Project } from './metadata';

export interface ProjectState {
  /** The path VS Code gave, which is what `-m` gets. */
  readonly manifest: string;
  /** Passed as `-p`; without one, forge's default. */
  readonly profile: string | undefined;
  /** What forge last made of the manifest; stays while it is broken. */
  readonly lastGood: Project | undefined;
  readonly diagnostics: readonly Diagnostic[];
  readonly problem: Problem | undefined;
}

export interface Host {
  /** The manifests of the workspace. */
  find(): PromiseLike<string[]>;
  exists(manifest: string): boolean;
  load(manifest: string, profile: string | undefined): Promise<LoadResult>;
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

type Loaded = Omit<ProjectState, 'manifest' | 'profile'>;

const CHOSEN = 'forge.project';
const PROFILES = 'forge.profiles';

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
  private loading: Promise<unknown> = Promise.resolve();
  private disposed = false;

  constructor(private readonly host: Host) {}

  /** The manifests of the workspace, by path. */
  get manifests(): readonly string[] {
    return this.found;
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
    const profile = this.host.memento.get<Record<string, string>>(PROFILES)?.[manifest];
    const loaded = this.loaded.get(manifest);
    return {
      manifest,
      profile,
      lastGood: loaded?.lastGood,
      diagnostics: loaded?.diagnostics ?? [],
      problem: loaded?.problem,
    };
  }

  onDidChange(listener: () => void): { dispose(): void } {
    this.listeners.add(listener);
    return { dispose: () => this.listeners.delete(listener) };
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
    for (const manifest of [...this.loaded.keys()]) {
      if (!this.host.exists(manifest)) {
        this.loaded.delete(manifest);
        this.host.report(manifest, []);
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
    if (!this.loaded.has(manifest)) {
      this.loaded.set(manifest, { lastGood: undefined, diagnostics: [], problem: undefined });
    }
    let run = this.runs.get(manifest);
    if (!run) {
      run = coalesce((outdated) => this.loadOnce(manifest, outdated));
      this.runs.set(manifest, run);
    }
    return run();
  }

  private async loadOnce(manifest: string, outdated: () => boolean): Promise<void> {
    const entry = this.loaded.get(manifest);
    if (!entry || this.disposed || !this.host.trusted()) {
      return;
    }
    let result: LoadResult;
    try {
      result = await this.host.load(manifest, this.state(manifest).profile);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      result = { problem: { kind: 'failed', message } };
    }
    // Deleted meanwhile, or about to be asked again.
    if (outdated() || this.disposed || this.loaded.get(manifest) !== entry) {
      return;
    }
    const answered = 'metadata' in result ? result.metadata : undefined;
    Object.assign(entry, {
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
    const profiles = { ...this.host.memento.get<Record<string, string>>(PROFILES) };
    if (profile === undefined) {
      delete profiles[manifest];
    } else {
      profiles[manifest] = profile;
    }
    await this.host.memento.update(PROFILES, profiles);
    this.changed();
    await this.load(manifest);
  }

  dispose(): void {
    this.disposed = true;
    this.listeners.clear();
  }

  private changed(): void {
    this.listeners.forEach((listener) => listener());
  }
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
  if (name === 'project.toml') {
    return true;
  }
  // A folder is reported without the files in it, and mostly has no dot.
  return kind !== 'change' && (SOURCE.test(name) || !name.includes('.'));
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
