import * as assert from 'node:assert/strict';
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { createHash } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import {
  LspMissing,
  findLsp,
  runnable,
  stampOf,
  versionsDiffer,
  watchProgram,
  type ForgeAnswer,
} from '../../src/lspProgram';
import { exe, lspBin, remove, tempDir, timers } from './support';

const windows = process.platform === 'win32';

/** An executable file, for what is only looked for. */
function plant(folder: string, name: string): string {
  fs.mkdirSync(folder, { recursive: true });
  const file = path.join(folder, exe(name));
  fs.writeFileSync(file, name);
  fs.chmodSync(file, 0o755);
  return file;
}

/** The real forge-lsp, as `cargo install` puts it somewhere. */
function install(folder: string): string {
  fs.mkdirSync(folder, { recursive: true });
  const file = path.join(folder, exe('forge-lsp'));
  fs.copyFileSync(lspBin(), file);
  fs.chmodSync(file, 0o755);
  return file;
}

/** Another build of it: the same program, with other bytes. */
function update(file: string, mark = 'x'): void {
  const next = `${file}.next`;
  fs.writeFileSync(next, Buffer.concat([fs.readFileSync(file), Buffer.from(mark)]));
  fs.chmodSync(next, 0o755);
  fs.renameSync(next, file);
}

const version = (file: string) => execFileSync(file, ['--version'], { encoding: 'utf8' });

/** Runs a server, which waits for its input, until `end`. */
async function running(file: string): Promise<{ end(): Promise<void> }> {
  const child: ChildProcess = spawn(file, [], { stdio: ['pipe', 'ignore', 'ignore'] });
  await new Promise((resolve, reject) => child.once('spawn', resolve).once('error', reject));
  const ended = new Promise((resolve) => child.once('exit', resolve));
  return {
    end: async () => {
      child.stdin?.end();
      await ended;
    },
  };
}

