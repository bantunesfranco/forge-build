// What each part of a manifest is highlighted as. A case lists every token of
// its source with the token's innermost scope, shortened by SHORT.
import * as assert from 'node:assert/strict';
import { tokenize } from './tokenize';

const SHORT: Record<string, string> = {
  comment: 'comment.line.number-sign',
  '#': 'punctuation.definition.comment',
  '[[': 'punctuation.definition.table',
  table: 'entity.name.type.table',
  dot: 'punctuation.separator.dot',
  key: 'support.type.property-name',
  visibility: 'storage.modifier.visibility',
  condition: 'keyword.control.conditional',
  '=': 'punctuation.separator.key-value',
  ',': 'punctuation.separator.comma',
  array: 'punctuation.definition.array',
  inline: 'punctuation.definition.inline-table',
  '"': 'punctuation.definition.string',
  string: 'string.quoted.double',
  literal: 'string.quoted.single',
  '"""': 'string.quoted.triple.double',
  "'''": 'string.quoted.triple.single',
  escape: 'constant.character.escape',
  '${': 'punctuation.definition.template-expression.begin',
  '}': 'punctuation.definition.template-expression.end',
  lookup: 'variable.other.lookup',
  boolean: 'constant.language.boolean',
  integer: 'constant.numeric.integer',
  float: 'constant.numeric.float',
  none: '',
};

type Expected = [text: string, scope: string];

async function check(source: string, expected: Expected[]): Promise<void> {
  const actual = (await tokenize(source)).flatMap((line) =>
    line.tokens.map((token): Expected => [token.text, token.scopes.at(-1) ?? '']),
  );
  assert.deepEqual(
    actual,
    expected.map(([text, short]): Expected => {
      const scope = SHORT[short];
      assert.ok(scope !== undefined, `unknown short scope ${short}`);
      return [text, scope && `${scope}.forge-manifest`];
    }),
  );
}

