import * as assert from 'node:assert/strict';
import { setImmediate } from 'node:timers/promises';
import type { LoadResult, Metadata, Project } from '../../src/metadata';
import {
  ProjectStore,
  affectsProjects,
  debounce,
  isProjectManifest,
  type Host,
} from '../../src/projects';
import { deferred, type Deferred } from './support';

const project = (name: string): Project => ({
  name,
  version: '0.1.0',
  profile: 'debug',
  profiles: ['debug'],
  platform: { os: 'linux', arch: 'x86_64', compiler: 'gcc' },
  options: [],
  targets: [],
  tests: [],
});

function answer(name: string | null, message?: string): LoadResult {
  const metadata: Metadata = {
    format: 1,
    forge: '0.5.0',
    manifest: '',
    root: '',
    project: name === null ? null : project(name),
    diagnostics: message ? [{ severity: 'error', message, file: null, line: null }] : [],
  };
  return { metadata };
}

interface Run extends Deferred<LoadResult> {
  manifest: string;
  profile: string | undefined;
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
    load: (manifest, profile) => {
      const run = { ...deferred<LoadResult>(), manifest, profile };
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
        assert.ok(!affectsProjects('notes.md', kind));
        assert.ok(!affectsProjects('Project.toml', kind));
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
