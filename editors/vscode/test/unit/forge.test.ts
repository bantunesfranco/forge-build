import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { setTimeout } from 'node:timers/promises';
import {
  ForgeStartError,
  findForge,
  runForge,
  stopAllForge,
  useForgeSetting,
  type RunOptions,
  type Schedule,
  type StopToken,
} from '../../src/forge';
import { deferred, exe, forgeBin, remove, tempDir } from './support';

/** A stand-in for forge: a Node.js script, run with this Node.js. */
const fake = (script: string): string[] => [process.execPath, '-e', script, '--'];

/** Runs it and collects what it prints. */
async function run(args: string[], opts: Partial<RunOptions> = {}) {
  let stdout = '';
  let stderr = '';
  const { code } = await runForge(args, {
    cwd: process.cwd(),
    onStdout: (text) => (stdout += text),
    onStderr: (text) => (stderr += text),
    ...opts,
  });
  return { code, stdout, stderr };
}

function cancellation(): StopToken & { cancel(): void } {
  let listeners: (() => void)[] = [];
  return {
    isCancellationRequested: false,
    onCancellationRequested(listener) {
      listeners.push(listener);
      return { dispose: () => (listeners = listeners.filter((one) => one !== listener)) };
    },
    cancel() {
      Object.assign(this, { isCancellationRequested: true });
      listeners.forEach((listener) => listener());
    },
  };
}

