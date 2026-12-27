import * as assert from 'node:assert/strict';
import { setImmediate } from 'node:timers/promises';
import type { LoadResult, Metadata, OptionSetting, Project } from '../../src/metadata';
import {
  ProjectStore,
  affectsProjects,
  debounce,
  isInside,
  isProjectManifest,
  type Host,
} from '../../src/projects';
import { deferred, type Deferred } from './support';

const project = (name: string, profiles = ['debug']): Project => ({
  name,
  version: '0.1.0',
  profile: 'debug',
  profiles,
  platform: { os: 'linux', arch: 'x86_64', compiler: 'gcc' },
  options: [],
  targets: [],
  tests: [],
});

function metadataOf(name: string | null, message?: string): Metadata {
  return {
    format: 1,
    forge: '0.5.0',
    manifest: '',
    root: '',
    project: name === null ? null : project(name),
    diagnostics: message ? [{ severity: 'error', message, file: null, line: null }] : [],
  };
}

const answer = (name: string | null, message?: string): LoadResult => ({
  metadata: metadataOf(name, message),
});

interface Run extends Deferred<LoadResult> {
  manifest: string;
  profile: string | undefined;
  option: OptionSetting | undefined;
}

/** A host whose runs of forge end when a test says so. */
function fixture(...found: string[]) {
  const runs: Run[] = [];
  const reported: [string, string[]][] = [];
  const saved = new Map<string, unknown>();
  const workspace = { found, trusted: true, gone: new Set<string>() };
  const host: Host = {
    find: () => Promise.resolve([...workspace.found]),
    exists: (manifest) => !workspace.gone.has(manifest),
    load: (manifest, profile, option) => {
      const run = { ...deferred<LoadResult>(), manifest, profile, option };
      runs.push(run);
      return run.promise;
    },
    trusted: () => workspace.trusted,
    memento: {
      get: <T>(key: string) => saved.get(key) as T | undefined,
      update: (key, value) => Promise.resolve(void saved.set(key, value)),
    },
    report: (manifest, diagnostics) =>
      reported.push([manifest, diagnostics.map((diagnostic) => diagnostic.message)]),
  };
  const started = () => runs.map((run) => run.manifest);
  return { host, store: new ProjectStore(host), runs, started, reported, workspace };
}

/** Lets everything that is ready happen. */
const settle = () => setImmediate();

/** A store that has loaded the current of these. */
async function loaded(...found: string[]) {
  const f = fixture(...found);
  const done = f.store.refresh();
  await settle();
  f.runs[0].resolve(answer('first'));
  await done;
  f.runs.length = 0;
  f.reported.length = 0;
  return f;
}

