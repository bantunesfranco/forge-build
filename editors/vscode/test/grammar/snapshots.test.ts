// The scopes of whole manifests: the example projects and cases/. Run with
// UPDATE_SNAPSHOTS=1 to rewrite snapshots/, and read the diff.
import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { root, tokenize, type Line } from './tokenize';

const grammarTests = path.join(root, 'test', 'grammar');
const examples = path.join(root, '..', '..', 'examples');

const manifests = [
  ...fs
    .readdirSync(examples)
    .map((name) => ({ name: `example-${name}`, file: path.join(examples, name, 'project.toml') }))
    .filter(({ file }) => fs.existsSync(file)),
  ...fs.readdirSync(path.join(grammarTests, 'cases')).map((name) => ({
    name: `case-${path.parse(name).name}`,
    file: path.join(grammarTests, 'cases', name),
  })),
];

/** Each source line, then its tokens with their scopes. */
function render(lines: Line[]): string {
  return lines
    .map(({ text, tokens }) =>
      [`> ${text}`, ...tokens.map((t) => `  |${t.text}| ${t.scopes.join(' ')}`)]
        .map((line) => `${line.trimEnd()}\n`)
        .join(''),
    )
    .join('');
}

describe('grammar snapshots', () => {
  it('finds the example projects', () => {
    assert.ok(manifests.some(({ name }) => name === 'example-testing'));
  });

  for (const { name, file } of manifests) {
    it(name, async () => {
      const lines = await tokenize(fs.readFileSync(file, 'utf8'));
      const invalid = lines
        .flatMap((line) => line.tokens)
        .filter((token) => token.scopes.some((scope) => scope.startsWith('invalid')));
      assert.deepEqual(invalid, []);

      const snapshot = path.join(grammarTests, 'snapshots', `${name}.snap`);
      const actual = render(lines);
      if (process.env.UPDATE_SNAPSHOTS) {
        fs.writeFileSync(snapshot, actual);
      }
      assert.ok(fs.existsSync(snapshot), `no snapshot ${snapshot}: run with UPDATE_SNAPSHOTS=1`);
      // git may have checked the snapshot out with CRLF.
      assert.equal(actual, fs.readFileSync(snapshot, 'utf8').replaceAll('\r\n', '\n'));
    });
  }
});