/** Timers that fire only when a test says so. */
function timers() {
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

/** A stand-in that stays, but not for ever, so that a failed test ends. */
const STAY = 'setTimeout(() => process.exit(1), 60_000)';

/** Prints "ready", then "eof" when its stdin ends, and then stays. */
const STAYS = `
  process.stdin.on('end', () => process.stdout.write('eof'));
  process.stdin.resume();
  process.stdout.write('ready');
  ${STAY};
`;

/** Resolves once there is no process `pid`; fails after five seconds. */
async function gone(pid: number): Promise<void> {
  for (let tries = 0; ; tries++) {
    try {
      process.kill(pid, 0);
    } catch {
      return;
    }
    assert.ok(tries < 100, `process ${pid} still runs`);
    await setTimeout(50);
  }
}

describe('forge', function () {
  this.timeout(30_000);
  const PATH = process.env.PATH;
  let dir: string;

  beforeEach(() => {
    dir = tempDir();
    // These cases are about how forge is looked for, on their own PATH.
    useForgeSetting(() => 'forge');
  });
  afterEach(() => {
    process.env.PATH = PATH;
    useForgeSetting(forgeBin);
    remove(dir);
  });

  /** An executable file that is not forge: this Node.js. */
  function plant(folder: string, name = exe('forge')): string {
    fs.mkdirSync(folder, { recursive: true });
    const file = path.join(folder, name);
    fs.copyFileSync(process.execPath, file);
    fs.chmodSync(file, 0o755);
    return file;
  }

  describe('looking for forge', () => {
    it('looks a bare name up on the PATH, as an absolute path', () => {
      const file = plant(path.join(dir, 'bin'));
      process.env.PATH = path.join(dir, 'bin');
      assert.equal(findForge('forge'), file);
      assert.equal(findForge(''), file);
      assert.equal(findForge(undefined), file);
    });

    it('never takes it from the current directory or a relative PATH entry', () => {
      plant(dir);
      plant(path.join(dir, 'bin'));
      const cwd = process.cwd();
      process.chdir(dir);
      try {
        process.env.PATH = ['', '.', 'bin'].join(path.delimiter);
        assert.throws(() => findForge('forge'), ForgeStartError);
        assert.throws(() => findForge(path.join('bin', exe('forge'))), /absolute/);
        assert.throws(() => findForge(`.${path.sep}${exe('forge')}`), /absolute/);
      } finally {
        process.chdir(cwd);
      }
    });

    it('takes an absolute path as it is', () => {
      const file = plant(dir, exe('my forge'));
      process.env.PATH = '';
      assert.equal(findForge(file), file);
      assert.throws(() => findForge(path.join(dir, exe('nothing'))), /no forge at/);
    });

    it('says where to set it, for a path of another kind of system', () => {
      // A forge on the PATH is not taken instead: the setting would go unnoticed.
      plant(path.join(dir, 'bin'));
      process.env.PATH = path.join(dir, 'bin');
      const windows = /^forge\.path is a Windows path, but this window runs on Linux\. /;
      const unix = /^forge\.path is a Linux or macOS path, but this window runs on Windows\. /;
      for (const [platform, setting, start] of [
        ['linux', 'C:\\tools\\forge.exe', windows],
        ['linux', 'c:/tools/forge.exe', windows],
        ['linux', '\\\\server\\share\\forge.exe', windows],
        ['darwin', 'C:\\tools\\forge.exe', /^forge\.path is a Windows path, but .* on macOS\. /],
        ['win32', '/usr/local/bin/forge', unix],
      ] as const) {
        assert.throws(
          () => findForge(setting, platform),
          (error) => {
            assert.ok(error instanceof ForgeStartError && error.missing);
            assert.match(error.message, start);
            assert.match(error.message, /Remote settings/);
            assert.match(error.message, /"forge".*PATH/);
            assert.ok(error.message.endsWith(` It is "${setting}".`), error.message);
            return true;
          },
        );
      }
    });

    it('takes only an .exe on Windows', function () {
      if (process.platform !== 'win32') {
        this.skip();
      }
      fs.writeFileSync(path.join(dir, 'forge.cmd'), '@echo off\r\n');
      fs.writeFileSync(path.join(dir, 'forge.bat'), '@echo off\r\n');
      fs.writeFileSync(path.join(dir, 'forge'), '');
      process.env.PATH = dir;
      assert.throws(() => findForge('forge'), ForgeStartError);
      assert.throws(() => findForge(path.join(dir, 'forge.cmd')), /\.exe/);
      // A path without a drive would be on the drive of the current directory.
      const file = plant(dir);
      assert.throws(() => findForge(file.slice(2)), /absolute/);
    });

    it('does not run a forge planted in the project folder', async () => {
      plant(dir);
      process.env.PATH = ['.', ''].join(path.delimiter);
      await assert.rejects(
        run(['--version'], { cwd: dir }),
        (error) => error instanceof ForgeStartError && error.missing,
      );
      process.env.PATH = path.dirname(forgeBin());
      const { stdout } = await run(['--version'], { cwd: dir });
      assert.match(stdout, /^forge \d/);
    });

    it('looks again when it was missing, and when the setting changes', async () => {
      let setting = 'forge-of-the-test';
      useForgeSetting(() => setting);
      process.env.PATH = dir;
      await assert.rejects(run(['-e', '']), ForgeStartError);
      plant(dir, exe('forge-of-the-test'));
      assert.equal((await run(['-e', 'process.exit(4)'])).code, 4);
      setting = path.join(dir, exe('elsewhere'));
      await assert.rejects(run(['-e', '']), ForgeStartError);
    });
  });

  describe('running', () => {
    it('gives an exit code that is not zero as a result', async () => {
      const { code, stderr } = await run([], {
        command: fake(`process.stderr.write('no'); process.exit(3)`),
      });
      assert.deepEqual([code, stderr], [3, 'no']);
    });

    it('passes each argument as it is, without a shell, and the environment', async () => {
      const args = ['a b', '& echo no', '"quoted"', '$HOME', '%PATH%'];
      const { stdout } = await run(args, {
        command: fake(`console.log(JSON.stringify([process.argv.slice(1), process.env.FORGE_X]))`),
        env: { ...process.env, FORGE_X: 'here' },
      });
      assert.deepEqual(JSON.parse(stdout), [args, 'here']);
    });

    it('says when forge cannot be started for another reason', async () => {
      await assert.rejects(
        run([], { command: fake(''), cwd: path.join(dir, 'gone') }),
        (error) => error instanceof ForgeStartError && !error.missing,
      );
    });

    it('keeps a character that arrives in two pieces whole', async () => {
      const token = cancellation();
      const half = deferred();
      let stdout = '';
      const done = runForge([], {
        cwd: dir,
        command: fake(`
          const bytes = Buffer.from('é');
          process.stdout.write(bytes.subarray(0, 1), () => process.stderr.write('half'));
          process.stdin.on('end', () => process.stdout.write(bytes.subarray(1)));
          process.stdin.resume();
        `),
        onStdout: (text) => (stdout += text),
        onStderr: () => half.resolve(),
        token,
        schedule: timers().schedule,
      });
      await half.promise;
      token.cancel();
      await done;
      assert.equal(stdout, 'é');
    });

    it('does not wait for a process that keeps the pipes of an ended forge', async () => {
      const clock = timers();
      const pid = deferred<number>();
      const done = runForge([], {
        cwd: dir,
        command: fake(`
          const child = require('node:child_process').spawn(
            process.execPath, ['-e', '${STAY}'],
            { detached: true, windowsHide: true, stdio: ['ignore', 'inherit', 'inherit'] });
          process.stdout.write(String(child.pid), () => process.exit(0));
        `),
        onStdout: (text) => pid.resolve(Number(text)),
        schedule: (callback, ms) => {
          const cancel = clock.schedule(callback, ms);
          queueMicrotask(() => clock.fire(ms));
          return cancel;
        },
      });
      const grandchild = await pid.promise;
      try {
        assert.equal((await done).code, 0);
      } finally {
        process.kill(grandchild);
      }
    });
  });

  describe('stopping', () => {
    /** Starts STAYS and waits until it listens. */
    async function started(opts: Partial<RunOptions> = {}) {
      const ready = deferred();
      const eof = deferred();
      const clock = timers();
      const token = cancellation();
      let ended = false;
      const done = runForge([], {
        cwd: dir,
        command: fake(STAYS),
        onStdout: (text) => {
          if (text.includes('ready')) ready.resolve();
          if (text.includes('eof')) eof.resolve();
        },
        token,
        schedule: clock.schedule,
        ...opts,
      }).finally(() => (ended = true));
      await ready.promise;
      return { done, eof: eof.promise, clock, token, ended: () => ended };
    }

    it('closes stdin, and kills only after ten seconds', async () => {
      const forge = await started();
      assert.deepEqual(forge.clock.pending(), []);
      forge.token.cancel();
      await forge.eof;
      assert.equal(forge.ended(), false);
      assert.deepEqual(forge.clock.pending(), [10_000]);
      forge.clock.fire(10_000);
      assert.notEqual((await forge.done).code, 0);
    });

    it('does not kill a forge that ends by itself', async () => {
      const token = cancellation();
      const clock = timers();
      const ready = deferred();
      const done = runForge([], {
        cwd: dir,
        command: fake(`
          process.stdin.on('end', () => process.exit(130));
          process.stdin.resume();
          process.stdout.write('ready');
        `),
        onStdout: () => ready.resolve(),
        token,
        schedule: clock.schedule,
      });
      await ready.promise;
      token.cancel();
      assert.equal((await done).code, 130);
      assert.deepEqual(clock.pending(), []);
    });

    it('kills at once a command that does not watch its stdin', async () => {
      const forge = await started({ killOnStop: true });
      forge.token.cancel();
      assert.notEqual((await forge.done).code, 0);
      assert.deepEqual(forge.clock.pending(), []);
    });

    it('does not start what is already cancelled', async () => {
      const token = cancellation();
      token.cancel();
      const started: string[] = [];
      const { code, stdout } = await run([], {
        command: fake(`process.stdout.write('ran')`),
        token,
        onStart: (command) => started.push(command),
      });
      assert.deepEqual([code, stdout, started], [130, '', []]);
    });

    it('says what it starts, before that says anything', async () => {
      const said: string[] = [];
      const { command } = await runForge(['two words'], {
        cwd: dir,
        command: fake(`process.stdout.write('out')`),
        onStart: (line) => said.push(line),
        onStdout: (text) => said.push(text),
      });
      assert.deepEqual(said, [command, 'out']);
      assert.match(command, /"two words"$/);
    });

    it('kills what forge started, when it has to kill forge', async () => {
      for (const killOnStop of [false, true]) {
        const clock = timers();
        const token = cancellation();
        const pid = deferred<number>();
        const done = runForge([], {
          cwd: dir,
          // As a compiler is: on Unix in forge's process group. On Windows
          // Node.js ends a child with its parent, unless that is detached.
          command: fake(`
            const child = require('node:child_process').spawn(process.execPath, ['-e', '${STAY}'],
              { detached: process.platform === 'win32', windowsHide: true, stdio: 'ignore' });
            process.stdin.resume();
            process.stdout.write(String(child.pid));
            ${STAY};
          `),
          onStdout: (text) => pid.resolve(Number(text)),
          token,
          schedule: clock.schedule,
          killOnStop,
        });
        const grandchild = await pid.promise;
        try {
          token.cancel();
          if (!killOnStop) {
            clock.fire(10_000);
          }
          assert.notEqual((await done).code, 0);
          await gone(grandchild);
        } finally {
          try {
            process.kill(grandchild, 'SIGKILL');
          } catch {
            // It is gone, as it should be.
          }
        }
      }
    });

    it('starts nothing once everything was stopped', async () => {
      await stopAllForge();
      const started: string[] = [];
      const { code, stdout } = await run([], {
        command: fake(`process.stdout.write('ran')`),
        onStart: (command) => started.push(command),
      });
      assert.deepEqual([code, stdout, started], [130, '', []]);
      // As the extension does when it is activated.
      useForgeSetting(forgeBin);
      assert.equal((await run([], { command: fake('') })).code, 0);
    });

    it('stops everything that runs', async () => {
      const one = await started();
      const two = await started({ killOnStop: true });
      const all = stopAllForge();
      await one.eof;
      await two.done;
      one.clock.fire(10_000);
      await all;
      assert.deepEqual([one.ended(), two.ended()], [true, true]);
    });
  });
});
