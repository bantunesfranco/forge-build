// The end of a run task and of its process. VS Code tells of no end of a
// process, and a program that ignores SIGHUP does not end. Needs nothing of VS Code.
import { setTimeout } from 'node:timers/promises';
import { timeout, type Schedule } from './forge';

const POLL_MS = 20;
/** How long it has to go by itself, and again after it is killed. */
export const LIMIT_MS = 10_000;

export interface Waiting {
  /** Each of the two waits, else 10 seconds. */
  limit?: number;
  /** For tests: the timer. */
  wait?: (ms: number) => Promise<unknown>;
  /** For tests: `process.kill`. */
  signal?: (pid: number, signal: 0 | 'SIGKILL') => void;
}

/**
 * Resolves `true` once there is no process `pid`. One that is still there after
 * the limit is killed; `false` if it then stays for as long again. `pid` must
 * be of a process that the caller started and has not seen end.
 */
export async function ensureGone(
  pid: number,
  {
    limit = LIMIT_MS,
    wait = setTimeout,
    signal = (of, what) => void process.kill(of, what),
  }: Waiting = {},
): Promise<boolean> {
  const alive = () => {
    try {
      // Signal 0 only asks whether it is there.
      signal(pid, 0);
      return true;
    } catch (error) {
      // Only this says so: one that may not be signalled is still there.
      return (error as NodeJS.ErrnoException).code !== 'ESRCH';
    }
  };
  const gone = async () => {
    for (let waited = 0; alive(); waited += POLL_MS) {
      if (waited >= limit) {
        return false;
      }
      await wait(POLL_MS);
    }
    return true;
  };
  if (await gone()) {
    return true;
  }
  try {
    signal(pid, 'SIGKILL');
  } catch {
    // It has just ended, or may not be killed: the wait says which.
  }
  return gone();
}

/** A run task, as far as stopping it goes. */
export interface RunTask {
  /** `false` once VS Code says that it has ended. */
  running(): boolean;
  /** What VS Code said its process is; `undefined` while it has said nothing. */
  started(): { processId: number | undefined } | undefined;
  terminate(): void;
  /** Calls `listener` when one of the two may answer otherwise. */
  onChange(listener: () => void): { dispose(): void };
}

export interface Stopping {
  /** How long each wait for VS Code may be. */
  limit: number;
  /** `ensureGone`, for the process of the task. */
  processGone: (pid: number) => Promise<boolean>;
  /** For tests: the timer. */
  schedule?: Schedule;
}

/**
 * Terminates a run task. Resolves with `undefined` once it is gone, else with
 * what did not stop: the process `pid`, or a task of which no more is known.
 */
export async function stopTask(
  task: RunTask,
  { limit, processGone, schedule = timeout }: Stopping,
): Promise<{ pid: number | undefined } | undefined> {
  /** Resolves with whether `done` said so before the limit. */
  const until = (done: () => boolean) =>
    new Promise<boolean>((resolve) => {
      const finish = (inTime: boolean) => {
        cancel();
        listening.dispose();
        resolve(inTime);
      };
      const check = () => {
        if (done()) {
          finish(true);
        }
      };
      const cancel = schedule(() => finish(false), limit);
      const listening = task.onChange(check);
      check();
    });
  // The program can run before VS Code has heard which process it is, and one
  // whose task is terminated until then is never told of.
  await until(() => !task.running() || task.started() !== undefined);
  // It may have ended by itself, and its process id is then free for another.
  if (!task.running()) {
    return undefined;
  }
  const pid = task.started()?.processId;
  task.terminate();
  // VS Code may say that a task has ended before its processes have, and where
  // a program ignores SIGHUP it may not say it at all.
  if (pid !== undefined && !(await processGone(pid))) {
    return { pid };
  }
  return (await until(() => !task.running())) ? undefined : { pid: undefined };
}
