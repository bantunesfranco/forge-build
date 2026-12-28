import * as assert from 'node:assert/strict';
import type { ChildProcessWithoutNullStreams } from 'node:child_process';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { setImmediate } from 'node:timers/promises';
import { Servers, endProcess, spawnServer, type Server } from '../../src/lspServers';
import { readMetadata } from '../../src/metadata';
import { exe, forgeBin, lspBin, remove, tempDir, timers } from './support';

/** A server that answers when the test says so. */
class Fake implements Server {
  running = false;
  stopped = false;
  private answer!: () => void;
  private fail!: (error: Error) => void;

  constructor(
    readonly closed: () => void,
    private readonly all: Fake[],
  ) {}

  start(): Promise<void> {
    this.running = true;
    assert.equal(this.all.filter((one) => one.running).length, 1, 'two servers run');
    return new Promise((resolve, reject) => {
      this.answer = resolve;
      this.fail = reject;
    });
  }

  stop(): Promise<void> {
    this.stopped = true;
    this.running = false;
    this.fail?.(new Error('stopped'));
    return Promise.resolve();
  }

  async answers(): Promise<void> {
    this.answer();
    await settle();
  }

  async refuses(): Promise<void> {
    this.running = false;
    this.fail(new Error('not a language server'));
    await settle();
  }

  async crashes(): Promise<void> {
    this.running = false;
    this.closed();
    await settle();
  }
}

/** Lets the queue go on. */
async function settle(): Promise<void> {
  for (let turn = 0; turn < 5; turn++) {
    await setImmediate();
  }
}

function servers() {
  const all: Fake[] = [];
  const said: string[] = [];
  const clock = timers();
  const state = { time: 0, found: true, forge: true };
  const queue = new Servers<Fake>(
    (closed) => {
      if (!state.found) {
        return Promise.reject(new Error('not found'));
      }
      if (!state.forge) {
        return Promise.resolve(undefined);
      }
      const server = new Fake(closed, all);
      all.push(server);
      return Promise.resolve(server);
    },
    {
      started: () => said.push('started'),
      notFound: () => said.push('not found'),
      failed: (_server, error) => said.push(`failed: ${(error as Error).message}`),
      crashed: () => said.push('crashed'),
    },
    { schedule: clock.schedule, now: () => state.time },
  );
  const last = () => {
    const server = all.at(-1);
    assert.ok(server);
    return server;
  };
  return { queue, all, said, clock, state, last };
}

describe('the queue of language servers', () => {
  it('starts one, however often it is asked', async () => {
    const { queue, all, said, clock, last } = servers();
    void queue.start();
    void queue.start();
    await settle();
    void queue.start();
    await last().answers();
    void queue.start();
    await settle();
    assert.equal(all.length, 1);
    assert.deepEqual(said, ['started']);
    assert.deepEqual(clock.pending(), []);
    assert.equal(queue.running, last());
  });

  it('runs never two, when restarts come at the same time', async () => {
    const { queue, all, said, last } = servers();
    void queue.start();
    await settle();
    // The command, a setting and a new program, while the first one starts.
    void queue.restart();
    void queue.restart();
    void queue.restart();
    await settle();
    await last().answers();
    assert.equal(all.length, 2);
    assert.deepEqual(
      all.map((one) => one.stopped),
      [true, false],
    );
    assert.deepEqual(said, ['started']);
  });

  it('says once that a server cannot be started, and tries only when asked to', async () => {
    const { queue, all, said, last } = servers();
    void queue.start();
    await settle();
    await last().refuses();
    void queue.start();
    await settle();
    assert.equal(all.length, 1);
    assert.equal(last().stopped, true);
    assert.deepEqual(said, ['failed: not a language server']);
    void queue.restart();
    await settle();
    assert.equal(all.length, 2);
  });

  it('gives up on a server that does not answer', async () => {
    const { queue, said, clock, last } = servers();
    void queue.start();
    await settle();
    clock.fire(30_000);
    await settle();
    assert.equal(last().stopped, true);
    assert.deepEqual(said, ['failed: it did not answer within 30 seconds']);
  });

  it('looks again for one that was not there, and says nothing without forge', async () => {
    const { queue, all, said, state } = servers();
    state.found = false;
    await queue.start();
    assert.deepEqual(said, ['not found']);
    state.found = true;
    state.forge = false;
    await queue.start();
    assert.deepEqual([all.length, said], [0, ['not found']]);
    state.forge = true;
    void queue.start();
    await settle();
    assert.equal(all.length, 1);
  });

  it('starts a crashed server again, four times in three minutes', async () => {
    const { queue, all, said, last } = servers();
    void queue.start();
    await settle();
    for (let crash = 1; crash <= 4; crash++) {
      await last().answers();
      await last().crashes();
      assert.equal(all.length, crash + 1);
    }
    await last().answers();
    await last().crashes();
    assert.equal(all.length, 5);
    assert.equal(said.at(-1), 'crashed');
    assert.equal(said.filter((one) => one === 'crashed').length, 1);
    assert.equal(queue.running, undefined);
    await queue.start();
    assert.equal(all.length, 5);
    // Asked to, it starts over.
    void queue.restart();
    await settle();
    await last().answers();
    await last().crashes();
    assert.equal(all.length, 7);
  });

  it('forgets crashes of more than three minutes ago', async () => {
    const { queue, all, said, state, last } = servers();
    void queue.start();
    await settle();
    for (let crash = 1; crash <= 8; crash++) {
      await last().answers();
      state.time += 60_000;
      await last().crashes();
    }
    assert.equal(all.length, 9);
    assert.ok(!said.includes('crashed'));
  });

  it('counts a server that ends as soon as it has answered', async () => {
    const { queue, all, last } = servers();
    void queue.start();
    await settle();
    const first = last();
    const answered = first.answers();
    first.closed();
    await answered;
    await settle();
    assert.equal(all.length, 2);
  });

  it('pays no heed to the end of a server that it has stopped', async () => {
    const { queue, all, last } = servers();
    void queue.start();
    await settle();
    await last().answers();
    const first = last();
    void queue.restart();
    await settle();
    await last().answers();
    await first.crashes();
    assert.equal(all.length, 2);
    assert.equal(queue.running, last());
  });

  it('ends what starts when disposed, and starts nothing after', async () => {
    const { queue, all, said, last } = servers();
    void queue.start();
    await settle();
    await queue.dispose();
    assert.equal(last().stopped, true);
    assert.deepEqual(said, []);
    await queue.start();
    await queue.restart();
    assert.equal(all.length, 1);
  });
});

