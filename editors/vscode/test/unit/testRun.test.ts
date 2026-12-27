import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import type { BuildHost } from '../../src/build';
import {
  ForgeStartError,
  runForge,
  type RunForge,
  type RunOptions,
} from '../../src/forge';
import { readMetadata, type TestTable } from '../../src/metadata';
import { Stopper } from '../../src/operations';
import type { ProjectState } from '../../src/projects';
import {
  selectedPrograms,
  testProject,
  testWords,
  type TestRef,
  type TestReport,
  type TestRequest,
} from '../../src/testRun';
import { Cancelled, VisualStudioError } from '../../src/visualStudio';
import {
  deferred,
  project,
  realHost,
  remove,
  skipWithoutCompiler,
  tempDir,
} from './support';

const ROOT = path.resolve('/work/app');
const MANIFEST = path.join(ROOT, 'project.toml');

const source = (stem: string) => path.join(ROOT, 'tests', `${stem}.c`);

/**
 * A table of the programs made of these files, each also of `shared`; without
 * `programs`, of one.
 */
function table(
  name: string,
  files: string[] | null,
  labels: string[] = [],
  shared: string[] = [],
): TestTable {
  const only = name.replace('/', '_');
  return {
    table: name,
    lib: name.includes('/') ? name.split('/')[0] : null,
    labels,
    line: null,
    sources: (files === null ? [only, ...shared] : shared).map(source),
    programs:
      files === null
        ? [{ name, file: source(only) }]
        : files.map((stem) => ({ name: `${name}/${stem}`, file: source(stem) })),
  };
}

/** `engine` has two tables, `gui` a program that is named as one of `engine`'s. */
const TABLES = [
  table('engine/unit', ['trim', 'trim_more']),
  table('engine/unit_slow', null),
  table('gui/unit', ['trim']),
  table('api', null, ['web']),
];
const ALL = [
  'engine/unit/trim',
  'engine/unit/trim_more',
  'engine/unit_slow',
  'gui/unit/trim',
  'api',
];

const lib = (name: string): TestRef => ({ kind: 'lib', name });
const tableRef = (name: string): TestRef => ({ kind: 'table', name });
const program = (name: string): TestRef => ({ kind: 'program', name });

/** The words for what is included and excluded. */
const words = (include: TestRef[] | undefined, exclude: TestRef[] = [], tables = TABLES) =>
  testWords(tables, ROOT, selectedPrograms(tables, include, exclude));

