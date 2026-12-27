import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { runForge, useForgeSetting, type RunForge } from '../../src/forge';
import { MetadataError, parseMetadata, readMetadata } from '../../src/metadata';
import { ProjectStore } from '../../src/projects';
import { forgeBin, remove, tempDir } from './support';

const GOOD = `[workspace]
name = "demo"
version = "0.1.0"
c = "17"

[bin.demo]
sources = ["main.c"]
`;

const EMPTY = { format: 1, forge: '0.5.0', manifest: '/p/project.toml', root: '/p' };

/** A stand-in for forge that prints this and exits with that code. */
function answers(code: number, stdout: string, stderr = ''): RunForge {
  const script = `
    process.stdout.write(${JSON.stringify(stdout)});
    process.stderr.write(${JSON.stringify(stderr)});
    process.exitCode = ${code};
  `;
  return (args, opts) =>
    runForge(args, { ...opts, command: [process.execPath, '-e', script, '--'] });
}

describe('metadata', function () {
  this.timeout(30_000);
  let manifest: string;

  beforeEach(() => {
    const dir = tempDir();
    manifest = path.join(dir, 'project.toml');
    fs.writeFileSync(manifest, GOOD);
    fs.writeFileSync(path.join(dir, 'main.c'), 'int main(void) { return 0; }\n');
    useForgeSetting(() => forgeBin());
  });
  afterEach(() => {
    useForgeSetting(() => 'forge');
    remove(path.dirname(manifest));
  });

  describe('parseMetadata', () => {
    it('reads a document, unknown fields and all', () => {
      const text = JSON.stringify({ ...EMPTY, project: null, diagnostics: [], later: true });
      assert.equal(parseMetadata(`${text}\n`).project, null);
    });

    it('refuses a format it does not know, and says which side is older', () => {
      for (const [format, kind, advice] of [
        [2, 'newerFormat', /update the .*extension/i],
        [0, 'olderFormat', /update forge/i],
      ] as const) {
        assert.throws(
          () => parseMetadata(JSON.stringify({ format })),
          (error) =>
            error instanceof MetadataError && error.kind === kind && advice.test(error.message),
        );
      }
    });

    it('refuses what is not a metadata document', () => {
      for (const text of ['', 'no', '[]', 'null', '{}', JSON.stringify(EMPTY)]) {
        assert.throws(
          () => parseMetadata(text),
          (error) => error instanceof MetadataError && error.kind === 'invalid',
          text,
        );
      }
    });
  });

  describe('readMetadata', () => {
    it('reads the project of a manifest, in the profile asked for', async () => {
      const result = await readMetadata(manifest);
      assert.ok(!('problem' in result), JSON.stringify(result));
      assert.equal(result.metadata.project?.name, 'demo');
      assert.equal(result.metadata.project?.profile, 'debug');
      assert.deepEqual(
        result.metadata.project?.targets.map((target) => [target.name, target.kind, target.line]),
        [['demo', 'bin', 6]],
      );

      const release = await readMetadata(manifest, { profile: 'release' });
      assert.ok(!('problem' in release));
      assert.equal(release.metadata.project?.profile, 'release');
    });

    it('gives the error of a broken manifest, with its line', async () => {
      fs.writeFileSync(manifest, GOOD.replace('sources', 'sauces'));
      const result = await readMetadata(manifest);
      assert.ok(!('problem' in result), JSON.stringify(result));
      assert.equal(result.metadata.project, null);
      const [diagnostic] = result.metadata.diagnostics;
      assert.equal(diagnostic.severity, 'error');
      assert.equal(diagnostic.line, 7);
    });

    async function problem(run?: RunForge) {
      const result = await readMetadata(manifest, { run });
      assert.ok('problem' in result, JSON.stringify(result));
      return result.problem;
    }

    it('says that forge is missing', async () => {
      useForgeSetting(() => path.join(path.dirname(manifest), 'no-forge.exe'));
      assert.equal((await problem()).kind, 'missing');
    });

    it('says that forge is too old to have the command', async () => {
      const old = answers(2, '', "error: unrecognized subcommand 'metadata'\n");
      const { kind, message } = await problem(old);
      assert.equal(kind, 'old');
      assert.match(message, /update forge/i);
    });

    it('tells a newer and an older format apart', async () => {
      assert.equal((await problem(answers(0, '{"format":2}'))).kind, 'newerFormat');
      assert.equal((await problem(answers(0, '{"format":0}'))).kind, 'olderFormat');
    });

    it('gives what forge says about any other failure, and what was run', async () => {
      const failed = await problem(answers(1, '', 'error: the disk is gone\n'));
      assert.equal(failed.kind, 'failed');
      assert.equal(failed.message, 'error: the disk is gone');
      assert.match(failed.command ?? '', /metadata$/);
      const silent = await problem(answers(2, 'not JSON', ''));
      assert.equal(silent.kind, 'old');
      const crashed = await problem(answers(101, ''));
      assert.match(crashed.message, /101/);
    });
  });

  // What the store concludes from forge's answers holds for the real one.
  describe('with a real forge', () => {
    const OPTIONS = `
[option.text]
type = "string"
default = "x"

[option.n]
type = "int"
default = 1
`;

    /** A store with the manifest of this test, and the profile chosen. */
    async function store(profile?: string) {
      const saved = new Map<string, unknown>([
        ['forge.profiles', profile === undefined ? {} : { [manifest]: profile }],
      ]);
      const made = new ProjectStore({
        find: () => Promise.resolve([manifest]),
        exists: () => true,
        trusted: () => true,
        load: (file, chosen, option) => readMetadata(file, { profile: chosen, option }),
        memento: {
          get: <T>(key: string) => saved.get(key) as T | undefined,
          update: (key, value) => Promise.resolve(void saved.set(key, value)),
        },
        report: () => {},
      });
      await made.refresh();
      return made;
    }

    const values = (of: ProjectStore) =>
      of.lastGood?.options.map(({ name, value, source }) => [name, value, source]);

    beforeEach(() => fs.appendFileSync(manifest, OPTIONS));

    it('saves an option value, the empty one too', async () => {
      const s = await store();
      for (const value of ['a b"c=d', '']) {
        assert.equal(await s.setOption(manifest, { name: 'text', value }), undefined);
        assert.deepEqual(values(s)?.[0], ['text', value, 'cli']);
        await s.load(manifest);
        assert.deepEqual(values(s)?.[0], ['text', value, 'cache']);
      }
    });

    it('keeps everything when forge refuses a value', async () => {
      const s = await store();
      const before = s.state(manifest);
      const refusal = await s.setOption(manifest, { name: 'n', value: '99999999999999999999' });
      assert.match(refusal ?? '', /must be an integer/);
      assert.deepEqual(s.state(manifest), before);
      await s.load(manifest);
      assert.deepEqual(values(s)?.[1], ['n', '1', 'default']);
    });

    it('forgets a chosen profile that the manifest does not declare', async () => {
      const s = await store('gone');
      assert.equal(s.current?.profile, undefined);
      assert.equal(s.lastGood?.profile, 'debug');
      assert.deepEqual(s.current?.diagnostics, []);
    });

    it('keeps a chosen profile while the manifest is broken', async () => {
      fs.appendFileSync(manifest, '[nope]\n');
      const s = await store('release');
      assert.equal(s.current?.profile, 'release');
      assert.equal(s.current?.diagnostics[0].severity, 'error');
    });
  });
});
