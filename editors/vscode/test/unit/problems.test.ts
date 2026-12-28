import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { pathToFileURL } from 'node:url';
import { endProcess, spawnServer } from '../../src/lspServers';
import { readMetadata, type Diagnostic } from '../../src/metadata';
import {
  ManifestProblems,
  forgesOwn,
  isServed,
  underlines,
  type Said,
  type Underline,
} from '../../src/problems';
import { lspBin, remove, tempDir } from './support';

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

const says = (
  message: string,
  line: number | null,
  severity: Diagnostic['severity'] = 'error',
): Diagnostic => ({ severity, message, file: null, line });

describe('forge beside forge-lsp', () => {
  const all = [
    says('same', 3),
    says('other words', 3),
    says('same', 4),
    says('same', 3, 'warning'),
    says('same', 3, 'info'),
    says('no line', null),
    says('no line', null, 'warning'),
  ];
  // The server counts from 0, and puts what has no line on the first.
  const said: Said[] = [
    { line: 2, message: 'same' },
    { line: 0, message: 'no line' },
  ];
  const served = { serving: true, open: true, changed: false, said };

  it('leaves out the errors that the server says, by their line and words', () => {
    assert.deepEqual(
      forgesOwn(all, served),
      [all[1], all[2], all[3], all[4], all[6]],
    );
  });

  it('keeps everything that the server does not say', () => {
    assert.deepEqual(forgesOwn(all, { ...served, said: [] }), all);
  });

  it('says nothing once the text has changed since forge read it', () => {
    assert.deepEqual(forgesOwn(all, { ...served, changed: true }), []);
    assert.deepEqual(forgesOwn(all, { ...served, changed: true, said: [] }), []);
  });

  it('says everything without a server, or for a manifest that is not open', () => {
    for (const without of [{ serving: false }, { open: false }]) {
      for (const changed of [false, true]) {
        assert.deepEqual(forgesOwn(all, { ...served, ...without, changed }), all);
      }
    }
  });
});

describe('only a project.toml goes to the server', () => {
  const document = (name: string, more: { scheme?: string; languageId?: string } = {}) => ({
    uri: { scheme: more.scheme ?? 'file', fsPath: path.join('p', name) },
    languageId: more.languageId ?? 'forge-manifest',
  });

  it('takes it by that exact name, as a file and as a manifest', () => {
    assert.equal(isServed(document('project.toml')), true);
    // Julia's, which VS Code gives the same language, as it ignores case there.
    assert.equal(isServed(document('Project.toml')), false);
    assert.equal(isServed(document('my-project.toml')), false);
    assert.equal(isServed(document('project.toml', { scheme: 'git' })), false);
    assert.equal(isServed(document('project.toml', { languageId: 'toml' })), false);
  });
});

