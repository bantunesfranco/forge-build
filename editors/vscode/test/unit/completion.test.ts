import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { cleanProject, type BuildHost } from '../../src/build';
import {
  CompletionOffer,
  compileCommandsValue,
  updateDatabase,
  type OfferHost,
} from '../../src/completion';
import { Stopper } from '../../src/operations';
import type { ProjectState } from '../../src/projects';
import { error, project, realHost, remove, skipWithoutCompiler, tempDir } from './support';

const manifestOf = (name: string) => path.resolve('/work', name, 'project.toml');
const databaseOf = (name: string) =>
  path.resolve('/work', name, 'build', 'compile_commands.json');

const state = (name: string, more: Partial<ProjectState> = {}): ProjectState => ({
  manifest: manifestOf(name),
  profile: undefined,
  target: undefined,
  root: path.dirname(manifestOf(name)),
  lastGood: project(name),
  diagnostics: [],
  problem: undefined,
  ...more,
});

/** What the offer sees and does; `answers` are given to its questions in turn. */
function fixture(...answers: (string | undefined)[]) {
  const saved = new Map<string, unknown>();
  const world = {
    current: state('app') as ProjectState | undefined,
    files: new Set<string>(),
    installed: true,
    set: false,
    created: true,
  };
  const asked: string[][] = [];
  const did: string[] = [];
  const host: OfferHost = {
    current: () => world.current,
    exists: (file) => world.files.has(file),
    memento: {
      get: <T>(key: string) => saved.get(key) as T | undefined,
      update: (key, value) => Promise.resolve(void saved.set(key, value)),
    },
    ask: (message, ...actions) => {
      asked.push([message, ...actions]);
      return Promise.resolve(answers.shift());
    },
    create: (manifest) => {
      did.push(`create ${manifest}`);
      return Promise.resolve(world.created);
    },
    cpptools: {
      installed: () => world.installed,
      isSet: () => world.set,
      set: (manifest) => {
        did.push(`set ${manifest}`);
        world.set = true;
        return Promise.resolve();
      },
    },
  };
  return { offer: new CompletionOffer(host), host, world, asked, did };
}

const CREATE = [
  'Create compile_commands.json for C/C++ code completion in app? It runs forge compdb.',
  'Create',
  'Not Now',
  "Don't Ask Again",
];
const SET = [
  'Have the C/C++ extension use it? This sets C_Cpp.default.compileCommands in the workspace settings.',
  'Set It',
  'Not Now',
];

describe('the offer of code completion', () => {
  it('asks once for each project in a session', async () => {
    const f = fixture('Not Now');
    await Promise.all([f.offer.consider(), f.offer.consider()]);
    await f.offer.consider();
    assert.deepEqual(f.asked, [CREATE]);
    assert.deepEqual(f.did, []);

    f.world.current = state('other');
    await f.offer.consider();
    assert.equal(f.asked.length, 2);
    f.world.current = state('app');
    await f.offer.consider();
    assert.equal(f.asked.length, 2);
    // The next session asks again.
    await new CompletionOffer(f.host).consider();
    assert.equal(f.asked.length, 3);
  });

  it('waits for a project that is read and well, and that has no database', async () => {
    const f = fixture();
    for (const current of [
      undefined,
      state('app', { lastGood: undefined }),
      state('app', { diagnostics: [error('broken')] }),
      state('app', { problem: { kind: 'missing', message: 'no forge' } }),
    ]) {
      f.world.current = current;
      await f.offer.consider();
    }
    f.world.current = state('built');
    f.world.files.add(databaseOf('built'));
    await f.offer.consider();
    assert.deepEqual(f.asked, []);

    // A warning breaks nothing.
    f.world.current = state('app', {
      diagnostics: [{ severity: 'warning', message: 'w', file: null, line: null }],
    });
    await f.offer.consider();
    assert.deepEqual(f.asked, [CREATE]);
  });

  it('asks only when a project becomes current, not at what changes later', async () => {
    const f = fixture();
    f.world.files.add(databaseOf('app'));
    await f.offer.consider();
    // Deleted while the project stays current, as before a fresh compdb.
    f.world.files.clear();
    await f.offer.consider();
    assert.deepEqual(f.asked, []);
    // It becomes current again.
    f.world.current = state('other');
    f.world.files.add(databaseOf('other'));
    await f.offer.consider();
    f.world.current = state('app');
    await f.offer.consider();
    assert.deepEqual(f.asked, [CREATE]);
  });

  it("remembers Don't Ask Again for the workspace", async () => {
    const f = fixture("Don't Ask Again");
    await f.offer.consider();
    f.world.current = state('other');
    await f.offer.consider();
    await new CompletionOffer(f.host).consider();
    assert.deepEqual(f.asked, [CREATE]);
    assert.deepEqual(f.did, []);
  });

  it('creates the database, then sets cpptools only on a click', async () => {
    const f = fixture('Create', 'Set It');
    await f.offer.consider();
    assert.deepEqual(f.asked, [CREATE, SET]);
    assert.deepEqual(f.did, [`create ${manifestOf('app')}`, `set ${manifestOf('app')}`]);

    for (const answer of ['Not Now', undefined]) {
      const g = fixture('Create', answer);
      await g.offer.consider();
      assert.deepEqual(g.asked, [CREATE, SET]);
      assert.deepEqual(g.did, [`create ${manifestOf('app')}`]);
    }
  });

  it('asks nothing about cpptools that is missing or set, or after a failure', async () => {
    for (const change of [{ installed: false }, { set: true }, { created: false }]) {
      const f = fixture('Create', 'Set It');
      Object.assign(f.world, change);
      await f.offer.consider();
      assert.deepEqual(f.asked, [CREATE], JSON.stringify(change));
      assert.deepEqual(f.did, [`create ${manifestOf('app')}`]);
    }
  });

  it('does not overwrite a setting that was made while it asked', async () => {
    const f = fixture('Create');
    const ask = f.host.ask.bind(f.host);
    f.host.ask = async (message, ...actions) => {
      const answer = await ask(message, ...actions);
      if (actions.includes('Set It')) {
        f.world.set = true;
        return 'Set It';
      }
      return answer;
    };
    await f.offer.consider();
    assert.deepEqual(f.did, [`create ${manifestOf('app')}`]);
  });

  it('writes the database relative to the workspace folder that has the project', () => {
    const folder = path.resolve('/work', 'space');
    const manifest = (...parts: string[]) => path.join(folder, ...parts, 'project.toml');
    assert.equal(
      compileCommandsValue(manifest(), folder),
      '${workspaceFolder}/build/compile_commands.json',
    );
    assert.equal(
      compileCommandsValue(manifest('a b', 'c'), folder),
      '${workspaceFolder}/a b/c/build/compile_commands.json',
    );
    const outside = path.resolve('/elsewhere', 'project.toml');
    const absolute = path.join(path.dirname(outside), 'build', 'compile_commands.json');
    for (const none of [undefined, folder]) {
      assert.equal(compileCommandsValue(outside, none), absolute.replaceAll('\\', '/'));
    }
  });
});

