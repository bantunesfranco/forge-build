import * as assert from 'node:assert/strict';
import { performance } from 'node:perf_hooks';
import { oneLine } from '../../src/text';

describe('a label of one line', () => {
  it('takes each run of white space with a line break in it for one space', () => {
    for (const [text, line] of [
      ['a\nb', 'a b'],
      ['a \r\n\r\n\t b', 'a b'],
      ['\n a  b \n', ' a  b '],
      ['  a\tb  ', '  a\tb  '],
      [' \r ', ' '],
      ['', ''],
    ]) {
      assert.equal(oneLine(text), line, JSON.stringify(text));
    }
  });

  it('takes no longer than the text is long', () => {
    // A value of an option may be this; it is drawn with the sidebar.
    const spaces = ' '.repeat(64_000);
    const from = performance.now();
    assert.equal(oneLine(`a${spaces}b`), `a${spaces}b`);
    assert.ok(performance.now() - from < 1000, `${performance.now() - from} ms`);
  });
});