describe('the problems of a manifest', () => {
  const file = 'project.toml';
  const good = '[workspace]\nname = "a"\n';
  const bad = '[workspace]\nname = 1\n';
  const error = says('wrong', 2);
  const warning = says('unwise', 1, 'warning');
  const serverSaid: Said[] = [{ line: 1, message: 'wrong' }];

  /** The editors, and what was last shown of forge's. */
  function editors() {
    const state = {
      disk: bad as string | undefined,
      /** The open document, if there is one. */
      text: undefined as string | undefined,
      dirty: false,
      /** Each time forge's problems were set, their messages. */
      sets: [] as string[][],
      underlines: [] as Underline[],
    };
    const problems = new ManifestProblems({
      document: () =>
        state.text === undefined ? undefined : { text: state.text, dirty: state.dirty },
      file: () => state.disk,
      show: (_manifest, shown) => {
        state.underlines = shown;
        state.sets.push(shown.map(({ message }) => message));
      },
    });
    const shown = () => state.sets.at(-1) ?? [];
    const open = (text = bad) => {
      state.text = text;
      problems.update(file);
    };
    const type = (text: string) => {
      state.text = text;
      state.dirty = true;
      problems.update(file);
    };
    const save = () => {
      state.disk = state.text;
      state.dirty = false;
      problems.update(file);
    };
    return { state, problems, shown, open, type, save };
  }

  it('underlines what forge found in the text that it read', () => {
    const { state, problems } = editors();
    state.disk = good;
    problems.report(file, [error], bad);
    assert.deepEqual(state.underlines, underlines(bad, [error]));
  });

  it('shows an error once, whichever of the two says it first', () => {
    for (const first of ['forge', 'server']) {
      const { problems, shown, open } = editors();
      open();
      const forge = () => problems.report(file, [warning, error], bad);
      const server = () => problems.serverSaid(file, serverSaid);
      (first === 'forge' ? [forge, server] : [server, forge]).forEach((says) => says());
      assert.deepEqual(shown(), ['unwise'], `${first} first`);
    }
  });

  it('gives the errors back when the server is gone', () => {
    const { problems, shown, open, type } = editors();
    open();
    problems.report(file, [error], bad);
    problems.serverSaid(file, serverSaid);
    assert.deepEqual(shown(), []);
    problems.serverGone();
    assert.deepEqual(shown(), ['wrong']);
    // Also while there are changes: forge's are all there is.
    type(`${bad}\n`);
    assert.deepEqual(shown(), ['wrong']);
    problems.serverSaid(file, serverSaid);
    assert.deepEqual(shown(), []);
  });

  it('gives the errors back when the manifest is closed, or served no more', () => {
    const { state, problems, shown, open } = editors();
    open();
    problems.report(file, [error], bad);
    problems.serverSaid(file, serverSaid);
    state.text = undefined;
    problems.update(file);
    assert.deepEqual(shown(), ['wrong']);
    state.text = bad;
    problems.update(file);
    assert.deepEqual(shown(), []);
    problems.serverSaid(file, undefined);
    assert.deepEqual(shown(), ['wrong']);
  });

  it('drops what forge said of a text that has changed, until it has read it', () => {
    const { problems, shown, open, type, save } = editors();
    open();
    problems.report(file, [warning, error], bad);
    problems.serverSaid(file, []);
    type(good);
    assert.deepEqual(shown(), []);
    // Saved, and forge has not answered: what it said is still of the old text.
    save();
    assert.deepEqual(shown(), []);
    problems.report(file, [warning], good);
    assert.deepEqual(shown(), ['unwise']);
  });

  it('drops it too when the file changes on disk under an open manifest', () => {
    const { state, problems, shown, open } = editors();
    open();
    problems.report(file, [warning], bad);
    problems.serverSaid(file, []);
    state.disk = good;
    problems.update(file);
    assert.deepEqual(shown(), []);
  });

  it('leaves an error be when a file is saved unchanged', () => {
    const { state, problems, open, type, save } = editors();
    open();
    problems.report(file, [warning, error], bad);
    problems.serverSaid(file, serverSaid);
    const sets = state.sets.length;
    save();
    problems.serverSaid(file, serverSaid);
    // Typed and taken back: the text is what forge read.
    type(bad);
    save();
    assert.equal(state.sets.length, sets);
  });

  it('takes a byte order mark and other line ends for the same text', () => {
    const read = `\uFEFF${bad.replaceAll('\n', '\r\n')}`;
    for (const dirty of [false, true]) {
      const { state, problems, shown, open } = editors();
      state.disk = read;
      state.dirty = dirty;
      // As VS Code has it: without the mark, and with one kind of line end.
      open(bad);
      problems.report(file, [warning], read);
      problems.serverSaid(file, []);
      assert.deepEqual(shown(), ['unwise'], `dirty: ${dirty}`);
    }
  });

  it('goes by the file for a manifest without changes, however it is decoded', () => {
    const { problems, shown, open } = editors();
    // As with `files.encoding` set to another one than UTF-8.
    open('[workspace]\nname = 1 # \u00C3\u00A9\n');
    problems.report(file, [warning], bad);
    problems.serverSaid(file, []);
    assert.deepEqual(shown(), ['unwise']);
  });

  it('leaves the underlines where VS Code has moved them, while they stay the same', () => {
    const { state, problems, open, type } = editors();
    open();
    problems.report(file, [error], bad);
    const sets = state.sets.length;
    type(`# a line above\n${bad}`);
    problems.serverGone();
    assert.equal(state.sets.length, sets);
    // But what forge says anew is set, though it is the same.
    problems.report(file, [error], bad);
    assert.equal(state.sets.length, sets + 1);
  });

  it('sets nothing once disposed, as the server ends after that', () => {
    const { state, problems, open } = editors();
    open();
    problems.report(file, [error], bad);
    problems.serverSaid(file, serverSaid);
    const sets = state.sets.length;
    problems.dispose();
    problems.serverGone();
    problems.serverSaid(file, []);
    assert.equal(state.sets.length, sets);
  });

  it('forgets a manifest that forge has nothing to say of', () => {
    const { state, problems, shown, open } = editors();
    open();
    problems.report(file, [error], bad);
    problems.report(file, [], bad);
    assert.deepEqual(shown(), []);
    const sets = state.sets.length;
    problems.serverSaid(file, serverSaid);
    problems.serverGone();
    assert.equal(state.sets.length, sets);
  });
});

