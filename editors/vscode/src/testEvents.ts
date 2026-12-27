// The events of `forge test --message-format json`, one JSON object on a line
// of stdout. The shapes are those of src/test_runner.rs.

export type TestEvent =
  | { event: 'started'; name: string }
  | {
      event: 'finished';
      name: string;
      /** `passed` or `failed`; a later forge may know more. */
      result: string;
      reason: string | null;
      durationMs: number;
      /** The program's stdout, then its stderr. */
      output: string;
    }
  /** A line that is no event that is known. */
  | { event: 'text'; text: string };

/**
 * Reads forge's stdout, in chunks cut anywhere. Only `\n` ends a line: forge
 * does not escape U+2028 and U+2029.
 */
export class TestEventParser {
  /** Replaces what is not UTF-8 and goes on. */
  private readonly decoder = new TextDecoder();
  private rest = '';

  push(chunk: Uint8Array): TestEvent[] {
    const text = this.decoder.decode(chunk, { stream: true });
    // A program's whole output is one line, which may come in many chunks.
    if (!text.includes('\n')) {
      this.rest += text;
      return [];
    }
    const lines = (this.rest + text).split('\n');
    this.rest = lines.pop() ?? '';
    return lines.flatMap(read);
  }

  /** The output has ended, maybe without a last newline. */
  end(): TestEvent[] {
    const last = this.rest + this.decoder.decode();
    this.rest = '';
    return read(last);
  }
}

function read(raw: string): TestEvent[] {
  const line = raw.replace(/\r$/, '');
  if (line.trim() === '') {
    return [];
  }
  const text: TestEvent[] = [{ event: 'text', text: line }];
  let value: unknown;
  try {
    value = JSON.parse(line);
  } catch {
    return text;
  }
  const { event, name, result, reason, duration_ms, output } = (value ?? {}) as Record<
    string,
    unknown
  >;
  // The totals, which the tests add up to.
  if (event === 'summary') {
    return [];
  }
  if (typeof name !== 'string') {
    return text;
  }
  if (event === 'started') {
    return [{ event, name }];
  }
  if (
    event === 'finished' &&
    typeof result === 'string' &&
    (reason === null || typeof reason === 'string') &&
    typeof duration_ms === 'number' &&
    typeof output === 'string'
  ) {
    return [{ event, name, result, reason, durationMs: duration_ms, output }];
  }
  return text;
}
