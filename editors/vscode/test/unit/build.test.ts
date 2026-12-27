import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { buildProject, prepare, type BuildHost, type BuildOutput } from '../../src/build';
import type { Problem } from '../../src/compilerOutput';
import {
  ForgeStartError,
  runForge,
  useForgeSetting,
  type RunForge,
  type RunOptions,
} from '../../src/forge';
import { readMetadata } from '../../src/metadata';
import { Operations, Stopper } from '../../src/operations';
import { ProjectStore, type ProjectState } from '../../src/projects';
import { VisualStudio, VisualStudioError } from '../../src/visualStudio';
import { deferred, exe, forgeBin, project, remove, tempDir } from './support';

const MANIFEST = '/work/app/project.toml';

const state = (more: Partial<ProjectState> = {}): ProjectState => ({
  manifest: MANIFEST,
  profile: undefined,
  target: undefined,
  root: '/work/app',
  lastGood: project('app', {
    targets: [
      { name: 'textkit', kind: 'static', line: 1 },
      { name: 'app', kind: 'bin', line: 2 },
    ],
  }),
  diagnostics: [],
  problem: undefined,
  ...more,
});

/** A host that answers at once, and remembers what it was asked. */
function host(answers: Partial<ProjectState> = {}, more: Partial<BuildHost> = {}) {
  const asked: string[] = [];
  const made: BuildHost = {
    trusted: () => true,
    save: () => {
      asked.push('save');
      return Promise.resolve(true);
    },
    read: (manifest) => {
      asked.push(`read ${manifest}`);
      return Promise.resolve(state(answers));
    },
    environment: (compiler) => {
      asked.push(`environment ${compiler}`);
      return Promise.resolve(undefined);
    },
    ...more,
  };
  return { host: made, asked };
}

/** A forge that prints `stderr`, in these pieces, and ends with `code`. */
function forge(code = 0, stderr: (string | Buffer)[] = []) {
  const runs: { args: string[]; opts: RunOptions }[] = [];
  const run: RunForge = (args, opts) => {
    runs.push({ args, opts });
    for (const piece of stderr) {
      opts.onStderrBytes?.(Buffer.from(piece));
      opts.onStderr?.(String(piece));
    }
    return Promise.resolve({ code, command: 'forge' });
  };
  return { run, runs };
}

function output() {
  const text: string[] = [];
  const problems: Problem[][] = [];
  const made: BuildOutput = {
    text: (chunk) => text.push(chunk),
    problems: (all) => problems.push([...all]),
  };
  return { made, text, problems };
}