describe('compdb and clean, with forge', function () {
  this.timeout(120_000);

  const MANIFEST = `[workspace]
name = "tidy"
version = "0.1.0"
c = "17"

[bin.tidy]
sources = ["main.c"]
`;

  const real: BuildHost = realHost();
  let dir: string;
  let manifest: string;
  const file = (...parts: string[]) => path.join(dir, ...parts);
  const read = () => real.read(manifest);

  before(() => {
    dir = tempDir();
    manifest = file('project.toml');
    fs.writeFileSync(manifest, MANIFEST);
    fs.writeFileSync(file('main.c'), 'int main(void) { return 0; }\n');
  });
  after(() => remove(dir));

  it('writes the database that the offer looks for', async function () {
    await skipWithoutCompiler(this, real, manifest);
    assert.equal(await updateDatabase(real, manifest, new Stopper(), () => {}), true);
    const written = fs.readFileSync(file('build', 'compile_commands.json'), 'utf8');
    assert.match(written, /main\.c/);
    const stopped = new Stopper();
    stopped.cancel();
    assert.equal(await updateDatabase(real, manifest, stopped, () => {}), false);
  });

  it('cleans the build of the profile, and keeps the saved options', async () => {
    fs.mkdirSync(file('build', 'debug'), { recursive: true });
    fs.mkdirSync(file('build', 'release'), { recursive: true });
    fs.writeFileSync(file('build', 'options.toml'), '');
    const clean = async () => cleanProject(real, await read(), new Stopper(), () => {});
    assert.match((await clean()) ?? '', /^Removing build[\\/]debug$/);
    assert.equal(fs.existsSync(file('build', 'debug')), false);
    assert.equal(fs.existsSync(file('build', 'release')), true);
    assert.equal(fs.existsSync(file('build', 'options.toml')), true);
    assert.equal(await clean(), 'Clean! Nothing to remove');
  });

  it('fails with what forge says, and cleans nothing in an untrusted workspace', async () => {
    fs.mkdirSync(file('build', 'debug'), { recursive: true });
    const state = await read();
    const untrusted = { ...real, trusted: () => false };
    await assert.rejects(
      cleanProject(untrusted, state, new Stopper(), () => {}),
      { message: 'forge runs only in trusted workspaces' },
    );
    fs.writeFileSync(manifest, '[workspace]\nname = 1\n');
    try {
      await assert.rejects(cleanProject(real, state, new Stopper(), () => {}), {
        message: /name/,
      });
    } finally {
      fs.writeFileSync(manifest, MANIFEST);
    }
    assert.equal(fs.existsSync(file('build', 'debug')), true);
  });
});