describe('selecting tests', () => {
  it('takes what is included, or everything, without what is excluded', () => {
    assert.deepEqual(selectedPrograms(TABLES, undefined, []), ALL);
    assert.deepEqual(selectedPrograms(TABLES, [], []), []);
    assert.deepEqual(
      selectedPrograms(TABLES, [program('api'), lib('engine'), tableRef('engine/unit')], []),
      ['engine/unit/trim', 'engine/unit/trim_more', 'engine/unit_slow', 'api'],
    );
    assert.deepEqual(
      selectedPrograms(TABLES, undefined, [lib('engine'), program('gui/unit/trim')]),
      ['api'],
    );
    // A table without `programs` is its program.
    assert.deepEqual(selectedPrograms(TABLES, [program('engine/unit_slow')], []), [
      'engine/unit_slow',
    ]);
    assert.deepEqual(selectedPrograms(TABLES, [program('engine/unit/trim')], []), [
      'engine/unit/trim',
    ]);
  });

  it('names whole libraries and tables, else programs, and nothing for everything', () => {
    assert.deepEqual(words([lib('engine')]), ['engine']);
    assert.deepEqual(words([tableRef('engine/unit')]), ['engine/unit']);
    // Exact names: forge takes neither for the start of another.
    assert.deepEqual(words([program('engine/unit/trim')]), ['engine/unit/trim']);
    assert.deepEqual(words([program('gui/unit/trim'), program('api')]), ['gui', 'api']);
    assert.deepEqual(words(undefined, [program('engine/unit/trim')]), [
      'gui',
      'engine/unit_slow',
      'api',
      'engine/unit/trim_more',
    ]);
    assert.deepEqual(words(undefined), []);
    assert.deepEqual(words([lib('engine'), lib('gui'), program('api')]), []);
  });

  it('takes a path where forge would read a name as something else', () => {
    const tables = [
      ...TABLES,
      // Labels that are the name of a program and of a table.
      table('odd', null, ['engine/unit/trim', 'api']),
      // Forge reserves `:`.
      table('files', ['a:b', 'c']),
    ];
    const file = (name: string) => `.${path.sep}${path.join('tests', name)}`;
    // A file of the same name is also `gui`'s program.
    assert.deepEqual(words([program('engine/unit/trim')], [], tables), [
      file('trim.c'),
      '--skip',
      'gui',
    ]);
    assert.deepEqual(words([program('api')], [], tables), [file('api.c')]);
    assert.deepEqual(words([program('files/a:b')], [], tables), [file('a:b.c')]);
    // The label is right where all that it picks is asked for.
    assert.deepEqual(words([program('api'), program('odd')], [], tables), ['api']);
  });

  it('says no label that forge would read as a path or an option', () => {
    // Of one source, and each named as a label of the other: only the odd label
    // would tell them apart, if forge read it as one.
    for (const label of ['./missing.c', '../missing.c', '/missing.c', '--list', '-l', 'fine']) {
      const [one, two] = [table('one', null, ['two', label]), table('two', null, ['one'])];
      one.programs[0].file = two.programs[0].file = source('shared');
      one.sources = two.sources = [source('shared')];
      const said = words([program('one')], [], [one, two]);
      assert.deepEqual(said, [label === 'fine' ? 'fine' : 'one'], label);
    }
  });

  it('goes outside the project for a path where the source is', () => {
    const outside = table('api', null);
    const tables = [outside, table('odd', null, ['api'])];
    const word = (file: string) => {
      outside.programs[0].file = file;
      return words([program('api')], [], tables);
    };
    assert.deepEqual(word(path.resolve(ROOT, '..', 'shared', 'api.c')), [
      `.${path.sep}${path.join('..', 'shared', 'api.c')}`,
    ]);
    // Nothing is relative to another drive.
    if (process.platform === 'win32') {
      assert.deepEqual(word('Q:\\shared\\api.c'), ['Q:\\shared\\api.c']);
    }
  });

  it('skips what comes along with a word', () => {
    // Two tables of one source, and a label that is the name of the first.
    const [one, two] = [table('one', null), table('two', null, ['one'])];
    one.programs[0].file = two.programs[0].file = source('shared');
    one.sources = two.sources = [source('shared')];
    assert.deepEqual(words([program('one')], [], [one, two]), ['one', '--skip', 'two']);
  });

  it('knows that a path also picks what shares the file', () => {
    // `u` is built from `x.c` too, and `t/x` is also a label.
    const tables = [
      table('t', ['x', 'y']),
      table('u', null, [], ['x']),
      table('odd', null, ['t/x']),
    ];
    assert.deepEqual(words([program('t/x')], [], tables), [
      `.${path.sep}${path.join('tests', 'x.c')}`,
      '--skip',
      'u',
    ]);
  });

  it('runs what no word or skip can tell apart from what is asked for', () => {
    const tables = [table('one', null, ['two']), table('two', null, ['one'])];
    for (const one of tables) {
      one.programs[0].file = source('shared');
      one.sources = [source('shared')];
    }
    assert.deepEqual(words([program('one')], [], tables), ['one']);
  });

  const many = (count: number) =>
    table(
      'many',
      Array.from({ length: count }, (_, i) => `program_${i}`),
    );
  const long = Array.from({ length: 3000 }, (_, i) =>
    table(`table_number_${i}`, [`a_${i}`, `b_${i}`]),
  );

  it('says by what to skip what is too long to name', () => {
    // All but one of them, one by one, is too long for Windows.
    const tables = [many(3000), table('api', null), table('other', null)];
    assert.deepEqual(words(undefined, [program('many/program_0'), program('other')], tables), [
      'many',
      'api',
      '--skip',
      'many/program_0',
    ]);
    assert.deepEqual(words(undefined, [program('table_number_0/a_0')], long), [
      '--skip',
      'table_number_0/a_0',
    ]);
  });

  it('asks for more rather than for a command line that is too long', () => {
    // Every other program: neither those nor the others can be listed.
    const every = (tables: TestTable[]) =>
      tables
        .flatMap((one) => one.programs)
        .filter((_, i) => i % 2 === 1)
        .map(({ name }) => program(name));
    const tables = [many(6000), table('api', null)];
    assert.deepEqual(words(undefined, every(tables), tables), ['many', 'api']);
    assert.deepEqual(words(undefined, every(long), long), []);
  });
});

