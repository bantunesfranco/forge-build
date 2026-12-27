import * as assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { ensureGone, stopTask, type RunTask, type Waiting } from '../../src/processes';

/**
 * A process and a timer that only count: `dies` says after how many
 * milliseconds it is gone by itself, `onKill` whether SIGKILL ends it.
 */
/** As `process.kill` throws. */
const refused = (code: 'ESRCH' | 'EPERM') => Object.assign(new Error(code), { code });

function fake({ dies = Infinity, onKill = true } = {}) {
  const seen = { waited: 0, kills: [] as [number, number][] };
  let gone = dies === 0;
  const waiting: Waiting = {
    wait: (ms) => {
      seen.waited += ms;
      gone ||= seen.waited >= dies;
      return Promise.resolve();
    },
    signal: (pid, signal) => {
      if (signal === 'SIGKILL') {
        seen.kills.push([pid, seen.waited]);
        gone ||= onKill;
      } else if (gone) {
        throw refused('ESRCH');
      }
    },
  };
  return { waiting, seen };
}

describe('a process that was asked to end', () => {
  it('is gone at once', async () => {
    const { waiting, seen } = fake({ dies: 0 });
    assert.equal(await ensureGone(7, waiting), true);
    assert.deepEqual(seen, { waited: 0, kills: [] });
  });

  it('is waited for, and not killed if it goes in time', async () => {
    const { waiting, seen } = fake({ dies: 9_000 });
    assert.equal(await ensureGone(7, waiting), true);
    assert.equal(seen.waited, 9_000);
    assert.deepEqual(seen.kills, []);
  });

  it('is killed after 10 seconds', async () => {
    const { waiting, seen } = fake();
    assert.equal(await ensureGone(7, waiting), true);
    assert.deepEqual(seen.kills, [[7, 10_000]]);
  });

  it('is said to live if it outlives being killed', async () => {
    const { waiting, seen } = fake({ onKill: false });
    assert.equal(await ensureGone(7, waiting), false);
    assert.deepEqual(seen.kills, [[7, 10_000]]);
    assert.equal(seen.waited, 20_000);
  });

  it('may end just before it is killed', async () => {
    const { waiting } = fake({ dies: 10_001, onKill: false });
    const signal = waiting.signal;
    waiting.signal = (pid, one) => {
      if (one === 'SIGKILL') {
        throw refused('ESRCH');
      }
      signal?.(pid, one);
    };
    assert.equal(await ensureGone(7, waiting), true);
  });

  it('is said to live if it may not be signalled, which is still there', async () => {
    const { waiting, seen } = fake();
    waiting.signal = () => {
      throw refused('EPERM');
    };
    assert.equal(await ensureGone(7, waiting), false);
    assert.equal(seen.waited, 20_000);
  });

  it('is really killed, also one that ignores SIGHUP', async () => {
    const child = spawn(process.execPath, [
      '-e',
      "process.on('SIGHUP', () => {}); setInterval(() => {}, 1000); console.log('ready')",
    ]);
    try {
      await once(child.stdout, 'data');
      const exit = once(child, 'exit');
      // Windows has no such signal, and none that a program could ignore.
      if (process.platform !== 'win32') {
        child.kill('SIGHUP');
      }
      let killed = false;
      const gone = await ensureGone(child.pid ?? 0, {
        // The 10 seconds at once; then until Node.js has seen it end.
        wait: () => (killed ? exit : Promise.resolve()),
        signal: (pid, signal) => {
          killed ||= signal === 'SIGKILL';
          process.kill(pid, signal);
        },
      });
      assert.equal(gone, true);
      assert.equal(killed, true);
      await exit;
    } finally {
      child.kill('SIGKILL');
    }
  });
});

/** A run task and the timers of the wait for it, which pass only when told to. */
function running(processId?: number) {
  const listeners = new Set<() => void>();
  const timers = new Set<() => void>();
  const seen = { terminated: 0, asked: [] as number[] };
  let ended = false;
  let started = processId === undefined ? undefined : { processId: processId as number | undefined };
  const changed = () => [...listeners].forEach((listener) => listener());
  const task: RunTask = {
    running: () => !ended,
    started: () => started,
    terminate: () => void seen.terminated++,
    onChange: (listener) => {
      listeners.add(listener);
      return { dispose: () => void listeners.delete(listener) };
    },
  };
  return {
    seen,
    stop: (processGone = true) =>
      stopTask(task, {
        limit: 10_000,
        processGone: (pid) => {
          seen.asked.push(pid);
          return Promise.resolve(processGone);
        },
        schedule: (run) => {
          timers.add(run);
          return () => timers.delete(run);
        },
      }),
    /** VS Code says which process the task started. */
    start(pid: number | undefined) {
      started = { processId: pid };
      changed();
    },
    end() {
      ended = true;
      changed();
    },
    /** As if the limit of every wait that is on had passed. */
    pass: () => [...timers].forEach((run) => run()),
    left: () => [listeners.size, timers.size],
  };
}

/** Lets what waits for an answered promise go on. */
const settle = () => new Promise((resolve) => setImmediate(resolve));

describe('stopping a run task', () => {
  it('ends the task, and waits for its process and for VS Code to say so', async () => {
    const run = running(7);
    let result: unknown = 'waiting';
    const stopped = run.stop().then((one) => (result = one));
    await settle();
    assert.deepEqual(run.seen, { terminated: 1, asked: [7] });
    assert.equal(result, 'waiting');
    run.end();
    await stopped;
    assert.equal(result, undefined);
    assert.deepEqual(run.left(), [0, 0]);
  });

  it('waits to be told the process before it ends the task', async () => {
    const run = running();
    const stopped = run.stop();
    await settle();
    // VS Code would never say it after this.
    assert.equal(run.seen.terminated, 0);
    run.start(7);
    await settle();
    assert.deepEqual(run.seen, { terminated: 1, asked: [7] });
    run.end();
    assert.equal(await stopped, undefined);
    assert.deepEqual(run.left(), [0, 0]);
  });

  it('leaves alone a run that ends by itself meanwhile', async () => {
    const run = running();
    const stopped = run.stop();
    await settle();
    run.start(7);
    run.end();
    assert.equal(await stopped, undefined);
    assert.deepEqual(run.seen, { terminated: 0, asked: [] });
    assert.deepEqual(run.left(), [0, 0]);
  });

  it('names the process that did not stop', async () => {
    const run = running(7);
    assert.deepEqual(await run.stop(false), { pid: 7 });
    assert.deepEqual(run.left(), [0, 0]);
  });

  for (const [what, told] of [
    ['is told no process', true],
    ['is told nothing', false],
  ] as const) {
    it(`does not wait for ever where it ${what}`, async () => {
      const run = running();
      let result: unknown = 'waiting';
      const stopped = run.stop().then((one) => (result = one));
      await settle();
      if (told) {
        run.start(undefined);
      } else {
        run.pass();
      }
      await settle();
      assert.equal(run.seen.terminated, 1);
      assert.equal(result, 'waiting');
      run.pass();
      await stopped;
      assert.deepEqual(result, { pid: undefined });
      assert.deepEqual(run.seen.asked, []);
      assert.deepEqual(run.left(), [0, 0]);
    });
  }

  it('does not wait for ever for the end of a task whose process is gone', async () => {
    const run = running(7);
    const stopped = run.stop();
    await settle();
    run.pass();
    assert.deepEqual(await stopped, { pid: undefined });
  });
});
