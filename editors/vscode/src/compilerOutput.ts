// The errors and warnings in what forge passes on from gcc, clang and MSVC.
// VS Code's problem matchers resolve paths against a folder that is fixed
// before the build, and forge's are relative to the project's root.
import * as path from 'node:path';

export interface Place {
  /** Absolute. */
  file: string;
  /** From 1, as compilers count. */
  line: number;
  column: number | null;
}

export interface Note extends Place {
  message: string;
}

export interface Problem extends Place {
  severity: 'error' | 'warning';
  message: string;
  /** MSVC's `C2065`. */
  code?: string;
  /** The notes that followed it. */
  related: Note[];
}

/** `file:line:column: severity: message`, of gcc and clang. */
const GNU = /^(.+?):(\d+):(?:(\d+):)? (fatal error|error|warning|note): (.*)$/;
/** `file(line,column): severity C1234: message`, of MSVC and clang-cl. */
const MSVC =
  /^(.+?)\((\d+)(?:,(\d+))?(?:,\d+,\d+)?\) ?: (fatal error|error|warning|note)(?: ([A-Z]+\d+))? ?: (.*)$/;
/** An indented line, or source that a compiler quotes: not a diagnostic of its own. */
const QUOTED = /^(\s|\d+ \|)/;
/** Terminal colours, the links that gcc makes of its flags, and any other escape. */
export const ESCAPES =
  // eslint-disable-next-line no-control-regex
  /\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[ -/]*[0-~])?/g;

const DRIVE = /^([a-z]:|\\\\)/i;

function absolute(root: string, file: string): string {
  if (DRIVE.test(file)) {
    return path.win32.normalize(file);
  }
  if (file.startsWith('/')) {
    return path.posix.normalize(file);
  }
  return (DRIVE.test(root) ? path.win32 : path.posix).resolve(root, file);
}

/**
 * Reads one stream of a build's output, in chunks cut anywhere. Each problem is
 * returned once, when its line is complete; notes that follow are added to the
 * `related` of the one returned last.
 */
export class CompilerOutputParser {
  /** Replaces what is not UTF-8 and goes on. */
  private readonly decoder = new TextDecoder();
  private rest = '';
  /** What a note would belong to. */
  private last: Problem | undefined;
  private readonly seen = new Set<string>();

  constructor(private readonly root: string) {}

  push(chunk: Uint8Array): Problem[] {
    const lines = (this.rest + this.decoder.decode(chunk, { stream: true })).split('\n');
    this.rest = lines.pop() ?? '';
    return lines.flatMap((line) => this.read(line));
  }

  /** The output has ended, maybe without a last newline. */
  end(): Problem[] {
    const last = this.rest + this.decoder.decode();
    this.rest = '';
    return this.read(last);
  }

  private read(raw: string): Problem[] {
    const line = raw.replace(ESCAPES, '').replace(/\r$/, '');
    if (QUOTED.test(line)) {
      return [];
    }
    const msvc = MSVC.exec(line);
    const match = msvc ?? GNU.exec(line);
    if (!match) {
      return [];
    }
    const [, file, row, column, severity] = match;
    const code: string | undefined = msvc?.[5];
    const message = match[msvc ? 6 : 5];
    const place = {
      file: absolute(this.root, file),
      line: Number(row),
      column: column ? Number(column) : null,
    };
    if (severity === 'note') {
      this.last?.related.push({ ...place, message });
      return [];
    }
    const problem: Problem = {
      ...place,
      severity: severity === 'warning' ? 'warning' : 'error',
      message,
      ...(code && { code }),
      related: [],
    };
    // Each source that includes a header says the same about it.
    const key = JSON.stringify([place, problem.severity, code, message]);
    if (this.seen.has(key)) {
      this.last = undefined;
      return [];
    }
    this.seen.add(key);
    this.last = problem;
    return [problem];
  }
}
