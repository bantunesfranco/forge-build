// What a test run is: which arguments of `forge test` pick the tests asked
// for, and what forge's events and its end mean for them. It needs nothing of
// VS Code.
import * as path from 'node:path';
import { forgeArgs, pathArg, prepare, readProblems, type BuildHost } from './build';
import type { Problem } from './compilerOutput';
import { runForge, type RunForge, type StopToken } from './forge';
import type { TestTable } from './metadata';
import { TestEventParser, type TestEvent } from './testEvents';
import type { TestKind } from './testTree';
import { crlf } from './text';
import { Cancelled } from './visualStudio';

/** A library, test table or program, by the name forge has for it. */
export interface TestRef {
  kind: TestKind;
  name: string;
}

export interface TestRequest {
  /** Without it, every test. */
  include: readonly TestRef[] | undefined;
  exclude: readonly TestRef[];
  /** The programs that the tree had for this, which all get a result. */
  shown: readonly string[];
}

/** Where a run says what becomes of each test program, by its name. */
export interface TestReport {
  enqueued(name: string): void;
  started(name: string): void;
  passed(name: string, ms: number): void;
  failed(name: string, message: string, ms: number): void;
  /** It could not be run. */
  errored(name: string, message: string): void;
  /** With the line ends of a terminal; of one program, or of the run. */
  output(text: string, name?: string): void;
  /** Every problem of the build so far. */
  problems(all: readonly Problem[]): void;
  /** Says why something was not done, and shows what can be done about it. */
  explain(error: unknown): string;
}

/** The programs that are included and not excluded, in the manifest's order. */
export function selectedPrograms(
  tables: readonly TestTable[],
  include: readonly TestRef[] | undefined,
  exclude: readonly TestRef[],
): string[] {
  return tables.flatMap((table) =>
    table.programs
      .map(({ name }) => name)
      .filter((program) => {
        const names = ({ kind, name }: TestRef) =>
          name === (kind === 'lib' ? table.lib : kind === 'table' ? table.table : program);
        return (include?.some(names) ?? true) && !exclude.some(names);
      }),
  );
}

/** A word of `forge test`, and the programs it picks. */
interface Word {
  word: string;
  runs: readonly string[];
}

/**
 * The words there are for the project, as src/test_select.rs reads them: the
 * name of a table, label or library, else a program's full name; and paths,
 * each of which picks every program built from that file. `-l` adds nothing
 * worth its while to these: what it alone could tell apart takes names that
 * shadow each other over shared files.
 */
function vocabulary(tables: readonly TestTable[], root: string) {
  const named = new Map<string, Set<string>>();
  const built = new Map<string, Set<string>>();
  const note = (map: Map<string, Set<string>>, key: string, name: string) =>
    map.get(key)?.add(name) ?? map.set(key, new Set([name]));
  for (const { table, lib, labels, sources = [], programs } of tables) {
    for (const { name, file } of programs) {
      for (const word of [table, lib, ...labels]) {
        if (word !== null) {
          note(named, word, name);
        }
      }
      for (const one of [file, ...sources]) {
        note(built, path.normalize(one), name);
      }
    }
  }
  const programs = tables.flatMap((table) => table.programs);
  const names = new Set(programs.map(({ name }) => name));

  const words = new Map<string, Word>();
  const say = (word: string, runs: Iterable<string>) => {
    const said = words.get(word) ?? { word, runs: [...runs] };
    words.set(word, said);
    return said;
  };
  /**
   * Forge reserves `:` in what is not a path. A label can be anything, also what
   * reads as an option or a path.
   */
  const byName = (word: string | null): Word[] =>
    word === null || word.includes(':') || /^(-|\.{0,2}[\\/])/.test(word)
      ? []
      : [say(word, named.get(word) ?? (names.has(word) ? [word] : []))];
  const byFile = (file: string) =>
    say(pathArg(root, file), built.get(path.normalize(file)) ?? []);
  return {
    /** Libraries and tables, which say the most. */
    whole: new Set([
      ...tables.flatMap(({ lib }) => byName(lib)),
      ...tables.flatMap(({ table }) => byName(table)),
    ]),
    single: new Set([
      ...programs.flatMap(({ name }) => byName(name)),
      ...programs.map(({ file }) => byFile(file)),
      ...tables.flatMap(({ sources = [] }) => sources.map(byFile)),
      ...tables.flatMap(({ labels }) => labels.flatMap(byName)),
    ]),
  };
}