const state = (more: Partial<ProjectState> = {}): ProjectState => ({
  manifest: MANIFEST,
  profile: undefined,
  target: undefined,
  root: ROOT,
  lastGood: project('app', { tests: TABLES }),
  diagnostics: [],
  problem: undefined,
  ...more,
});

function host(more: Partial<BuildHost> = {}, answers: Partial<ProjectState> = {}): BuildHost {
  return {
    trusted: () => true,
    save: () => Promise.resolve(true),
    read: () => Promise.resolve(state(answers)),
    environment: () => Promise.resolve(undefined),
    ...more,
  };
}

/** A forge that prints these, stderr first, and ends with `code`. */
function forge(code: number, stdout: (object | string)[] = [], stderr: string[] = []) {
  const runs: { args: string[]; opts: RunOptions }[] = [];
  const run: RunForge = (args, opts) => {
    runs.push({ args, opts });
    for (const text of stderr) {
      opts.onStderrBytes?.(Buffer.from(text));
      opts.onStderr?.(text);
    }
    for (const line of stdout) {
      const text = typeof line === 'string' ? line : `${JSON.stringify(line)}\n`;
      opts.onStdoutBytes?.(Buffer.from(text));
    }
    return Promise.resolve({ code, command: 'forge' });
  };
  return { run, runs };
}

const started = (name: string) => ({ event: 'started', name });
const passed = (name: string, output = '') => ({
  event: 'finished',
  name,
  result: 'passed',
  reason: null,
  duration_ms: 7,
  output,
});
const failed = (name: string, reason: string, output = '') => ({
  ...passed(name, output),
  result: 'failed',
  reason,
});

function recorder(more: Partial<TestReport> = {}) {
  /** What happened to tests, in order. */
  const states: string[] = [];
  /** The message of each failed or errored test. */
  const messages: Record<string, string> = {};
  const output: [string | undefined, string][] = [];
  const problems: string[][] = [];
  const report: TestReport = {
    enqueued: (name) => states.push(`enqueued ${name}`),
    started: (name) => states.push(`started ${name}`),
    passed: (name, ms) => states.push(`passed ${name} ${ms}`),
    failed: (name, message, ms) => {
      states.push(`failed ${name} ${ms}`);
      messages[name] = message;
    },
    errored: (name, message) => {
      states.push(`errored ${name}`);
      messages[name] = message;
    },
    output: (text, name) => output.push([name, text]),
    problems: (all) => problems.push(all.map(({ message }) => message)),
    explain: (error) => (error instanceof Error ? error.message : String(error)),
    ...more,
  };
  /** The states without `enqueued`. */
  const results = () => states.filter((one) => !one.startsWith('enqueued '));
  return { report, states, results, messages, output, problems };
}

/** Asks for these; `shown` is what the tree had for them. */
const request = (include?: TestRef[], exclude: TestRef[] = []): TestRequest => ({
  include,
  exclude,
  shown: selectedPrograms(TABLES, include, exclude),
});

const TRIM = 'engine/unit/trim';
const MORE = 'engine/unit/trim_more';
const UNIT = () => request([tableRef('engine/unit')]);