describe('the forge-lsp program', function () {
  this.timeout(30_000);
  const PATH = process.env.PATH;
  let dir: string;

  beforeEach(() => {
    dir = tempDir();
    process.env.PATH = '';
  });
  afterEach(() => {
    process.env.PATH = PATH;
    remove(dir);
  });

  const at = (...parts: string[]) => path.join(dir, ...parts);
  const missing = (kind: LspMissing['kind'], message: RegExp) => (error: unknown) => {
    assert.ok(error instanceof LspMissing, String(error));
    assert.equal(error.kind, kind);
    assert.match(error.message, message);
    return true;
  };

  describe('looking for it', () => {
    it('takes the setting and no other', () => {
      const forge = plant(at('bin'), 'forge');
      plant(at('bin'), 'forge-lsp');
      const set = plant(at('elsewhere'), 'my lsp');
      assert.equal(findLsp(set, forge), set);
      assert.throws(
        () => findLsp(at(exe('nothing')), forge),
        missing('setting', /^there is no forge-lsp at "/),
      );
      assert.throws(
        () => findLsp(path.join('bin', exe('forge-lsp')), forge),
        missing('setting', /^forge\.lspPath must be an absolute path or a name on the PATH/),
      );
      assert.throws(() => findLsp('lsp-of-mine', forge), missing('setting', /is not on the PATH/));
      process.env.PATH = at('elsewhere');
      assert.equal(findLsp('my lsp', forge), set);
    });

    it('says of a path of another system what forge.path says', () => {
      const forge = plant(at('bin'), 'forge');
      plant(at('bin'), 'forge-lsp');
      assert.throws(
        () => findLsp('C:\\tools\\forge-lsp.exe', forge, 'linux'),
        missing('setting', /^forge\.lspPath is a Windows path, but this window runs on Linux\. /),
      );
      assert.throws(
        () => findLsp('/usr/bin/forge-lsp', forge, 'win32'),
        missing('setting', /^forge\.lspPath is a Linux or macOS path.*"forge-lsp".*PATH/s),
      );
    });

    it('takes an .exe only on Windows', function () {
      if (!windows) {
        this.skip();
      }
      const script = at('forge-lsp.cmd');
      fs.writeFileSync(script, '@echo off\r\n');
      assert.throws(
        () => findLsp(script, plant(at('bin'), 'forge')),
        missing('setting', /^forge\.lspPath must name an \.exe/),
      );
    });

    it('takes the one beside forge, before the one on the PATH', () => {
      const forge = plant(at('bin'), 'forge');
      const beside = plant(at('bin'), 'forge-lsp');
      plant(at('path'), 'forge-lsp');
      process.env.PATH = at('path');
      assert.equal(findLsp('', forge), beside);
      assert.equal(findLsp(undefined, forge), beside);
      assert.equal(findLsp('  ', forge), beside);
    });

    it('follows a link to forge, and then looks beside the link', function () {
      const real = plant(at('cellar'), 'forge');
      const link = at('bin', exe('forge'));
      fs.mkdirSync(at('bin'));
      try {
        fs.symlinkSync(real, link, 'file');
      } catch (error) {
        // Windows lets only some users make a link to a file.
        assert.equal((error as NodeJS.ErrnoException).code, 'EPERM');
        this.skip();
      }
      const beside = plant(at('bin'), 'forge-lsp');
      assert.equal(findLsp('', link), beside);
      const behind = plant(at('cellar'), 'forge-lsp');
      assert.equal(findLsp('', link), behind);
    });

    it('takes the one on the PATH for a forge without one', () => {
      const forge = plant(at('old'), 'forge');
      const other = plant(at('path'), 'forge-lsp');
      process.env.PATH = at('path');
      assert.equal(findLsp('', forge), other);
    });

    it('says that there is none, and takes none from the current directory', () => {
      const forge = plant(at('old'), 'forge');
      plant(dir, 'forge-lsp');
      const cwd = process.cwd();
      process.chdir(dir);
      try {
        process.env.PATH = ['', '.'].join(path.delimiter);
        assert.throws(() => findLsp('', forge), missing('none', /not on the PATH/));
      } finally {
        process.chdir(cwd);
      }
    });
  });

  describe('the copy that runs on Windows', () => {
    const storage = () => at('storage');
    const hash = (file: string) =>
      createHash('sha256').update(fs.readFileSync(file)).digest('hex').slice(0, 16);
    const folders = () => fs.readdirSync(path.join(storage(), 'lsp')).sort();

    it('is the program itself elsewhere', async () => {
      const program = install(at('bin'));
      assert.equal(await runnable(program, storage(), 'linux'), program);
      assert.equal(await runnable(program, storage(), 'darwin'), program);
      assert.equal(fs.existsSync(storage()), false);
    });

    it('has the same bytes, in a folder named after them', async () => {
      const program = install(at('bin'));
      const copy = await runnable(program, storage(), 'win32');
      assert.equal(copy, path.join(storage(), 'lsp', hash(program), 'forge-lsp.exe'));
      assert.deepEqual(fs.readFileSync(copy), fs.readFileSync(program));
      // Only Windows runs the copy, which needs no permission there.
      if (windows) {
        assert.match(version(copy), /^forge-lsp \d/);
      }
      assert.deepEqual(fs.readdirSync(path.dirname(copy)), ['forge-lsp.exe']);
    });

    it('is made once, and again if it is damaged', async () => {
      const program = install(at('bin'));
      const copy = await runnable(program, storage(), 'win32');
      const old = new Date(2000, 0, 1);
      fs.utimesSync(copy, old, old);
      assert.equal(await runnable(program, storage(), 'win32'), copy);
      assert.equal(fs.statSync(copy).mtime.getFullYear(), 2000);
      fs.writeFileSync(copy, 'half a copy');
      assert.equal(await runnable(program, storage(), 'win32'), copy);
      assert.deepEqual(fs.readFileSync(copy), fs.readFileSync(program));
    });

    it('can be made by several windows at once', async () => {
      const program = install(at('bin'));
      const copies = await Promise.all(
        [1, 2, 3, 4].map(() => runnable(program, storage(), 'win32')),
      );
      assert.equal(new Set(copies).size, 1);
      assert.deepEqual(fs.readFileSync(copies[0]), fs.readFileSync(program));
      assert.deepEqual(fs.readdirSync(path.dirname(copies[0])), ['forge-lsp.exe']);
    });

    /** As if it had last been asked for long ago. */
    const age = (copy: string) => {
      const old = new Date(2000, 0, 1);
      fs.utimesSync(path.dirname(copy), old, old);
    };

    it('leaves a copy that another window may be about to run', async () => {
      const program = install(at('bin'));
      const bytes = fs.readFileSync(program);
      const first = await runnable(program, storage(), 'win32');
      age(first);
      // Asked for again, so that it is not old any more.
      await runnable(program, storage(), 'win32');
      update(program);
      await runnable(program, storage(), 'win32');
      assert.deepEqual(fs.readFileSync(first), bytes);
    });

    it('removes the copies of other versions', async () => {
      const program = install(at('bin'));
      age(await runnable(program, storage(), 'win32'));
      update(program);
      const copy = await runnable(program, storage(), 'win32');
      assert.deepEqual(folders(), [hash(program)]);
      assert.deepEqual(fs.readFileSync(copy), fs.readFileSync(program));
    });

    it('leaves a copy that another window runs, until it has ended', async function () {
      if (!windows) {
        this.skip();
      }
      const program = install(at('bin'));
      const first = await runnable(program, storage());
      const server = await running(first);
      update(program);
      age(first);
      try {
        const second = await runnable(program, storage());
        assert.equal(folders().length, 2);
        assert.ok(fs.existsSync(first));
        assert.match(version(second), /^forge-lsp \d/);
      } finally {
        await server.end();
      }
      await runnable(program, storage());
      assert.deepEqual(folders(), [hash(program)]);
    });

    it('lets the installed program be replaced while the copy runs', async function () {
      if (!windows) {
        this.skip();
      }
      const program = install(at('bin'));
      // What Windows does with a program that runs from where it is installed.
      const direct = await running(program);
      try {
        assert.throws(() => update(program), /EPERM|EBUSY|EACCES/);
      } finally {
        await direct.end();
      }
      const server = await running(await runnable(program, storage()));
      try {
        update(program);
      } finally {
        await server.end();
      }
    });
  });

  describe('watching it', () => {
    function watched(file: string) {
      const clock = timers();
      const seen = { changes: 0 };
      const watcher = watchProgram(file, () => seen.changes++, clock.schedule);
      /** Lets it look once, and says how often it has called. */
      const look = () => {
        clock.fire(2000);
        return seen.changes;
      };
      return { clock, watcher, look };
    }

    it('calls once, when a new file has stayed the same for two looks', () => {
      const file = plant(dir, 'forge-lsp');
      const { look } = watched(file);
      assert.equal(look(), 0);
      update(file);
      assert.equal(look(), 0);
      assert.equal(look(), 1);
      assert.equal(look(), 1);
      update(file);
      look();
      assert.equal(look(), 2);
    });

    it('waits for a slow write to end', () => {
      const file = plant(dir, 'forge-lsp');
      const { look } = watched(file);
      for (const part of ['one', 'two', 'three']) {
        fs.appendFileSync(file, part);
        assert.equal(look(), 0);
      }
      assert.equal(look(), 1);
    });

    it('takes a file that is gone for a while as no change', () => {
      const file = plant(dir, 'forge-lsp');
      const { look } = watched(file);
      fs.renameSync(file, `${file}.away`);
      look();
      look();
      assert.equal(look(), 0);
      fs.renameSync(`${file}.away`, file);
      look();
      assert.equal(look(), 0);
    });

    it('sees a file that is removed and made anew, and one that appears', () => {
      const file = plant(dir, 'forge-lsp');
      const removed = watched(file);
      fs.rmSync(file);
      assert.equal(removed.look(), 0);
      fs.writeFileSync(file, 'the next one');
      assert.equal(removed.look(), 0);
      assert.equal(removed.look(), 1);

      const later = at(exe('later'));
      const appeared = watched(later);
      assert.equal(appeared.look(), 0);
      fs.writeFileSync(later, 'here');
      appeared.look();
      assert.equal(appeared.look(), 1);
    });

    it('stops looking once disposed', () => {
      const { clock, watcher } = watched(plant(dir, 'forge-lsp'));
      assert.deepEqual(clock.pending(), [2000]);
      watcher.dispose();
      assert.deepEqual(clock.pending(), []);
    });
  });

  describe('comparing versions', () => {
    it('speaks of two that are known to differ', () => {
      const forge = plant(dir, 'forge');
      const answer: ForgeAnswer = { file: forge, stamp: stampOf(forge), version: '0.5.0' };
      assert.equal(versionsDiffer(answer, '0.4.0', forge), true);
      assert.equal(versionsDiffer(answer, '0.5.0', forge), false);
      assert.equal(versionsDiffer(answer, undefined, forge), false);
      assert.equal(versionsDiffer(undefined, '0.4.0', forge), false);
      assert.equal(versionsDiffer({ file: forge, stamp: answer.stamp }, '0.4.0', forge), false);
      // It was another forge that said it.
      assert.equal(versionsDiffer(answer, '0.4.0', at(exe('other'))), false);
      // forge has been updated since, and not been asked.
      update(forge);
      assert.equal(versionsDiffer(answer, '0.4.0', forge), false);
    });
  });
});