/** Windows allows a command line of 32767 characters, forge's path included. */
const WORDS_LIMIT = 30_000;

const tooLong = (words: readonly string[]) =>
  words.reduce((length, word) => length + word.length + 3, 0) > WORDS_LIMIT;

/**
 * The words and `--skip`s that have forge run the programs `wanted`, and no
 * others; none for every program. `root` is the project's. Where no words say
 * just that, or only on too long a command line, more runs.
 */
export function testWords(
  tables: readonly TestTable[],
  root: string,
  wanted: readonly string[],
): string[] {
  const asked = new Set(wanted);
  const programs = tables.flatMap((table) => table.programs).map(({ name }) => name);
  if (programs.every((name) => asked.has(name))) {
    return [];
  }
  const { whole, single } = vocabulary(tables, root);
  // What `--skip` can take out again: what words without an asked program pick.
  const skips = [...new Set([...whole, ...single])]
    .filter(({ runs }) => !runs.some((name) => asked.has(name)))
    .sort((a, b) => b.runs.length - a.runs.length);
  const removable = new Set(skips.flatMap(({ runs }) => runs));

  const cover = new Set<Word>();
  const covered = new Set<string>();
  const take = (word: Word) => {
    cover.add(word);
    word.runs.forEach((name) => covered.add(name));
  };
  // First what picks asked programs only.
  for (const word of [...whole, ...single]) {
    const { runs } = word;
    if (runs.every((name) => asked.has(name)) && runs.some((name) => !covered.has(name))) {
      take(word);
    }
  }
  // For what is left, the word that brings the least along: before all, the
  // least that cannot be skipped.
  const best = new Map<string, { word: Word; cost: number }>();
  for (const word of [...single, ...whole]) {
    const cost = word.runs.reduce(
      (sum, name) =>
        sum + (asked.has(name) ? 0 : removable.has(name) ? 1 : programs.length),
      0,
    );
    for (const name of word.runs) {
      if (cost < (best.get(name)?.cost ?? Infinity)) {
        best.set(name, { word, cost });
      }
    }
  }
  for (const name of programs) {
    const found = best.get(name);
    if (asked.has(name) && !covered.has(name) && found) {
      take(found.word);
    }
  }

  /** `words`, and what takes out of their programs all that can be. */
  const without = (words: readonly string[], runs: Iterable<string>) => {
    const left = new Set([...runs].filter((name) => removable.has(name)));
    const said = [...words];
    for (const skip of skips) {
      if (skip.runs.some((name) => left.has(name))) {
        said.push('--skip', skip.word);
        skip.runs.forEach((name) => left.delete(name));
      }
    }
    return said;
  };
  const exact = without(
    [...cover].map(({ word }) => word),
    covered,
  );
  if (!tooLong(exact)) {
    return exact;
  }
  // Shorter: the tables of what is asked for, or everything, less what can be
  // skipped. More than asked for is better than less.
  const theirs = tables
    .filter((table) => table.programs.some(({ name }) => asked.has(name)))
    .map(({ table }) => table);
  const inTheirs = [...whole]
    .filter(({ word }) => theirs.includes(word))
    .flatMap(({ runs }) => runs);
  const shorter = [without(theirs, inTheirs), without([], programs), theirs];
  return shorter.find((words) => !tooLong(words)) ?? [];
}

/** How much of the end of forge's stderr says why a test has no result. */
const TAIL_LINES = 15;