describe('projects', () => {
  describe('finding and choosing', () => {
    it('loads only the current project, the first by path', async () => {
      const f = fixture('/w/b/project.toml', '/w/a/project.toml');
      assert.equal(f.store.current?.manifest, undefined);
      void f.store.refresh();
      await settle();
      assert.deepEqual(f.store.manifests, ['/w/a/project.toml', '/w/b/project.toml']);
      assert.equal(f.store.current?.manifest, '/w/a/project.toml');
      assert.deepEqual(f.started(), ['/w/a/project.toml']);
    });

    it('remembers the chosen project, and falls back when it is gone', async () => {
      const f = await loaded('/a', '/b');
      void f.store.select('/b');
      await settle();
      assert.equal(f.store.current?.manifest, '/b');
      assert.deepEqual(f.started(), ['/b']);
      assert.equal(new ProjectStore(f.host).current, undefined);

      const again = new ProjectStore(f.host);
      void again.refresh();
      await settle();
      assert.equal(again.current?.manifest, '/b');

      f.workspace.found = ['/a'];
      f.workspace.gone.add('/b');
      void f.store.refresh();
      await settle();
      assert.equal(f.store.current?.manifest, '/a');
    });

    it('ignores the choice of what is not there', async () => {
      const f = await loaded('/a');
      await f.store.select('/elsewhere');
      assert.equal(f.store.current?.manifest, '/a');
      assert.deepEqual(f.started(), []);
    });

    it('loads another manifest when asked, for its errors', async () => {
      const f = await loaded('/a', '/b');
      const done = f.store.load('/b');
      await settle();
      f.runs[0].resolve(answer(null, 'bad'));
      await done;
      assert.deepEqual(f.reported, [['/b', ['bad']]]);
      assert.equal(f.store.current?.manifest, '/a');

      void f.store.refresh();
      await settle();
      assert.deepEqual(f.started().slice(1).sort(), ['/a', '/b']);
    });

    it('passes the profile of each project, and remembers it', async () => {
      const f = await loaded('/a');
      void f.store.setProfile('/a', 'release');
      await settle();
      assert.equal(f.runs[0].profile, 'release');
      assert.equal(f.store.current?.profile, 'release');
      assert.equal(new ProjectStore(f.host).state('/a').profile, 'release');
      f.runs[0].resolve(answer('first'));
      await settle();
      void f.store.setProfile('/a', undefined);
      await settle();
      assert.equal(f.runs[1].profile, undefined);
    });
  });

  describe('state', () => {
    it('keeps the last good project of a broken manifest', async () => {
      const f = await loaded('/a');
      let changes = 0;
      f.store.onDidChange(() => changes++);
      const done = f.store.refresh();
      await settle();
      f.runs[0].resolve(answer(null, 'bad'));
      await done;
      assert.equal(f.store.lastGood?.name, 'first');
      assert.deepEqual(
        f.store.current?.diagnostics.map((d) => d.message),
        ['bad'],
      );
      assert.deepEqual(f.reported, [['/a', ['bad']]]);
      assert.ok(changes > 0);
    });

    it('underlines nothing when forge could not say, and shows why', async () => {
      const f = await loaded('/a');
      const done = f.store.refresh();
      await settle();
      f.runs[0].resolve({ problem: { kind: 'missing', message: 'no forge' } });
      await done;
      assert.equal(f.store.current?.problem?.kind, 'missing');
      assert.equal(f.store.lastGood?.name, 'first');
      assert.deepEqual(f.reported, [['/a', []]]);
    });

    it('takes a load that throws as a failure', async () => {
      const f = fixture('/a');
      f.host.load = () => Promise.reject(new Error('boom'));
      await f.store.refresh();
      assert.deepEqual(f.store.current?.problem, { kind: 'failed', message: 'boom' });
    });

    it('clears a manifest that is deleted, and ignores a late answer for it', async () => {
      const f = await loaded('/a', '/b');
      void f.store.load('/b');
      await settle();
      f.workspace.found = ['/a'];
      f.workspace.gone.add('/b');
      void f.store.refresh();
      await settle();
      assert.deepEqual(f.reported, [['/b', []]]);
      f.runs[0].resolve(answer(null, 'late'));
      await settle();
      assert.deepEqual(f.reported, [['/b', []]]);
      assert.deepEqual(f.store.state('/b').diagnostics, []);
    });

    /** A store that has also loaded `/b`, which forge has something to say about. */
    async function withErrorsIn(manifest: string) {
      const f = await loaded('/a', manifest);
      const done = f.store.load(manifest);
      await settle();
      f.runs[0].resolve(answer(null, 'bad'));
      await done;
      const dropped: string[] = [];
      f.store.onDidDrop((one) => dropped.push(one));
      f.runs.length = 0;
      f.reported.length = 0;
      return { ...f, dropped };
    }

    it('forgets a manifest that left the workspace, and clears what was said of it', async () => {
      const f = await withErrorsIn('/b');
      assert.deepEqual(f.store.known, ['/a', '/b']);
      void f.store.load('/b');
      await settle();
      let changes = 0;
      f.store.onDidChange(() => changes++);
      f.store.leave('/b', false);
      assert.deepEqual(f.store.manifests, ['/a']);
      assert.deepEqual(f.store.known, ['/a']);
      assert.deepEqual(f.reported, [['/b', []]]);
      assert.deepEqual(f.dropped, ['/b']);
      assert.ok(changes > 0);
      f.runs[0].resolve(answer(null, 'late'));
      await settle();
      assert.deepEqual(f.reported, [['/b', []]]);
    });

    it('keeps the errors of a manifest that left the workspace and is still open', async () => {
      const f = await withErrorsIn('/b');
      f.store.leave('/b', true);
      assert.deepEqual(f.store.manifests, ['/a']);
      assert.deepEqual(f.reported, []);
      assert.deepEqual(
        f.store.state('/b').diagnostics.map((d) => d.message),
        ['bad'],
      );
      assert.deepEqual(f.dropped, ['/b']);
      f.workspace.found = ['/a'];
      void f.store.refresh();
      await settle();
      assert.deepEqual(f.started().sort(), ['/a', '/b']);
    });

    it('drops a manifest that is deleted', async () => {
      const f = await withErrorsIn('/b');
      f.workspace.found = ['/a'];
      f.workspace.gone.add('/b');
      void f.store.refresh();
      await settle();
      assert.deepEqual(f.dropped, ['/b']);
    });
  });

  describe('refreshing', () => {
    it('runs forge once at a time for a manifest, and once more after', async () => {
      const f = await loaded('/a');
      let done = 0;
      const first = f.store.load('/a').then(() => done++);
      await settle();
      const second = f.store.load('/a').then(() => done++);
      const third = f.store.load('/a').then(() => done++);
      await settle();
      assert.equal(f.runs.length, 1);

      f.runs[0].resolve(answer('outdated', 'old news'));
      await settle();
      assert.equal(f.runs.length, 2);
      assert.equal(done, 0);
      assert.equal(f.store.lastGood?.name, 'first');
      assert.deepEqual(f.reported, []);

      f.runs[1].resolve(answer('newest'));
      await Promise.all([first, second, third]);
      assert.equal(f.store.lastGood?.name, 'newest');
      assert.equal(f.runs.length, 2);
    });

    it('does not make one manifest wait for another', async () => {
      const f = await loaded('/a');
      void f.store.load('/a');
      void f.store.load('/b');
      await settle();
      assert.deepEqual(f.started(), ['/a', '/b']);
      f.runs[1].resolve(answer(null, 'b'));
      await settle();
      assert.deepEqual(f.reported, [['/b', ['b']]]);
    });

    it('takes the later of two searches for manifests', async () => {
      const f = fixture();
      const searches: Deferred<string[]>[] = [];
      f.host.find = () => {
        searches.push(deferred<string[]>());
        return searches[searches.length - 1].promise;
      };
      void f.store.refresh();
      void f.store.refresh();
      await settle();
      assert.equal(searches.length, 1);
      searches[0].resolve(['/old']);
      await settle();
      searches[1].resolve(['/new']);
      await settle();
      assert.deepEqual(f.store.manifests, ['/new']);
      assert.deepEqual(f.started(), ['/new']);
    });

    it('starts nothing in an untrusted workspace, until it is trusted', async () => {
      const f = fixture('/a');
      f.workspace.trusted = false;
      await f.store.refresh();
      await f.store.load('/b');
      await f.store.select('/a');
      await f.store.setProfile('/a', 'release');
      assert.deepEqual(f.started(), []);

      f.workspace.trusted = true;
      void f.store.refresh();
      await settle();
      assert.deepEqual(f.started().sort(), ['/a', '/b']);
    });

    it('starts nothing once it is disposed, and says nothing', async () => {
      const f = await loaded('/a');
      void f.store.load('/a');
      await settle();
      void f.store.load('/a');
      f.store.dispose();
      f.runs[0].resolve(answer(null, 'late'));
      await f.store.refresh();
      await f.store.load('/a');
      assert.equal(f.runs.length, 1);
      assert.deepEqual(f.reported, []);
    });
  });

  describe('the chosen target', () => {
    it('is remembered for each project', async () => {
      const f = await loaded('/a', '/b');
      let changes = 0;
      f.store.onDidChange(() => changes++);
      await f.store.setTarget('/a', 'core');
      assert.equal(changes, 1);
      assert.equal(f.store.state('/a').target, 'core');
      assert.equal(f.store.state('/b').target, undefined);
      assert.equal(new ProjectStore(f.host).state('/a').target, 'core');
      await f.store.setTarget('/a', null);
      assert.equal(f.store.state('/a').target, undefined);
      // It is not passed to `metadata`, so nothing is asked.
      assert.deepEqual(f.started(), []);
    });
  });

  describe('a profile that the manifest no longer declares', () => {
    /** A store that has chosen `gone` and is asking forge with it. */
    async function chosen() {
      const f = await loaded('/a');
      const done = f.store.setProfile('/a', 'gone');
      await settle();
      return { ...f, done };
    }

    it('is forgotten, once forge answers without it', async () => {
      const f = await chosen();
      f.runs[0].resolve(answer(null, 'unknown profile'));
      await settle();
      assert.equal(f.runs[1].profile, undefined);
      f.runs[1].resolve(answer('second'));
      await f.done;
      assert.equal(f.store.state('/a').profile, undefined);
      assert.equal(f.store.lastGood?.name, 'second');
      assert.deepEqual(f.store.current?.diagnostics, []);
      assert.deepEqual(f.reported, [['/a', []]]);
    });

    it('is kept while the manifest is broken, which shows the first answer', async () => {
      for (const second of [
        answer(null, 'other'),
        { problem: { kind: 'missing', message: 'no forge' } } satisfies LoadResult,
        // Declared after all: it is that profile which is broken.
        { metadata: { ...metadataOf('second'), project: project('second', ['debug', 'gone']) } },
      ]) {
        const f = await chosen();
        f.runs[0].resolve(answer(null, 'bad'));
        await settle();
        f.runs[1].resolve(second);
        await f.done;
        assert.equal(f.store.state('/a').profile, 'gone');
        assert.equal(f.store.lastGood?.name, 'first');
        assert.deepEqual(f.reported, [['/a', ['bad']]]);
      }
    });

    it('does not undo a profile chosen while forge was asked again', async () => {
      const f = await chosen();
      f.runs[0].resolve(answer(null, 'unknown profile'));
      await settle();
      const newer = f.store.setProfile('/a', 'release');
      await settle();
      f.runs[1].resolve(answer('second'));
      await settle();
      assert.equal(f.store.state('/a').profile, 'release');
      assert.equal(f.runs[2].profile, 'release');
      f.runs[2].resolve(answer('third'));
      await Promise.all([f.done, newer]);
      assert.equal(f.store.lastGood?.name, 'third');
    });

    it('says nothing of a manifest that left while the choice was stored', async () => {
      const f = await chosen();
      f.runs[0].resolve(answer(null, 'unknown profile'));
      await settle();
      const stored = deferred();
      const update = f.host.memento.update.bind(f.host.memento);
      f.host.memento.update = (key, value) => update(key, value).then(() => stored.promise);
      f.runs[1].resolve(answer('second', 'a warning'));
      await settle();
      f.store.leave('/a', false);
      stored.resolve();
      await f.done;
      assert.deepEqual(f.reported, [['/a', []]]);
    });

    it('nor one that is stored and not yet loaded with', async () => {
      const f = await chosen();
      f.runs[0].resolve(answer(null, 'unknown profile'));
      await settle();
      // VS Code has a new value before it has stored it, and loads only then.
      const stored = deferred();
      const update = f.host.memento.update.bind(f.host.memento);
      f.host.memento.update = (key, value) => update(key, value).then(() => stored.promise);
      void f.store.setProfile('/a', 'release');
      f.runs[1].resolve(answer('second'));
      await settle();
      assert.equal(f.store.state('/a').profile, 'release');
      stored.resolve();
      await settle();
      assert.equal(f.runs[2].profile, 'release');
    });

    it('asks only once when no profile is chosen', async () => {
      const f = await loaded('/a');
      const done = f.store.load('/a');
      await settle();
      f.runs[0].resolve(answer(null, 'bad'));
      await done;
      assert.equal(f.runs.length, 1);
    });
  });

  describe('setting an option', () => {
    const setting = { name: 'n', value: '2' };

    it('asks forge with the option and profile, and takes what it answers', async () => {
      const f = await loaded('/a');
      void f.store.setProfile('/a', 'release');
      await settle();
      f.runs[0].resolve(answer('first'));
      await settle();
      let changes = 0;
      f.store.onDidChange(() => changes++);
      const done = f.store.setOption('/a', setting);
      await settle();
      assert.equal(f.runs[1].profile, 'release');
      assert.deepEqual(f.runs[1].option, setting);
      f.runs[1].resolve(answer('set'));
      assert.equal(await done, undefined);
      assert.equal(f.store.lastGood?.name, 'set');
      assert.equal(changes, 1);
    });

    it('says why forge refuses, and keeps the state as it was', async () => {
      for (const [result, message] of [
        [answer(null, 'not a whole number'), 'not a whole number'],
        [{ problem: { kind: 'missing', message: 'no forge' } } satisfies LoadResult, 'no forge'],
      ] as const) {
        const f = await loaded('/a');
        const before = f.store.state('/a');
        let changes = 0;
        f.store.onDidChange(() => changes++);
        const done = f.store.setOption('/a', setting);
        await settle();
        f.runs[0].resolve(result);
        assert.equal(await done, message);
        assert.deepEqual(f.store.state('/a'), before);
        assert.deepEqual(f.reported, []);
        assert.equal(changes, 0);
      }
    });

    it('takes its turn between the loads of a manifest', async () => {
      const f = await loaded('/a');
      void f.store.load('/a');
      await settle();
      const set = f.store.setOption('/a', setting);
      await settle();
      assert.equal(f.runs.length, 1);
      f.runs[0].resolve(answer('loaded'));
      await settle();
      assert.equal(f.runs.length, 2);
      assert.deepEqual(f.runs[1].option, setting);

      const after = f.store.load('/a');
      await settle();
      assert.equal(f.runs.length, 2);
      f.runs[1].resolve(answer('set'));
      await set;
      await settle();
      assert.equal(f.runs[2].option, undefined);
      f.runs[2].resolve(answer('newest'));
      await after;
      assert.equal(f.store.lastGood?.name, 'newest');
    });

    it('does not lose its turn to a load that throws', async () => {
      const f = await loaded('/a');
      const load = f.host.load.bind(f.host);
      f.host.load = () => Promise.reject(new Error('boom'));
      assert.equal(await f.store.setOption('/a', setting), 'boom');
      f.host.load = load;
      void f.store.load('/a');
      await settle();
      assert.equal(f.runs.length, 1);
    });

    it('starts nothing in an untrusted workspace', async () => {
      const f = await loaded('/a');
      f.workspace.trusted = false;
      assert.equal(await f.store.setOption('/a', setting), undefined);
      assert.deepEqual(f.started(), []);
    });
  });

  describe('which files matter', () => {
    it('finds project.toml outside build and node_modules', () => {
      for (const yes of ['project.toml', 'a/b/project.toml', 'a\\builder\\project.toml']) {
        assert.ok(isProjectManifest(yes), yes);
      }
      for (const no of [
        'Project.toml',
        'my-project.toml',
        'build/project.toml',
        'a/build/b/project.toml',
        'node_modules/x/project.toml',
        'a\\node_modules\\project.toml',
      ]) {
        assert.ok(!isProjectManifest(no), no);
      }
    });

    it('refreshes for manifests, and for sources and folders that come or go', () => {
      for (const kind of ['create', 'change', 'delete'] as const) {
        assert.ok(affectsProjects('a/project.toml', kind));
        assert.ok(!affectsProjects('build/debug/gen.cpp', kind));
        assert.ok(!affectsProjects('a/node_modules/x.h', kind));
        assert.ok(!affectsProjects('.git/index', kind));
      }
      for (const kind of ['create', 'change'] as const) {
        assert.ok(!affectsProjects('notes.md', kind));
        assert.ok(!affectsProjects('Project.toml', kind));
      }
      // What is deleted cannot be asked whether it was a folder, which is
      // reported without the files in it, and may have a dot.
      for (const gone of ['notes.md', 'tests/v1.0', 'Project.toml']) {
        assert.ok(affectsProjects(gone, 'delete'), gone);
      }
      for (const kind of ['create', 'delete'] as const) {
        for (const file of ['a.c', 'a.cc', 'a.cpp', 'a.cxx', 'a.h', 'a.hh', 'a.hpp', 'a.hxx']) {
          assert.ok(affectsProjects(`src/${file}`, kind), file);
        }
        // a folder is reported without the files in it
        assert.ok(affectsProjects('tests/unit', kind));
      }
      assert.ok(!affectsProjects('a.cpp', 'change'));
    });

    it('tells what is inside a folder', () => {
      assert.equal(isInside('/w/a', '/w/a/project.toml'), true);
      assert.equal(isInside('/w/a', '/w/a/..b/project.toml'), true);
      assert.equal(isInside('/w/a', '/w/a'), false);
      assert.equal(isInside('/w/a', '/w/ab/project.toml'), false);
      assert.equal(isInside('/w/a', '/w/project.toml'), false);
      if (process.platform === 'win32') {
        assert.equal(isInside('C:\\w', 'c:\\W\\project.toml'), true);
        assert.equal(isInside('C:\\w', 'D:\\w\\project.toml'), false);
      }
    });

    it('waits until the events have stopped', () => {
      let next: (() => void) | undefined;
      let runs = 0;
      const later = debounce(
        () => runs++,
        500,
        (run, ms) => {
          assert.equal(ms, 500);
          next = run;
          return () => (next = undefined);
        },
      );
      later();
      later();
      assert.equal(runs, 0);
      next?.();
      assert.equal(runs, 1);
      later();
      later.dispose();
      assert.equal(next, undefined);
    });
  });
});
