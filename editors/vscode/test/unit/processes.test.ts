import * as assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { ensureGone, type Waiting } from '../../src/processes';

/**
 * A process and a timer that only count: `dies` says after how many
 * milliseconds it is gone by itself, `onKill` whether SIGKILL ends it.
 */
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
        throw new Error('ESRCH');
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
        throw new Error('ESRCH');
      }
      signal?.(pid, one);
    };
    assert.equal(await ensureGone(7, waiting), true);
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