function whyNoResult(code: number, problems: readonly Problem[], stderr: string): string {
  const head = problems.some(({ severity }) => severity === 'error')
    ? "The build failed: the compiler's errors are in the Problems panel."
    : code === 0
      ? 'forge did not run this test.'
      : `forge test ended with code ${code} before this test had a result.`;
  const tail = stderr.replace(/\r/g, '').trimEnd().split('\n').slice(-TAIL_LINES).join('\n');
  return tail ? `${head}\n\n${tail}` : head;
}

/**
 * Runs the tests asked for of the project with one `forge test`, and reports
 * each. It ends without a result for them only if `token` stopped it; every
 * other way for one to have none is said.
 */
export async function testProject(
  host: BuildHost,
  manifest: string,
  { include, exclude, shown }: TestRequest,
  report: TestReport,
  token: StopToken,
  run: RunForge = runForge,
): Promise<void> {
  /** Asked for, and without a result. */
  const open = new Set<string>();
  /** What this run is for; forge may run more. */
  let asked = new Set<string>();
  const ask = (names: readonly string[]) => {
    for (const name of names) {
      if (!open.has(name)) {
        open.add(name);
        report.enqueued(name);
      }
    }
  };
  const giveUp = (why: string) => {
    open.forEach((name) => report.errored(name, why));
    open.clear();
  };

  function take(event: TestEvent): void {
    if (event.event === 'text') {
      report.output(`${event.text}\r\n`);
      return;
    }
    if (event.event === 'started') {
      if (asked.has(event.name)) {
        report.started(event.name);
      }
      return;
    }
    const { name, result, reason, durationMs, output } = event;
    // Where no words say exactly what is asked for.
    if (!asked.has(name)) {
      report.output(`${name} ran too, not asked for: ${result}\r\n`);
      return;
    }
    if (output) {
      report.output(crlf(output.endsWith('\n') ? output : `${output}\n`), name);
    }
    open.delete(name);
    if (result === 'passed') {
      report.passed(name, durationMs);
      return;
    }
    const message = [reason, output.replace(/\r\n/g, '\n').trimEnd()]
      .filter(Boolean)
      .join('\n\n');
    if (result === 'failed') {
      report.failed(name, message, durationMs);
    } else {
      report.errored(name, `forge reported the unknown result "${result}"\n\n${message}`);
    }
  }

  ask(shown);
  try {
    const ready = await prepare(host, manifest, token);
    if (!ready) {
      return;
    }
    // The files are saved now, so the project may not be the one of `shown`.
    const tables = ready.state.lastGood?.tests ?? [];
    const here = new Set(selectedPrograms(tables, undefined, []));
    for (const name of [...open]) {
      if (!here.has(name)) {
        open.delete(name);
        report.errored(name, 'The project has no test of this name any more.');
      }
    }
    const wanted = selectedPrograms(tables, include, exclude);
    // Without words forge would run everything.
    if (wanted.length === 0) {
      return;
    }
    ask(wanted);
    asked = new Set(wanted);

    const root = ready.state.root ?? path.dirname(manifest);
    const args = forgeArgs(
      ready.state,
      'test',
      '--message-format',
      'json',
      '--interrupt-on-stdin-close',
      ...testWords(tables, root, wanted),
    );
    let found: readonly Problem[] = [];
    const problems = readProblems(root, (all) => {
      found = all;
      report.problems(all);
    });
    const events = new TestEventParser();
    let stderr = '';
    const { code } = await run(args, {
      cwd: path.dirname(manifest),
      env: ready.env,
      token,
      onStdoutBytes: (chunk) => events.push(chunk).forEach(take),
      onStderr: (text) => {
        stderr = (stderr + text).slice(-4000);
        report.output(crlf(text));
      },
      onStderrBytes: problems.push,
    });
    events.end().forEach(take);
    problems.end();
    if (!token.isCancellationRequested) {
      giveUp(whyNoResult(code, found, stderr));
    }
  } catch (error) {
    if (token.isCancellationRequested) {
      return;
    }
    // A question that was closed is a stop, not a failure.
    if (error instanceof Cancelled) {
      report.output(`Not run: ${report.explain(error)}.\r\n`);
    } else {
      giveUp(report.explain(error));
    }
  }
}
