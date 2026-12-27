import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import type { BuildHost } from '../../src/build';
import { explain, explainTitle, isSource, projectOf } from '../../src/explain';
import type { RunForge, RunOptions } from '../../src/forge';
import { Stopper } from '../../src/operations';
import { project, realHost, remove, skipWithoutCompiler, tempDir } from './support';

const at = (...parts: string[]) => path.resolve('/work', ...parts);
const manifestIn = (...parts: string[]) => at(...parts, 'project.toml');

/** A host that answers at once for a project in the profile `release`. */
function host(asked: string[] = []): BuildHost {
  return {
    trusted: () => true,
    save: () => {
      asked.push('save');
      return Promise.resolve(true);
    },
    read: (manifest) => {
      asked.push('read');
      return Promise.resolve({
        manifest,
        profile: 'release',
        target: 'ignored',
        root: path.dirname(manifest),
        lastGood: project('app'),
        diagnostics: [],
        problem: undefined,
      });
    },
    environment: () => {
      asked.push('environment');
      return Promise.resolve({ FROM: 'vcvars' });
    },
  };
}

function forge(code: number, stdout: string, stderr = '') {
  const runs: { args: string[]; opts: RunOptions }[] = [];
  const run: RunForge = (args, opts) => {
    runs.push({ args, opts });
    opts.onStdout?.(stdout);
    opts.onStderr?.(stderr);
    return Promise.resolve({ code, command: 'forge explain' });
  };
  return { run, runs };
}

describe('why does this rebuild', () => {
  it('is for the C and C++ sources that forge takes', () => {
    for (const file of ['a.c', 'a.cc', 'a.cpp', 'dir.h/a.cxx']) {
      assert.equal(isSource(file), true, file);
    }
    // Forge tells them apart by case.
    for (const file of ['a.h', 'a.hpp', 'a.C', 'a.CPP', 'project.toml', 'c', '.c']) {
      assert.equal(isSource(file), false, file);
    }
  });

  it('asks the deepest project that contains the file', () => {
    const manifests = [manifestIn(), manifestIn('app'), manifestIn('app', 'sub')];
    assert.equal(projectOf(manifests, at('app', 'sub', 'src', 'a.c')), manifestIn('app', 'sub'));
    assert.equal(projectOf(manifests, at('app', 'a.c')), manifestIn('app'));
    assert.equal(projectOf(manifests, at('application', 'a.c')), manifestIn());
    assert.equal(projectOf(manifests.slice(1), at('other', 'a.c')), undefined);
  });

  it('titles the tab after the file, not as a source', () => {
    assert.equal(explainTitle('/w/src/main.cpp'), '/w/src/main.cpp (explain)');
    assert.equal(isSource(explainTitle('/w/src/main.cpp')), false);
  });

  it('saves, then runs forge explain with the profile and the environment', async () => {
    const asked: string[] = [];
    const logged: string[] = [];
    const { run, runs } = forge(0, 'status: rebuild\n', 'warning: careful\n');
    const token = new Stopper();
    const text = await explain(
      host(asked),
      manifestIn('app'),
      at('app', 'src', 'a.c'),
      token,
      (line) => logged.push(line),
      run,
    );
    assert.equal(text, 'status: rebuild\n');
    assert.deepEqual(asked, ['save', 'read', 'environment']);
    const [{ args, opts }] = runs;
    assert.deepEqual(args, [
      '-m',
      manifestIn('app'),
      '-p',
      'release',
      'explain',
      ['.', 'src', 'a.c'].join(path.sep),
    ]);
    assert.equal(opts.cwd, at('app'));
    assert.deepEqual(opts.env, { FROM: 'vcvars' });
    assert.equal(opts.token, token);
    // Forge does not stop on a closed stdin here.
    assert.equal(opts.killOnStop, true);
    assert.deepEqual(logged, ['warning: careful']);
  });

  it('fails with what forge said, and logs all of it', async () => {
    const logged: string[] = [];
    const stderr = 'warning: w\r\nerror: project.toml:2: bad\r\nnote: see the log\r\n';
    const failing = (code: number, said: string) =>
      explain(
        host(),
        manifestIn('app'),
        at('app', 'a.c'),
        new Stopper(),
        (line) => logged.push(line),
        forge(code, '', said).run,
      );
    await assert.rejects(failing(1, stderr), {
      message: 'project.toml:2: bad\nnote: see the log',
    });
    assert.deepEqual(logged, [
      '$ forge explain',
      'warning: w\nerror: project.toml:2: bad\nnote: see the log',
    ]);
    await assert.rejects(failing(101, 'panicked'), { message: 'panicked' });
    await assert.rejects(failing(3, ''), { message: 'forge exited with code 3' });
  });

  it('gives nothing once stopped, and then does not start forge', async () => {
    const stopped = new Stopper();
    stopped.cancel();
    const { run, runs } = forge(0, 'text');
    assert.equal(
      await explain(host(), manifestIn(), at('a.c'), stopped, () => {}, run),
      undefined,
    );
    assert.equal(runs.length, 0);

    // Stopped while forge runs: its end is no failure.
    const token = new Stopper();
    const killed: RunForge = () => {
      token.cancel();
      return Promise.resolve({ code: 137, command: 'forge' });
    };
    assert.equal(
      await explain(host(), manifestIn(), at('a.c'), token, () => {}, killed),
      undefined,
    );
  });

  describe('with forge', function () {
    this.timeout(120_000);

    const MANIFEST = `[workspace]
name = "why"
version = "0.1.0"
c = "17"

[bin.why]
sources = ["my src/main.c"]

[bin.c]
sources = ["bin.c"]
`;

    const real = realHost();
    let dir: string;
    let manifest: string;

    before(() => {
      dir = tempDir();
      manifest = path.join(dir, 'project.toml');
      fs.writeFileSync(manifest, MANIFEST);
      fs.mkdirSync(path.join(dir, 'my src'));
      for (const file of [['my src', 'main.c'], ['bin.c'], ['loose.c']]) {
        fs.writeFileSync(path.join(dir, ...file), 'int main(void) { return 0; }\n');
      }
    });
    after(() => remove(dir));

    const why = (file: string) =>
      explain(real, manifest, path.join(dir, file), new Stopper(), () => {});

    beforeEach(async function () {
      await skipWithoutCompiler(this, real, manifest);
    });

    it('says why a source is rebuilt', async () => {
      const text = await why(path.join('my src', 'main.c'));
      assert.match(text ?? '', /^.*\[compile C\]\r?\n\s+status:\s+rebuild\r?\n\s+reason:/);
    });

    it('takes a file that has the name of a program for the file', async () => {
      // Alone, `bin.c` is the program `c` to forge.
      assert.match((await why('bin.c')) ?? '', /^build.*bin\.c.*\[compile C\]/);
    });

    it('fails for a source that no target compiles', async () => {
      await assert.rejects(why('loose.c'), { message: /^`.*loose\.c` is not a target/ });
    });

    it('fails for a broken manifest', async () => {
      fs.writeFileSync(manifest, '[workspace]\nname = 1\n');
      try {
        await assert.rejects(why('bin.c'), { message: /name/ });
      } finally {
        fs.writeFileSync(manifest, MANIFEST);
      }
    });
  });
});