describe('grammar', () => {
  it('table headers, with any number of parts', () =>
    check('[lib.engine.test.unit]\n  [ feature.level."very high" ] # why', [
      ['[', '[['],
      ['lib', 'table'],
      ['.', 'dot'],
      ['engine', 'table'],
      ['.', 'dot'],
      ['test', 'table'],
      ['.', 'dot'],
      ['unit', 'table'],
      [']', '[['],
      ['[', '[['],
      ['feature', 'table'],
      ['.', 'dot'],
      ['level', 'table'],
      ['.', 'dot'],
      ['"very high"', 'table'],
      [']', '[['],
      ['#', '#'],
      ['why', 'comment'],
    ]));

  it('a header that is still being typed ends with its line', () =>
    check('[lib.\nsources = 1', [
      ['[', '[['],
      ['lib', 'table'],
      ['.', 'dot'],
      ['sources', 'key'],
      ['=', '='],
      ['1', 'integer'],
    ]));

  it('condition names in a header are only names', () =>
    check('[lib.windows]', [
      ['[', '[['],
      ['lib', 'table'],
      ['.', 'dot'],
      ['windows', 'table'],
      [']', '[['],
    ]));

  it('visibility and condition suffixes', () =>
    check('defines.public.macos = []\nflags.gcc_like=[]\n deps . private = []', [
      ['defines', 'key'],
      ['.', 'dot'],
      ['public', 'visibility'],
      ['.', 'dot'],
      ['macos', 'condition'],
      ['=', '='],
      ['[', 'array'],
      [']', 'array'],
      ['flags', 'key'],
      ['.', 'dot'],
      ['gcc_like', 'condition'],
      ['=', '='],
      ['[', 'array'],
      [']', 'array'],
      ['deps', 'key'],
      ['.', 'dot'],
      ['private', 'visibility'],
      ['=', '='],
      ['[', 'array'],
      [']', 'array'],
    ]));

  it('every condition name', async () => {
    const names = [
      ...['windows', 'linux', 'macos', 'bsd'],
      ...['msvc', 'gcc', 'clang', 'apple_clang', 'clang_cl', 'gcc_like', 'msvc_like'],
      ...['x86_64', 'x86', 'arm64', 'arm'],
    ];
    for (const name of names) {
      await check(`default.${name} = 1`, [
        ['default', 'key'],
        ['.', 'dot'],
        [name, 'condition'],
        ['=', '='],
        ['1', 'integer'],
      ]);
    }
  });

  it('remove keys', () =>
    check('remove.defines.public = []\nremove.flags.linux = [["-isystem", "old"]]', [
      ['remove', 'key'],
      ['.', 'dot'],
      ['defines', 'key'],
      ['.', 'dot'],
      ['public', 'visibility'],
      ['=', '='],
      ['[', 'array'],
      [']', 'array'],
      ['remove', 'key'],
      ['.', 'dot'],
      ['flags', 'key'],
      ['.', 'dot'],
      ['linux', 'condition'],
      ['=', '='],
      ['[', 'array'],
      ['[', 'array'],
      ['"', '"'],
      ['-isystem', 'string'],
      ['"', '"'],
      [',', ','],
      ['"', '"'],
      ['old', 'string'],
      ['"', '"'],
      [']', 'array'],
      [']', 'array'],
    ]));

  it('a suffix counts only as a whole word after a dot', () =>
    check('public = 1\nwindows = 1\ndefines.publicly = 1\ndefines.windows_x = 1', [
      ['public', 'key'],
      ['=', '='],
      ['1', 'integer'],
      ['windows', 'key'],
      ['=', '='],
      ['1', 'integer'],
      ['defines', 'key'],
      ['.', 'dot'],
      ['publicly', 'key'],
      ['=', '='],
      ['1', 'integer'],
      ['defines', 'key'],
      ['.', 'dot'],
      ['windows_x', 'key'],
      ['=', '='],
      ['1', 'integer'],
    ]));

  it('quoted keys', () =>
    check('"defines".public = 1\n\'a=b\' = 2', [
      ['"defines"', 'key'],
      ['.', 'dot'],
      ['public', 'visibility'],
      ['=', '='],
      ['1', 'integer'],
      ["'a=b'", 'key'],
      ['=', '='],
      ['2', 'integer'],
    ]));

  it('comments, after values and inside arrays too', () =>
    check('# top\na = 1 # one\nb = [ # list\n  "#no", # yes\n]', [
      ['#', '#'],
      ['top', 'comment'],
      ['a', 'key'],
      ['=', '='],
      ['1', 'integer'],
      ['#', '#'],
      ['one', 'comment'],
      ['b', 'key'],
      ['=', '='],
      ['[', 'array'],
      ['#', '#'],
      ['list', 'comment'],
      ['"', '"'],
      ['#no', 'string'],
      ['"', '"'],
      [',', ','],
      ['#', '#'],
      ['yes', 'comment'],
      [']', 'array'],
    ]));

  it('basic strings and their escapes', () =>
    check('a = "x\\"y\\\\ \\u00e9 \\q"', [
      ['a', 'key'],
      ['=', '='],
      ['"', '"'],
      ['x', 'string'],
      ['\\"', 'escape'],
      ['y', 'string'],
      ['\\\\', 'escape'],
      ['\\u00e9', 'escape'],
      ['\\q', 'string'],
      ['"', '"'],
    ]));

  it('literal strings have no escapes', () =>
    check("a = 'C:\\new\\' # done", [
      ['a', 'key'],
      ['=', '='],
      ["'", '"'],
      ['C:\\new\\', 'literal'],
      ["'", '"'],
      ['#', '#'],
      ['done', 'comment'],
    ]));

  it('an unterminated string ends with its line', () =>
    check('a = "open\nb = \'open\nc = 1', [
      ['a', 'key'],
      ['=', '='],
      ['"', '"'],
      ['open', 'string'],
      ['b', 'key'],
      ['=', '='],
      ["'", '"'],
      ['open', 'literal'],
      ['c', 'key'],
      ['=', '='],
      ['1', 'integer'],
    ]));

  it('multi-line basic strings', () =>
    check('a = """one "two" \\\n  \\t """" # end', [
      ['a', 'key'],
      ['=', '='],
      ['"""', '"'],
      ['one "two"', '"""'],
      ['\\', 'escape'],
      ['\\t', 'escape'],
      ['"', '"""'],
      ['"""', '"'],
      ['#', '#'],
      ['end', 'comment'],
    ]));

  it('multi-line literal strings', () =>
    check("a = '''\n\\n # [x]\n'''\nb = 1", [
      ['a', 'key'],
      ['=', '='],
      ["'''", '"'],
      ['\\n # [x]', "'''"],
      ["'''", '"'],
      ['b', 'key'],
      ['=', '='],
      ['1', 'integer'],
    ]));

  it('lookups in every kind of string', () =>
    check('a = "lib/${os}-${option.x}"\nb = \'${arch}\'\nc = """${triplet}"""', [
      ['a', 'key'],
      ['=', '='],
      ['"', '"'],
      ['lib/', 'string'],
      ['${', '${'],
      ['os', 'lookup'],
      ['}', '}'],
      ['-', 'string'],
      ['${', '${'],
      ['option.x', 'lookup'],
      ['}', '}'],
      ['"', '"'],
      ['b', 'key'],
      ['=', '='],
      ["'", '"'],
      ['${', '${'],
      ['arch', 'lookup'],
      ['}', '}'],
      ["'", '"'],
      ['c', 'key'],
      ['=', '='],
      ['"""', '"'],
      ['${', '${'],
      ['triplet', 'lookup'],
      ['}', '}'],
      ['"""', '"'],
    ]));

  it('a lookup does not run past its string', () =>
    check('a = ["${os", "}"]', [
      ['a', 'key'],
      ['=', '='],
      ['[', 'array'],
      ['"', '"'],
      ['${os', 'string'],
      ['"', '"'],
      [',', ','],
      ['"', '"'],
      ['}', 'string'],
      ['"', '"'],
      [']', 'array'],
    ]));

  it('numbers and booleans', () =>
    check('a = [0, -17, +1_000, 0xDEAD_beef, 0o7, 0b10, 3.14, -2e-3, inf, nan, true, false]', [
      ['a', 'key'],
      ['=', '='],
      ['[', 'array'],
      ['0', 'integer'],
      [',', ','],
      ['-17', 'integer'],
      [',', ','],
      ['+1_000', 'integer'],
      [',', ','],
      ['0xDEAD_beef', 'integer'],
      [',', ','],
      ['0o7', 'integer'],
      [',', ','],
      ['0b10', 'integer'],
      [',', ','],
      ['3.14', 'float'],
      [',', ','],
      ['-2e-3', 'float'],
      [',', ','],
      ['inf', 'float'],
      [',', ','],
      ['nan', 'float'],
      [',', ','],
      ['true', 'boolean'],
      [',', ','],
      ['false', 'boolean'],
      [']', 'array'],
    ]));

  it('a word is not partly a number or a boolean', () =>
    check('a = x86_64\nb = truely\nc = 1.2.3', [
      ['a', 'key'],
      ['=', '='],
      ['x86_64', 'none'],
      ['b', 'key'],
      ['=', '='],
      ['truely', 'none'],
      ['c', 'key'],
      ['=', '='],
      ['1.2.3', 'none'],
    ]));

  it('inline tables, nested', () =>
    check('alias = { arch = { x86_64 = "x64" }, os = { macos = "osx" } }', [
      ['alias', 'key'],
      ['=', '='],
      ['{', 'inline'],
      ['arch', 'key'],
      ['=', '='],
      ['{', 'inline'],
      ['x86_64', 'condition'],
      ['=', '='],
      ['"', '"'],
      ['x64', 'string'],
      ['"', '"'],
      ['}', 'inline'],
      [',', ','],
      ['os', 'key'],
      ['=', '='],
      ['{', 'inline'],
      ['macos', 'condition'],
      ['=', '='],
      ['"', '"'],
      ['osx', 'string'],
      ['"', '"'],
      ['}', 'inline'],
      ['}', 'inline'],
    ]));

  it('inline tables over several lines, on a key with a condition', () =>
    check('options.linux = { A = true, # x\n  B = false,\n}\nrev = 1', [
      ['options', 'key'],
      ['.', 'dot'],
      ['linux', 'condition'],
      ['=', '='],
      ['{', 'inline'],
      ['A', 'key'],
      ['=', '='],
      ['true', 'boolean'],
      [',', ','],
      ['#', '#'],
      ['x', 'comment'],
      ['B', 'key'],
      ['=', '='],
      ['false', 'boolean'],
      [',', ','],
      ['}', 'inline'],
      ['rev', 'key'],
      ['=', '='],
      ['1', 'integer'],
    ]));

  it('arrays over several lines do not look like tables', () =>
    check('flags = [\n  ["a"],\n  [1]\n]\n[bin.x]', [
      ['flags', 'key'],
      ['=', '='],
      ['[', 'array'],
      ['[', 'array'],
      ['"', '"'],
      ['a', 'string'],
      ['"', '"'],
      [']', 'array'],
      [',', ','],
      ['[', 'array'],
      ['1', 'integer'],
      [']', 'array'],
      [']', 'array'],
      ['[', '[['],
      ['bin', 'table'],
      ['.', 'dot'],
      ['x', 'table'],
      [']', '[['],
    ]));
});
