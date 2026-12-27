import * as assert from 'node:assert/strict';
import type { ProjectOption } from '../../src/metadata';
import { checkInput, optionChoices, optionTooltip } from '../../src/options';
import { plain } from '../../src/text';

const option = (more: Partial<ProjectOption>): ProjectOption => ({
  name: 'o',
  type: 'string',
  values: [],
  value: '',
  default: '',
  source: 'default',
  doc: null,
  line: null,
  ...more,
});

describe('options', () => {
  it('picks an enum from its values, which stay as written', () => {
    const choices = optionChoices(
      option({ type: 'enum', values: ['$(a)', '', 'b'], value: '' }),
    );
    assert.deepEqual(
      choices?.map(({ value, current }) => [value, current]),
      [
        ['$(a)', false],
        ['', true],
        ['b', false],
      ],
    );
    assert.equal(choices?.[0].label, plain('$(a)'));
    assert.equal(choices?.[1].label, '""');
  });

  it('has a string or an int typed, and a bool switched by its checkbox', () => {
    assert.equal(optionChoices(option({ type: 'bool', value: 'true' })), undefined);
    assert.equal(optionChoices(option({ type: 'string' })), undefined);
    assert.equal(optionChoices(option({ type: 'int' })), undefined);
  });

  it('checks that an int is a whole number, and leaves the rest to forge', () => {
    for (const good of ['0', '12', '-3', '+4', '99999999999999999999']) {
      assert.equal(checkInput('int', good), undefined, good);
    }
    for (const bad of ['', '-', '1.5', '1e3', ' 1', '1 ', '0x1', 'x']) {
      assert.match(checkInput('int', bad) ?? '', /whole number/, JSON.stringify(bad));
    }
    for (const any of ['', 'x', ' ']) {
      assert.equal(checkInput('string', any), undefined);
    }
  });

  it('tells of an option in its tooltip: doc, type and where the value is from', () => {
    const which = option({
      type: 'enum',
      values: ['a', 'b'],
      value: 'a',
      default: 'a',
      doc: 'Which.',
    });
    assert.equal(optionTooltip(which), "Which.\nenum: a, b\nThe manifest's default");
    // Saved, and the same as the default.
    for (const source of ['cache', 'cli'] as const) {
      assert.equal(
        optionTooltip({ ...which, source }),
        "Which.\nenum: a, b\nThe manifest's default, saved in build/options.toml",
      );
    }
    assert.equal(
      optionTooltip(option({ type: 'int', value: '2', default: '1', source: 'cache' })),
      'int\nChanged from the default 1, saved in build/options.toml',
    );
    assert.equal(
      optionTooltip(option({ value: 'x', default: '', source: 'cli' })),
      'string\nChanged from the default "", saved in build/options.toml',
    );
    assert.equal(
      optionTooltip(option({ type: 'bool', value: 'true', default: null, source: 'cache' })),
      'bool\nSaved in build/options.toml; the manifest has no default here',
    );
  });
});

describe('plain text', () => {
  it('draws no icon and makes no link', () => {
    const odd = 'a $(zap) $$(bug) [x](command:y) [z](https://e.example)';
    const made = plain(odd);
    assert.ok(!made.includes('$('), made);
    assert.ok(!made.includes(']('), made);
    assert.equal(made.replaceAll('\u200B', ''), odd);
    assert.equal(plain('a (b) $c [d]'), 'a (b) $c [d]');
  });
});
