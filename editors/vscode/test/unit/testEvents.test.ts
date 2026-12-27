import * as assert from 'node:assert/strict';
import { TestEventParser, type TestEvent } from '../../src/testEvents';

const started = (name: string) => JSON.stringify({ event: 'started', name });
const finished = (more: Record<string, unknown> = {}) =>
  JSON.stringify({
    event: 'finished',
    name: 't',
    result: 'passed',
    reason: null,
    duration_ms: 12,
    output: '',
    ...more,
  });

function parse(...chunks: (string | Buffer)[]): TestEvent[] {
  const parser = new TestEventParser();
  return [...chunks.flatMap((chunk) => parser.push(Buffer.from(chunk))), ...parser.end()];
}

describe("forge's test events", () => {
  it('reads started and finished', () => {
    const line = finished({ result: 'failed', reason: 'exit 1', output: 'no\n' });
    assert.deepEqual(parse(`${started('t')}\n${line}\n`), [
      { event: 'started', name: 't' },
      {
        event: 'finished',
        name: 't',
        result: 'failed',
        reason: 'exit 1',
        durationMs: 12,
        output: 'no\n',
      },
    ]);
  });

  it('gives an event once its line is complete, wherever the bytes are cut', () => {
    // Forge does not escape U+2028 and U+2029, which end no line here.
    const output = 'first\nsecond \u2028\u2029 {"event":"started","name":"no"}\r\n€ 🦀';
    const bytes = Buffer.from(`${started('t/é')}\n${finished({ output })}\n`);
    const parser = new TestEventParser();
    const got = [...bytes].flatMap((byte) => parser.push(Uint8Array.of(byte)));
    assert.deepEqual(got, [
      { event: 'started', name: 't/é' },
      { event: 'finished', name: 't', result: 'passed', reason: null, durationMs: 12, output },
    ]);
    assert.deepEqual(parser.end(), []);
  });

  it('passes on what is no event, and skips blank lines and the summary', () => {
    const summary = '{"event":"summary","passed":1,"failed":0,"not_run":0}';
    const others = [
      'warning: not JSON',
      '{"event":"paused","name":"t"}',
      '{"event":"finished","name":"t"}',
      '{"event":"started"}',
      '[1]',
      'null',
    ];
    assert.deepEqual(
      parse(`\n  \r\n${others.join('\n')}\r\n${summary}\n${started('t')}\n`),
      [
        ...others.map((text) => ({ event: 'text', text })),
        { event: 'started', name: 't' },
      ],
    );
  });

  it('reads the last line without a newline, and bytes that are no UTF-8', () => {
    assert.deepEqual(parse(started('t')), [{ event: 'started', name: 't' }]);
    assert.deepEqual(parse(Buffer.from([0x61, 0xff, 0x62, 0x0a, 0xe2, 0x82])), [
      { event: 'text', text: 'a\uFFFDb' },
      { event: 'text', text: '\uFFFD' },
    ]);
  });
});
