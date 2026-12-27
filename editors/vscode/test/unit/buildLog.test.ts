import * as assert from 'node:assert/strict';
import { buildLog, type Channel } from '../../src/buildLog';

/** A channel that keeps what it is told. */
function channel() {
  const seen = { text: '', cleared: 0, shown: [] as boolean[] };
  const made: Channel = {
    append: (text) => (seen.text += text),
    clear: () => {
      seen.cleared++;
      seen.text = '';
    },
    show: (preserveFocus) => void seen.shown.push(preserveFocus),
  };
  return { made, seen };
}

describe('the output of builds', () => {
  it('is cleared and shown for each build, without taking the focus', () => {
    const { made, seen } = channel();
    const start = buildLog(made);
    const first = start('app');
    assert.deepEqual([seen.cleared, seen.shown], [1, [true]]);
    first.write('one\n');
    first.end('Build succeeded.');
    assert.equal(seen.text, 'one\nBuild succeeded.\n');
    start('app').end('Build stopped.');
    assert.deepEqual([seen.cleared, seen.shown], [2, [true, true]]);
    assert.equal(seen.text, 'Build stopped.\n');
  });

  it('has whole lines, without escape codes, also when they are cut', () => {
    const { made, seen } = channel();
    const log = buildLog(made)('app');
    for (const piece of [
      'a\x1b',
      '[01;35m\x1b[Kwarning:\x1b[m\x1b[K b\r',
      '\n\x1b]8;;https://gcc.gnu.org/x\x07-Wx\x1b]8;;\x1b',
      '\\ c\x1b(B\x1b',
      '\nno end',
    ]) {
      log.write(piece);
    }
    assert.equal(seen.text, 'awarning: b\n-Wx c\n');
    log.end('Build succeeded.');
    assert.equal(seen.text, 'awarning: b\n-Wx c\nno end\nBuild succeeded.\n');
  });

  it('says whose line is whose once two builds write at once', () => {
    const { made, seen } = channel();
    const start = buildLog(made);
    const app = start('app');
    app.write('alone\nhalf of ');
    const lib = start('lib');
    lib.write('from lib\n');
    app.write('a line\n');
    app.end('Build succeeded.');
    // The other still writes, so nothing is cleared.
    const tool = start('tool');
    tool.end('Build stopped.');
    lib.end('Build succeeded.');
    assert.equal(seen.cleared, 1);
    assert.deepEqual(seen.text.split('\n'), [
      'alone',
      '[lib] from lib',
      '[app] half of a line',
      '[app] Build succeeded.',
      '[tool] Build stopped.',
      '[lib] Build succeeded.',
      '',
    ]);
    start('app').end('Build succeeded.');
    assert.deepEqual([seen.cleared, seen.text], [2, 'Build succeeded.\n']);
  });
});
