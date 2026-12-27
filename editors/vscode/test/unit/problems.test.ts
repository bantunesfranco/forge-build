import * as assert from 'node:assert/strict';
import type { Diagnostic } from '../../src/metadata';
import { underlines } from '../../src/problems';

const at = (line: number | null, severity: Diagnostic['severity'] = 'error'): Diagnostic => ({
  severity,
  message: 'm',
  file: line === null ? null : '/p/project.toml',
  line,
});

describe('problems', () => {
  const text = '[bin.demo]\r\n\t  sources = 1  \r\n';

  const ranges = (content: string, ...lines: (number | null)[]) =>
    underlines(content, lines.map((line) => at(line))).map(({ line, start, end }) => [
      line,
      start,
      end,
    ]);

  it('underlines the whole line without its indentation', () => {
    assert.deepEqual(ranges(text, 2), [[1, 3, 14]]);
    assert.deepEqual(ranges('\uFEFF[bin.demo]\n', 1), [[0, 0, 10]]);
  });

  it('puts what has no line on the first, and what is past the end on the last', () => {
    assert.deepEqual(ranges(text, null), [[0, 0, 10]]);
    assert.deepEqual(ranges('a\nbc', 9), [[1, 0, 2]]);
    assert.deepEqual(ranges('', 3), [[0, 0, 0]]);
  });

  it('keeps the severity and the message', () => {
    const all = underlines(text, [at(1, 'warning'), at(2, 'info')]);
    assert.deepEqual(
      all.map(({ severity, message }) => [severity, message]),
      [
        ['warning', 'm'],
        ['info', 'm'],
      ],
    );
  });
});
