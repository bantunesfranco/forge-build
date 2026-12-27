// What a test run is: which arguments of `forge test` pick the tests asked
// for, and what forge's events and its end mean for them. It needs nothing of
// VS Code.
import * as path from 'node:path';
import { forgeArgs, prepare, readProblems, type BuildHost } from './build';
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

/**
 * The programs that `forge test WORD` runs, as src/test_select.rs has it: a
 * word is a table, label or library, else a program's full name.
 */
function picks(tables: readonly TestTable[], word: string): string[] {
  const named = tables.filter(
    ({ table, lib, labels }) => table === word || lib === word || labels.includes(word),
  );
  const programs = (from: readonly TestTable[]) =>
    from.flatMap((table) => table.programs.map(({ name }) => name));
  return named.length > 0 ? programs(named) : programs(tables).filter((one) => one === word);
}

/** A path as a word of `forge test`, which takes it for one by its start. */
function pathWord(root: string, file: string): string {
  const relative = path.relative(root, file);
  // Nothing is relative to another drive.
  return path.isAbsolute(relative) ? relative : `.${path.sep}${relative}`;
}

/** Windows allows a command line of 32767 characters, forge's path included. */
const WORDS_LIMIT = 30_000;

const tooLong = (words: readonly string[]) =>
  words.reduce((length, word) => length + word.length + 3, 0) > WORDS_LIMIT;

/**
 * The words that have forge run the programs `wanted`, and no others if that
 * can be said; none for every program. `root` is the project's.
 */
export function testWords(
  tables: readonly TestTable[],
  root: string,
  wanted: readonly string[],
): string[] {
  const asked = new Set(wanted);
  const programs = tables.flatMap((table) => table.programs);
  if (programs.every(({ name }) => asked.has(name))) {
    return [];
  }
  const words: string[] = [];
  const covered = new Set<string>();
  const add = (word: string, runs: readonly string[]) => {
    words.push(word);
    runs.forEach((one) => covered.add(one));
  };
  // Whole libraries, then whole tables, say it shortest.
  for (const word of [...tables.map(({ lib }) => lib), ...tables.map(({ table }) => table)]) {
    if (word !== null) {
      const runs = picks(tables, word);
      if (runs.every((one) => asked.has(one)) && runs.some((one) => !covered.has(one))) {
        add(word, runs);
      }
    }
  }
  for (const { name, file } of programs) {
    if (asked.has(name) && !covered.has(name)) {
      const runs = picks(tables, name);
      // Forge refuses `:` in a name, and reads a label before a program. A
      // path of the program's own file is neither.
      const byName =
        !name.includes(':') && runs.includes(name) && runs.every((one) => asked.has(one));
      add(byName ? name : pathWord(root, file), byName ? runs : [name]);
    }
  }
  if (!tooLong(words)) {
    return words;
  }
  // More than asked for is better than less: their tables, else everything.
  const whole = tables
    .filter((table) => table.programs.some(({ name }) => asked.has(name)))
    .map(({ table }) => table);
  return tooLong(whole) ? [] : whole;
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
      report.started(event.name);
      return;
    }
    const { name, result, reason, durationMs, output } = event;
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
