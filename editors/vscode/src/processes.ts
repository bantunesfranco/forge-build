// The end of a process that VS Code was asked to end. It tells of no such
// thing, and a program that ignores SIGHUP does not end. Needs nothing of VS Code.
import { setTimeout } from 'node:timers/promises';

const POLL_MS = 20;
/** How long it has to go by itself, and again after it is killed. */
const LIMIT_MS = 10_000;

export interface Waiting {
  /** For tests: the timer. */
  wait?: (ms: number) => Promise<unknown>;
  /** For tests: `process.kill`. */
  signal?: (pid: number, signal: 0 | 'SIGKILL') => void;
}

/**
 * Resolves `true` once there is no process `pid`. One that is still there after
 * 10 seconds is killed; `false` if it then stays for as long again. `pid` must
 * be of a process that the caller started and has not seen end.
 */
export async function ensureGone(
  pid: number,
  {
    wait = setTimeout,
    signal = (of, what) => void process.kill(of, what),
  }: Waiting = {},
): Promise<boolean> {
  const alive = () => {
    try {
      // Signal 0 only asks whether it is there.
      signal(pid, 0);
      return true;
    } catch {
      return false;
    }
  };
  const gone = async () => {
    for (let waited = 0; alive(); waited += POLL_MS) {
      if (waited >= LIMIT_MS) {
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
    // It has just ended.
  }
  return gone();
}
