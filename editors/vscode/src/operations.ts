// One operation at a time for each project: builds, and later test runs, would
// write the same files.
import type { StopToken } from './forge';

export type { StopToken };

/** A token that its owner cancels. */
export class Stopper implements StopToken {
  isCancellationRequested = false;
  private readonly listeners = new Set<() => void>();

  onCancellationRequested(listener: () => void): { dispose(): void } {
    if (this.isCancellationRequested) {
      listener();
    } else {
      this.listeners.add(listener);
    }
    return { dispose: () => this.listeners.delete(listener) };
  }

  cancel(): void {
    this.isCancellationRequested = true;
    this.listeners.forEach((listener) => listener());
    this.listeners.clear();
  }
}

/** Resolves with what `work` gives, or with `undefined` as soon as `token` is cancelled. */
export function unlessStopped<T>(work: PromiseLike<T>, token: StopToken): Promise<T | undefined> {
  return new Promise((resolve, reject) => {
    const listening = token.onCancellationRequested(() => resolve(undefined));
    work.then(
      (value) => {
        listening.dispose();
        resolve(value);
      },
      (error: Error) => {
        listening.dispose();
        reject(error);
      },
    );
  });
}

export interface Operation {
  /** What this is, such as `a build`, for whoever wants to start the next. */
  what: string;
  /** Asks whether to stop `running`, which is in the way. */
  confirm: (running: string) => PromiseLike<boolean>;
  /** Stops this one, also while it waits. */
  token?: StopToken;
}

interface Running {
  what: string;
  stop: Stopper;
  ended: Promise<void>;
}

export class Operations {
  private readonly running = new Map<string, Running>();

  /**
   * Runs `task` as the one operation of `key`, a project's manifest. If another
   * runs, it asks whether to stop that, and waits for it to end. `undefined`
   * means that `task` was not started.
   */
  async run<T>(
    key: string,
    { what, confirm, token }: Operation,
    task: (token: StopToken) => Promise<T>,
  ): Promise<T | undefined> {
    const stop = new Stopper();
    const listening = token?.onCancellationRequested(() => stop.cancel());
    try {
      for (;;) {
        if (stop.isCancellationRequested) {
          return undefined;
        }
        const other = this.running.get(key);
        if (!other) {
          break;
        }
        // One that is already stopping only has to be waited for.
        if (!other.stop.isCancellationRequested) {
          if (!(await unlessStopped(confirm(other.what), stop))) {
            return undefined;
          }
          other.stop.cancel();
        }
        await unlessStopped(other.ended, stop);
      }
      let end!: () => void;
      this.running.set(key, { what, stop, ended: new Promise<void>((done) => (end = done)) });
      try {
        return await task(stop);
      } finally {
        this.running.delete(key);
        end();
      }
    } finally {
      listening?.dispose();
    }
  }
}
