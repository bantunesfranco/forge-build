// When a language server is started and stopped, and its process. Needs nothing
// of VS Code.
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import * as path from 'node:path';
import { timeout, type Schedule } from './forge';

/** How long a server has to answer. */
const START_MS = 30_000;
/** A server that ends is started again this often within that time. */
export const RESTARTS = 4;
const CRASH_MS = 3 * 60_000;

export interface Server {
  /** Resolves once it answers; rejects if it cannot be started. */
  start(): Promise<void>;
  /** Ends it, also while it starts. Never rejects. */
  stop(): Promise<void>;
}

export interface Events<S> {
  started(server: S): void;
  /** There is nothing to start; the next `start` looks again. */
  notFound(error: unknown): void;
  /** It could not be started; only `restart` tries again. */
  failed(server: S, error: unknown): void;
  /** It ended by itself too often; only `restart` tries again. */
  crashed(server: S): void;
}

/**
 * One line of starts and stops, so that no two servers ever run, whoever asks
 * for what at the same time.
 */
export class Servers<S extends Server> {
  private current: S | undefined;
  private starting: S | undefined;
  private diedStarting = false;
  private queue: Promise<unknown> = Promise.resolve();
  /** Raised by what makes what was asked for before moot. */
  private requests = 0;
  private gaveUp = false;
  private disposed = false;
  private crashes: number[] = [];
  private readonly schedule: Schedule;
  private readonly now: () => number;

  constructor(
    /**
     * Makes a server that calls `closed` when its process ends; `undefined` if
     * none is wanted.
     */
    private readonly create: (closed: () => void) => Promise<S | undefined>,
    private readonly events: Events<S>,
    /** For tests. */
    { schedule = timeout, now = Date.now }: { schedule?: Schedule; now?: () => number } = {},
  ) {
    this.schedule = schedule;
    this.now = now;
  }

  /** The server that has answered and not ended. */
  get running(): S | undefined {
    return this.current;
  }

  /** Starts a server, unless there is one or the last one failed. */
  start(): Promise<void> {
    const asked = this.requests;
    return this.next(async () => {
      if (asked === this.requests && !this.current && !this.gaveUp) {
        await this.launch(asked);
      }
    });
  }

  /** Ends the server, if there is one, and starts anew. */
  restart(): Promise<void> {
    const asked = ++this.requests;
    this.abort();
    return this.next(async () => {
      // Of restarts that came together, the last one does it.
      if (asked === this.requests) {
        await this.end();
        this.crashes = [];
        this.gaveUp = false;
        await this.launch(asked);
      }
    });
  }

  /** Ends the server, for good. */
  dispose(): Promise<void> {
    this.disposed = true;
    this.requests++;
    this.abort();
    return this.next(() => this.end());
  }

  private next(task: () => Promise<void>): Promise<void> {
    const done = this.queue.then(task);
    this.queue = done.catch(() => {});
    return done;
  }

  /** A server that is still starting need not be waited for. */
  private abort(): void {
    void this.starting?.stop();
  }

  private async end(): Promise<void> {
    const server = this.current;
    this.current = undefined;
    await server?.stop();
  }

  private async launch(asked: number): Promise<void> {
    const moot = () => this.disposed || asked !== this.requests;
    if (moot()) {
      return;
    }
    let server: S | undefined;
    try {
      const made: S | undefined = await this.create(() => this.closed(made));
      server = made;
    } catch (error) {
      if (!moot()) {
        this.events.notFound(error);
      }
      return;
    }
    if (!server || moot()) {
      return;
    }
    this.starting = server;
    this.diedStarting = false;
    let cancel = () => {};
    const late = new Promise<never>((_, reject) => {
      const why = new Error(`it did not answer within ${START_MS / 1000} seconds`);
      cancel = this.schedule(() => reject(why), START_MS);
    });
    try {
      await Promise.race([server.start(), late]);
    } catch (error) {
      await server.stop();
      if (!moot()) {
        this.gaveUp = true;
        this.events.failed(server, error);
      }
      return;
    } finally {
      cancel();
      this.starting = undefined;
    }
    this.current = server;
    this.events.started(server);
    if (this.diedStarting) {
      this.closed(server);
    }
  }

  private closed(server: S | undefined): void {
    if (server && server === this.starting) {
      this.diedStarting = true;
    }
    // Else it was stopped, and its end was asked for.
    if (!server || server !== this.current) {
      return;
    }
    this.current = undefined;
    void server.stop();
    const now = this.now();
    this.crashes = [...this.crashes.filter((at) => now - at < CRASH_MS), now];
    if (this.crashes.length > RESTARTS) {
      this.gaveUp = true;
      this.events.crashed(server);
    } else {
      void this.start();
    }
  }
}

/**
 * Starts a server, without a shell, and resolves once its process is there.
 * `onExit` is called when it ends, for whatever reason.
 */
export function spawnServer(
  command: string,
  onExit: () => void,
  // forge-lsp ignores it. A forge in its place refuses it, where without an
  // argument it would build.
  args: string[] = ['--stdio'],
): Promise<ChildProcessWithoutNullStreams> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { cwd: path.dirname(command), windowsHide: true });
    // Also a kill that fails later, which there is nothing to do about.
    child.on('error', reject);
    // It may end without reading its stdin.
    child.stdin.on('error', () => {});
    child.once('spawn', () => {
      child.once('exit', onExit);
      resolve(child);
    });
  });
}

/** Resolves once the process has ended, which it is made to after `ms`. */
export function endProcess(child: ChildProcessWithoutNullStreams, ms = 2_000): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    const timer = setTimeout(() => child.kill('SIGKILL'), ms);
    child.once('exit', () => {
      clearTimeout(timer);
      resolve();
    });
  });
}