/** Sends `initialize` and resolves with the result. */
function initialize(child: ChildProcessWithoutNullStreams): Promise<unknown> {
  const message = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} });
  child.stdin.write(`Content-Length: ${Buffer.byteLength(message)}\r\n\r\n${message}`);
  return new Promise((resolve, reject) => {
    let out = Buffer.alloc(0);
    child.stdout.on('data', (chunk: Buffer) => {
      out = Buffer.concat([out, chunk]);
      const start = out.indexOf('\r\n\r\n') + 4;
      const length = Number(/Content-Length: (\d+)/.exec(out.toString('latin1'))?.[1]);
      if (start >= 4 && out.length >= start + length) {
        const body = out.subarray(start, start + length).toString('utf8');
        resolve((JSON.parse(body) as { result: unknown }).result);
      }
    });
    child.on('exit', () => reject(new Error('it ended')));
  });
}

describe('the process of a language server', function () {
  this.timeout(30_000);
  let dir: string;
  beforeEach(() => (dir = tempDir()));
  afterEach(() => remove(dir));

  it('is forge-lsp, which has the version that forge gives in its metadata', async () => {
    let ends = 0;
    const child = await spawnServer(lspBin(), () => ends++);
    const result = (await initialize(child)) as { serverInfo: { version: string } };
    const manifest = path.join(dir, 'project.toml');
    fs.writeFileSync(manifest, '[workspace]\nname = "a"\n');
    const read = await readMetadata(manifest);
    assert.ok('metadata' in read);
    assert.equal(result.serverInfo.version, read.metadata.forge);
    // It ends by itself once its input does.
    child.stdin.end();
    await endProcess(child, 20_000);
    assert.equal(child.exitCode, 1);
    assert.equal(ends, 1);
  });

  it('has forge end without doing anything, where forge was put in its place', async () => {
    // Without an argument forge builds the project that it finds from here up.
    fs.writeFileSync(path.join(dir, 'project.toml'), '[workspace]\nname = "a"\n');
    const renamed = path.join(dir, exe('forge-lsp'));
    fs.copyFileSync(forgeBin(), renamed);
    let out = '';
    const child = await spawnServer(renamed, () => {});
    child.stdout.on('data', (chunk: Buffer) => (out += chunk.toString()));
    child.stderr.on('data', (chunk: Buffer) => (out += chunk.toString()));
    await new Promise((resolve) => child.on('close', resolve));
    assert.equal(child.exitCode, 2, out);
    assert.match(out, /--stdio/);
    assert.equal(fs.existsSync(path.join(dir, 'build')), false);
  });

  it('is killed if it does not end', async () => {
    const child = await spawnServer(process.execPath, () => {}, [
      '-e',
      'setTimeout(() => {}, 60_000)',
    ]);
    await endProcess(child, 100);
    assert.ok(child.exitCode !== null || child.signalCode !== null);
  });

  it('says why it cannot be started', async () => {
    await assert.rejects(spawnServer(path.join(dir, exe('nothing')), () => {}), /ENOENT/);
    const text = path.join(dir, exe('text'));
    // Not executable: Linux and macOS would give one that is to a shell.
    fs.writeFileSync(text, 'no program', { mode: 0o644 });
    await assert.rejects(spawnServer(text, () => {}));
  });
});