/** What the real forge-lsp says of the manifest at `file`, whose text is `text`. */
async function serverSays(file: string, text: string): Promise<Said[]> {
  const child = await spawnServer(lspBin(), () => {});
  const send = (method: string, params: unknown, id?: number) => {
    const message = JSON.stringify({ jsonrpc: '2.0', id, method, params });
    child.stdin.write(`Content-Length: ${Buffer.byteLength(message)}\r\n\r\n${message}`);
  };
  try {
    return await new Promise((resolve) => {
      let got = Buffer.alloc(0);
      child.stdout.on('data', (data: Buffer) => {
        got = Buffer.concat([got, data]);
        for (;;) {
          const body = got.indexOf('\r\n\r\n') + 4;
          const length = Number(/Content-Length: (\d+)/.exec(got.toString('latin1'))?.[1]);
          if (body < 4 || got.length < body + length) {
            return;
          }
          const message = JSON.parse(got.toString('utf8', body, body + length)) as {
            method?: string;
            params: { diagnostics: { range: { start: Said }; message: string }[] };
          };
          got = got.subarray(body + length);
          if (message.method === 'textDocument/publishDiagnostics') {
            const { diagnostics } = message.params;
            resolve(
              diagnostics.map(({ range, message }) => ({ line: range.start.line, message })),
            );
          }
        }
      });
      send('initialize', { capabilities: {} }, 1);
      send('initialized', {});
      const uri = pathToFileURL(file).toString();
      send('textDocument/didOpen', {
        textDocument: { uri, languageId: 'forge-manifest', version: 1, text },
      });
    });
  } finally {
    await endProcess(child, 0);
  }
}

describe('forge and forge-lsp', () => {
  let dir: string;
  before(() => (dir = tempDir()));
  after(() => remove(dir));

  const manifests: Record<string, string> = {
    'several mistakes, indented, with a mark and Windows line ends':
      '\uFEFF[workspace]\r\n  name = 1\r\nversion = 2\r\n\r\n[lib.a]\r\n\tbogus = "\u{1F600}"\r\n',
    'a syntax error': '[workspace]\nname = "a"\nversion = ',
    'a key above the first table': 'name = "a"\n[workspace]\n',
  };

  for (const [what, text] of Object.entries(manifests)) {
    it(`say the same, so that it shows once: ${what}`, async () => {
      const file = path.join(dir, 'project.toml');
      fs.writeFileSync(file, text);
      const result = await readMetadata(file);
      assert.ok('metadata' in result);
      const { diagnostics } = result.metadata;
      assert.ok(diagnostics.length > 0, 'forge finds nothing wrong');
      // As VS Code gives it: without the mark.
      const said = await serverSays(file, text.replace(/^\uFEFF/, ''));
      const beside = { serving: true, open: true, changed: false, said };
      assert.deepEqual(forgesOwn(diagnostics, beside), []);
    });
  }
});