describe('a test run', () => {
  const token = new Stopper();

  async function run(
    what: TestRequest,
    made: { run: RunForge },
    hosts: BuildHost = host(),
    stop = token,
    more: Partial<TestReport> = {},
  ) {
    const seen = recorder(more);
    await testProject(hosts, MANIFEST, what, seen.report, stop, made.run);
    return seen;
  }

  it('runs one forge test, with the profile, the environment and the token', async () => {
    const env = { INCLUDE: 'there' };
    const made = forge(0, [passed(TRIM), passed(MORE)]);
    const hosts = host({ environment: () => Promise.resolve(env) }, { profile: 'release' });
    const seen = await run(UNIT(), made, hosts);
    const flags = ['--message-format', 'json', '--interrupt-on-stdin-close'];
    assert.deepEqual(made.runs[0].args, [
      '-m',
      MANIFEST,
      '-p',
      'release',
      'test',
      ...flags,
      'engine/unit',
    ]);
    const { opts } = made.runs[0];
    assert.deepEqual([opts.cwd, opts.env, opts.token], [ROOT, env, token]);
    assert.equal(opts.killOnStop, undefined);
    assert.equal(made.runs.length, 1);
    assert.deepEqual(seen.states, [
      `enqueued ${TRIM}`,
      `enqueued ${MORE}`,
      `passed ${TRIM} 7`,
      `passed ${MORE} 7`,
    ]);

    const everything = forge(0, ALL.map((name) => passed(name)));
    await run(request(), everything);
    assert.deepEqual(everything.runs[0].args, ['-m', MANIFEST, 'test', ...flags]);
  });

  it('gives each result, with its reason and output', async () => {
    const made = forge(
      1,
      [
        started(TRIM),
        failed(TRIM, 'exit 1', 'no\r\nmore\nend'),
        started(MORE),
        failed(MORE, 'timed out after 30s'),
        started('engine/unit_slow'),
        passed('engine/unit_slow', 'fine\n'),
        'warning: not an event\n',
        { event: 'summary', passed: 1, failed: 2, not_run: 0 },
      ],
      ['Compiling a.c\nLinking a\n'],
    );
    const seen = await run(request([lib('engine')]), made);
    assert.deepEqual(seen.results(), [
      `started ${TRIM}`,
      `failed ${TRIM} 7`,
      `started ${MORE}`,
      `failed ${MORE} 7`,
      'started engine/unit_slow',
      'passed engine/unit_slow 7',
    ]);
    assert.equal(seen.messages[TRIM], 'exit 1\n\nno\nmore\nend');
    assert.equal(seen.messages[MORE], 'timed out after 30s');
    // All with the line ends of a terminal, a program's with its test.
    assert.deepEqual(seen.output, [
      [undefined, 'Compiling a.c\r\nLinking a\r\n'],
      [TRIM, 'no\r\nmore\r\nend\r\n'],
      ['engine/unit_slow', 'fine\r\n'],
      [undefined, 'warning: not an event\r\n'],
    ]);
  });

  it('errors a result that it does not know', async () => {
    const made = forge(0, [{ ...passed(TRIM, 'x'), result: 'skipped' }]);
    const seen = await run(request([program(TRIM)]), made);
    assert.deepEqual(seen.results(), [`errored ${TRIM}`]);
    assert.match(seen.messages[TRIM], /unknown result "skipped"/);
  });

  it('only says of a test that was not asked for that it ran too', async () => {
    const made = forge(1, [started('api'), failed('api', 'exit 1'), passed(TRIM)]);
    const seen = await run(request([program(TRIM)]), made);
    assert.deepEqual(seen.results(), [`passed ${TRIM} 7`]);
    assert.deepEqual(seen.output, [[undefined, 'api ran too, not asked for: failed\r\n']]);
  });

  it('errors the asked tests of a failed build, and gives its errors', async () => {
    const made = forge(
      1,
      [],
      ['Compiling a.c\r\n', 'tests/trim.c:3:5: error: no\n', 'error: 1 task(s) failed\n'],
    );
    const seen = await run(UNIT(), made);
    assert.deepEqual(seen.results(), [`errored ${TRIM}`, `errored ${MORE}`]);
    assert.match(seen.messages[TRIM], /^The build failed.*Problems panel/);
    assert.match(seen.messages[TRIM], /error: 1 task\(s\) failed$/);
    assert.ok(!seen.messages[TRIM].includes('\r'));
    assert.deepEqual(seen.problems, [[], ['no'], ['no']]);
  });

  it('errors what forge leaves without a result, with why', async () => {
    const made = forge(101, [started(TRIM), passed(TRIM), started(MORE)], ['panicked\n']);
    const seen = await run(UNIT(), made);
    assert.deepEqual(seen.results().slice(3), [`errored ${MORE}`]);
    assert.match(seen.messages[MORE], /forge test ended with code 101[^]*panicked/);
    const silent = await run(UNIT(), forge(0, [passed(TRIM)]));
    assert.match(silent.messages[MORE], /did not run this test/);
  });

  it('leaves the rest of a stopped run without a result', async () => {
    const stop = new Stopper();
    const { run: print } = forge(130, [started(TRIM), passed(TRIM), started(MORE)]);
    const made: RunForge = (args, opts) => {
      const done = print(args, opts);
      stop.cancel();
      return done;
    };
    const seen = await run(UNIT(), { run: made }, host(), stop);
    assert.deepEqual(seen.results(), [`started ${TRIM}`, `passed ${TRIM} 7`, `started ${MORE}`]);
  });

  it('does not start forge once stopped while it saves or loads', async () => {
    const never = deferred<never>().promise;
    for (const slow of [{ save: () => never }, { environment: () => never }]) {
      const stop = new Stopper();
      const made = forge(0);
      const seen = recorder();
      const done = testProject(host(slow), MANIFEST, UNIT(), seen.report, stop, made.run);
      stop.cancel();
      await done;
      assert.deepEqual(made.runs, []);
      assert.deepEqual(seen.states, [`enqueued ${TRIM}`, `enqueued ${MORE}`]);
    }
  });

  it('errors the asked tests when forge is not started, with why', async () => {
    const studio = host({
      environment: () => Promise.reject(new VisualStudioError('no Visual Studio')),
    });
    const missing: RunForge = () => Promise.reject(new ForgeStartError('no forge', true));
    for (const [hosts, made, why] of [
      [studio, forge(0).run, 'no Visual Studio'],
      [host(), missing, 'no forge'],
      [host({ save: () => Promise.resolve(false) }), forge(0).run, 'could be saved'],
    ] as const) {
      const seen = await run(UNIT(), { run: made }, hosts);
      assert.deepEqual(seen.results(), [`errored ${TRIM}`, `errored ${MORE}`]);
      assert.match(seen.messages[TRIM], new RegExp(why));
    }
  });

  it('gives no result when the question for Visual Studio is closed', async () => {
    const closed = host({
      environment: () => Promise.reject(new Cancelled()),
    });
    const seen = await run(UNIT(), forge(0), closed);
    assert.deepEqual(seen.results(), []);
    assert.deepEqual(seen.output, [[undefined, 'Not run: no Visual Studio was chosen.\r\n']]);
  });

  it('follows the project as it is once saved', async () => {
    // Asked for when the table had two programs; it has one, and a new one.
    const now = project('app', { tests: [table('engine/unit', ['trim', 'new'])] });
    const made = forge(0, [passed(TRIM), passed('engine/unit/new')]);
    const seen = await run(UNIT(), made, host({}, { lastGood: now }));
    // All of it.
    assert.deepEqual(made.runs[0].args.slice(6), []);
    assert.deepEqual(seen.states, [
      `enqueued ${TRIM}`,
      `enqueued ${MORE}`,
      `errored ${MORE}`,
      'enqueued engine/unit/new',
      `passed ${TRIM} 7`,
      'passed engine/unit/new 7',
    ]);
    assert.match(seen.messages[MORE], /no test of this name/);

    const gone = forge(0);
    const none = await run(request([program('api')]), gone, host({}, { lastGood: now }));
    assert.deepEqual(none.results(), ['errored api']);
    assert.deepEqual(gone.runs, []);
  });

  describe('with forge', function () {
    this.timeout(180_000);
    let dir: string;

    beforeEach(() => {
      dir = tempDir();
    });
    afterEach(() => remove(dir));

    function write(file: string, text: string): string {
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, text);
      return file;
    }

    /** Has forge list what `testWords` says, for every set of these programs. */
    async function picksExactly(
      manifest: string,
      cwd: string,
      root: string,
      tables: readonly TestTable[],
      names: readonly string[],
    ): Promise<void> {
      /** What forge would run for these words. */
      async function list(args: string[]): Promise<string[]> {
        let stdout = '';
        let stderr = '';
        const { code } = await runForge(['-m', manifest, 'test', '--list', ...args], {
          cwd,
          onStdout: (text) => (stdout += text),
          onStderr: (text) => (stderr += text),
        });
        assert.equal(code, 0, `${args.join(' ')}: ${stderr}`);
        return stdout
          .trim()
          .split('\n')
          .map((line) => line.split('  table=')[0]);
      }

      const sets = Array.from({ length: 2 ** names.length - 1 }, (_, i) =>
        names.filter((_, bit) => ((i + 1) >> bit) & 1),
      );
      for (let from = 0; from < sets.length; from += 32) {
        await Promise.all(
          sets.slice(from, from + 32).map(async (wanted) => {
            const picked = await list(testWords(tables, root, wanted));
            assert.deepEqual(picked.sort(), [...wanted].sort(), wanted.join(' '));
          }),
        );
      }
    }

    it('names what forge picks, for every set of tests', async () => {
      const root = path.join(dir, 'app');
      const manifest = write(
        path.join(root, 'project.toml'),
        `[workspace]\nname = "app"\nversion = "0.1.0"\nc = "17"\n
[lib.a]\nsources = ["a.c"]
[lib.a.test.unit]\nprograms = ["a_unit/*.c"]
[lib.a.test.unit_slow]\nsources = ["a_slow.c"]
[lib.b]\nsources = ["b.c"]
[lib.b.test.unit]\nprograms = ["b_unit/*.c"]
[test.api]\nsources = ["api.c"]\nlabels = ["web"]
[test.two]\nprograms = ["two/*.c"]
[test.odd]\nsources = ["odd.c"]\nlabels = ["two/x", "api", "out"]
[test.out]\nroot = "../shared"\nsources = ["out.c"]\n`,
      );
      // Forge reserves `:`, which Windows has no file names with.
      const colon = process.platform === 'win32' ? [] : ['two/z:1.c'];
      for (const file of [
        ...['a.c', 'a_slow.c', 'b.c', 'api.c', 'odd.c', '../shared/out.c'],
        ...['a_unit/trim.c', 'a_unit/trim_more.c', 'b_unit/trim.c', 'two/x.c', 'two/y.c'],
        ...colon,
      ]) {
        write(path.join(root, file), 'int f(void) { return 0; }\n');
      }
      const result = await readMetadata(manifest);
      assert.ok('metadata' in result && result.metadata.project, JSON.stringify(result));
      const { tests } = result.metadata.project;
      const names = selectedPrograms(tests, undefined, []);
      assert.equal(names.length, 9 + colon.length);

      await picksExactly(manifest, root, result.metadata.root, tests, names);
    });

    it('names what forge picks where programs share files', async () => {
      const root = path.join(dir, 'app');
      const manifest = write(
        path.join(root, 'project.toml'),
        `[workspace]\nname = "app"\nversion = "0.1.0"\nc = "17"\n
[test.two]\nprograms = ["two/*.c"]\nsources = ["common.c"]
[test.whole]\nsources = ["two/x.c"]
[test.one]\nsources = ["shared.c"]
[test.other]\nsources = ["shared.c"]\nlabels = ["one"]
[test.odd]\nsources = ["odd.c"]\nlabels = ["two/x"]\n`,
      );
      // Forge reserves `:`, which Windows has no file names with.
      const colon = process.platform === 'win32' ? [] : ['two/z:1.c'];
      for (const file of ['common.c', 'shared.c', 'odd.c', 'two/x.c', 'two/y.c', ...colon]) {
        write(path.join(root, file), 'int f(void) { return 0; }\n');
      }
      const result = await readMetadata(manifest);
      assert.ok('metadata' in result && result.metadata.project, JSON.stringify(result));
      const { tests } = result.metadata.project;
      const names = selectedPrograms(tests, undefined, []);
      assert.equal(names.length, 6 + colon.length);

      await picksExactly(manifest, root, result.metadata.root, tests, names);
    });

    /** Prints what could be taken for events, and is not all UTF-8. */
    const NOISY = `#include <stdio.h>
int main(void) {
  printf("one\\ntwo\\n{\\"event\\":\\"finished\\",\\"name\\":\\"fails\\"}\\n");
  printf("bad \\xff byte, \\xe2\\x80\\xa8 separator\\n");
  fflush(stdout);
  fprintf(stderr, "to stderr\\n");
  return 0;
}
`;
    const FOREVER = `#ifdef _WIN32
#include <windows.h>
#define nap() Sleep(1000)
#else
#include <unistd.h>
#define nap() sleep(1)
#endif
int main(void) {
  for (;;) nap();
}
`;

    /** A test project; `skip`s the test without a compiler. */
    async function tests(test: Mocha.Context) {
      const manifest = write(
        path.join(dir, 'my tests (here)', 'project.toml'),
        `[workspace]\nname = "t"\nversion = "0.1.0"\nc = "17"\n
[test.noisy]\nsources = ["noisy.c"]
[test.fails]\nsources = ["fails.c"]
[test.slow]\nsources = ["forever.c"]\ntimeout = "1s"
[test.forever]\nsources = ["endless.c"]\n`,
      );
      const root = path.dirname(manifest);
      write(path.join(root, 'noisy.c'), NOISY);
      write(path.join(root, 'fails.c'), 'int main(void) { return 3; }\n');
      write(path.join(root, 'forever.c'), FOREVER);
      write(path.join(root, 'endless.c'), FOREVER);
      const made = realHost();
      await skipWithoutCompiler(test, made, manifest);
      const state = await made.read(manifest);
      const ask = (names: string[]): TestRequest => ({
        include: names.map(program),
        exclude: [],
        shown: names,
      });
      return { manifest, root, made, state, ask };
    }

    it('passes, fails and times out, whatever a program prints', async function () {
      const { manifest, made, ask } = await tests(this);
      const seen = recorder();
      const what = ask(['noisy', 'fails', 'slow']);
      await testProject(made, manifest, what, seen.report, new Stopper());
      const results = seen.results().filter((one) => !one.startsWith('started '));
      assert.deepEqual(
        results.map((one) => one.replace(/ \d+$/, '')).sort(),
        ['failed fails', 'failed slow', 'passed noisy'],
      );
      assert.equal(seen.messages.fails, 'exit 3');
      assert.equal(seen.messages.slow, 'timed out after 1s');
      const [noisy, ...more] = seen.output.filter(([name]) => name === 'noisy');
      assert.deepEqual(more, []);
      assert.equal(
        noisy[1],
        'one\r\ntwo\r\n{"event":"finished","name":"fails"}\r\n' +
          'bad \uFFFD byte, \u2028 separator\r\nto stderr\r\n',
      );
    });

    it('errors the tests of a source that does not compile', async function () {
      const { manifest, root, made, ask } = await tests(this);
      write(path.join(root, 'fails.c'), 'int main(void) {\n  return missing;\n}\n');
      const seen = recorder();
      await testProject(made, manifest, ask(['fails']), seen.report, new Stopper());
      assert.deepEqual(seen.results(), ['errored fails']);
      assert.match(seen.messages.fails, /^The build failed/);
      assert.match(seen.problems.at(-1)?.join() ?? '', /missing/);
    });

    it('stops a program that is running, which then has no result', async function () {
      const { manifest, made, ask } = await tests(this);
      const stop = new Stopper();
      const seen = recorder();
      const started = seen.report.started.bind(seen.report);
      seen.report.started = (name) => {
        started(name);
        stop.cancel();
      };
      await testProject(made, manifest, ask(['forever']), seen.report, stop);
      assert.deepEqual(seen.results(), ['started forever']);
    });
  });
});