describe('building', () => {
  const token = new Stopper();

  it('saves, asks forge about the project, loads the environment and builds', async () => {
    const env = { INCLUDE: 'there' };
    const { host: made, asked } = host();
    made.environment = (compiler) => {
      asked.push(`environment ${compiler}`);
      return Promise.resolve(env);
    };
    const { run, runs } = forge(3);
    const code = await buildProject(made, MANIFEST, undefined, output().made, token, run);
    assert.equal(code, 3);
    assert.deepEqual(asked, ['save', `read ${MANIFEST}`, 'environment gcc']);
    assert.deepEqual(runs[0].args, ['-m', MANIFEST, 'build', '--interrupt-on-stdin-close']);
    assert.equal(runs[0].opts.cwd, path.dirname(MANIFEST));
    assert.equal(runs[0].opts.env, env);
    assert.equal(runs[0].opts.token, token);
    assert.equal(runs[0].opts.killOnStop, undefined);
  });

  it('builds in the chosen profile, the chosen target or the one asked for', async () => {
    const built = async (answers: Partial<ProjectState>, name?: string) => {
      const { run, runs } = forge();
      await buildProject(host(answers).host, MANIFEST, name, output().made, token, run);
      return runs[0].args.slice(2, -1);
    };
    const chosen = { profile: 'release', target: 'textkit' };
    assert.deepEqual(await built(chosen), ['-p', 'release', 'build', 'textkit']);
    assert.deepEqual(await built(chosen, 'app'), ['-p', 'release', 'build', 'app']);
    assert.deepEqual(await built({ target: 'gone' }), ['build']);
  });

  it('builds nothing if a file is not saved, or the workspace is not trusted', async () => {
    const { run, runs } = forge();
    const unsaved = host({}, { save: () => Promise.resolve(false) });
    await assert.rejects(
      buildProject(unsaved.host, MANIFEST, undefined, output().made, token, run),
      /saved/,
    );
    const untrusted = host({}, { trusted: () => false });
    await assert.rejects(
      buildProject(untrusted.host, MANIFEST, undefined, output().made, token, run),
      /trusted/,
    );
    assert.deepEqual([untrusted.asked, runs], [[], []]);
  });

  it('builds nothing without the environment it needs', async () => {
    const { run, runs } = forge();
    const shown = output();
    const failing = host(
      {},
      { environment: () => Promise.reject(new VisualStudioError('no Visual Studio')) },
    );
    await assert.rejects(
      buildProject(failing.host, MANIFEST, undefined, shown.made, token, run),
      VisualStudioError,
    );
    assert.deepEqual([runs, shown.problems], [[], []]);
  });

  it('stops while it saves or loads, without starting forge', async () => {
    const never = deferred<never>().promise;
    for (const slow of [
      { save: () => never },
      { read: () => never },
      { environment: () => never },
    ]) {
      const stop = new Stopper();
      const { run, runs } = forge();
      const done = buildProject(
        host({}, slow).host,
        MANIFEST,
        undefined,
        output().made,
        stop,
        run,
      );
      stop.cancel();
      assert.equal(await done, 130);
      assert.deepEqual(runs, []);
      assert.equal(await prepare(host().host, MANIFEST, stop), undefined);
    }
  });

  it('gives the problems of the output as they come, after none', async () => {
    const shown = output();
    const { run } = forge(1, [
      'src/main.c:3:5: error: one\nsrc/ma',
      'in.c:4:1: note: see\n',
      Buffer.from('inc/h.h:1:1: warning: two'),
    ]);
    await buildProject(host().host, MANIFEST, undefined, shown.made, token, run);
    assert.deepEqual(
      shown.problems.map((all) => all.map(({ message }) => message)),
      [[], ['one'], ['one', 'two']],
    );
    const [first, second] = shown.problems.at(-1) ?? [];
    assert.equal(first.file, '/work/app/src/main.c');
    assert.equal(first.related[0].message, 'see');
    assert.equal(second.file, '/work/app/inc/h.h');
    assert.match(shown.text.join(''), /error: one/);
  });

  describe('one at a time', () => {
    /** A forge that says so, and ends like forge when its stdin ends. */
    const STAYS = `
      process.stdin.on('end', () => process.exit(130));
      process.stdin.resume();
      process.stdout.write('ready');
      setTimeout(() => process.exit(1), 60_000);
    `;
    const staying: RunForge = (args, opts) =>
      runForge(args, {
        ...opts,
        // The project of this test is not on the disk.
        cwd: process.cwd(),
        command: [process.execPath, '-e', STAYS, '--'],
      });

    /** Builds as the one operation of the project; `ready` once forge runs. */
    function building(operations: Operations, run: RunForge, stop?: Stopper) {
      const ready = deferred();
      const shown = output();
      shown.made.text = (chunk) => chunk.includes('ready') && ready.resolve();
      const done = operations.run(
        MANIFEST,
        { what: 'a build', confirm: () => Promise.resolve(true), token: stop },
        (its) => buildProject(host().host, MANIFEST, undefined, shown.made, its, run),
      );
      return { done, ready: ready.promise };
    }

    it('ends forge when stopped, and leaves the project free', async () => {
      const operations = new Operations();
      const stop = new Stopper();
      const first = building(operations, staying, stop);
      await first.ready;
      stop.cancel();
      assert.equal(await first.done, 130);
      assert.equal(await building(operations, forge(0).run).done, 0);
    });

    it('stops the first build for a second one that is to go ahead', async () => {
      const operations = new Operations();
      const first = building(operations, staying);
      await first.ready;
      const second = building(operations, forge(0).run);
      assert.deepEqual([await first.done, await second.done], [130, 0]);
    });

    it('leaves the project free when forge cannot be started', async () => {
      const operations = new Operations();
      const missing: RunForge = () => Promise.reject(new ForgeStartError('no forge', true));
      await assert.rejects(building(operations, missing).done, ForgeStartError);
      assert.equal(await building(operations, forge(0).run).done, 0);
    });
  });

  describe('with forge', function () {
    this.timeout(180_000);
    let dir: string;

    before(() => useForgeSetting(() => forgeBin()));
    after(() => useForgeSetting(() => 'forge'));
    beforeEach(() => {
      dir = tempDir();
    });
    afterEach(() => remove(dir));

    function write(file: string, text: string): string {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, text);
      return file;
    }

    /** What the extension does, with the first Visual Studio where one is needed. */
    function real() {
      const studio = new VisualStudio({
        setting: () => '',
        save: () => Promise.resolve(),
        pick: ([first]) => Promise.resolve(first),
        log: () => {},
      });
      const store = new ProjectStore({
        find: () => Promise.resolve([]),
        exists: fs.existsSync,
        trusted: () => true,
        memento: { get: () => undefined, update: () => Promise.resolve() },
        load: (manifest, profile) => readMetadata(manifest, { profile }),
        report: () => {},
      });
      const made: BuildHost = {
        trusted: () => true,
        save: () => Promise.resolve(true),
        read: async (manifest) => {
          await store.load(manifest);
          return store.state(manifest);
        },
        environment: (compiler) => studio.visualStudioEnv(compiler),
      };
      return { host: made, studio };
    }

    it('finds the errors of a project in a subfolder with spaces, and builds it', async function () {
      // A repository whose project is not at its top.
      const root = path.join(dir, 'my repo', 'sub dir (x86)');
      const manifest = write(
        path.join(root, 'project.toml'),
        `[workspace]\nname = "app"\nversion = "0.1.0"\nc = "17"\n\n` +
          `[bin.app]\nsources = ["src/*.c"]\ninclude = ["inc"]\n`,
      );
      // Every source that includes it has the same warning.
      write(path.join(root, 'inc', 'h.h'), '#pragma once\n#define TWICE 1\n#define TWICE 2\n');
      write(path.join(root, 'src', 'other.c'), '#include "h.h"\nint other(void) { return 0; }\n');
      const main = write(
        path.join(root, 'src', 'main.c'),
        '#include "h.h"\nint main(void) {\n  return missing;\n}\n',
      );

      const { host: made } = real();
      try {
        await prepare(made, manifest, new Stopper());
      } catch (error) {
        if (error instanceof VisualStudioError && /No Visual Studio/.test(error.message)) {
          console.log(`      skipped: ${error.message}`);
          this.skip();
        }
        throw error;
      }
      const build = async () => {
        const shown = output();
        const code = await buildProject(
          made,
          manifest,
          undefined,
          shown.made,
          new Stopper(),
        );
        const problems = shown.problems.at(-1) ?? [];
        return { code, problems, text: shown.text.join('') };
      };

      const broken = await build();
      assert.notEqual(broken.code, 0, broken.text);
      const error = broken.problems.find(({ severity }) => severity === 'error');
      assert.ok(error, broken.text);
      assert.equal(path.resolve(error.file), main);
      assert.equal(error.line, 3);
      assert.match(error.message, /missing/);
      const warnings = broken.problems.filter(({ file }) => file.endsWith('h.h'));
      assert.equal(warnings.length, 1, broken.text);
      assert.equal(path.resolve(warnings[0].file), path.join(root, 'inc', 'h.h'));
      assert.equal(warnings[0].line, 3);

      write(main, 'int main(void) {\n  return 0;\n}\n');
      const fixed = await build();
      assert.equal(fixed.code, 0, fixed.text);
      assert.match(fixed.text, /Build successful/);
      assert.ok(fs.existsSync(path.join(root, 'build', 'debug', 'bin', exe('app'))));
      assert.deepEqual(
        fixed.problems.filter(({ severity }) => severity === 'error'),
        [],
      );
    });
  });
});
