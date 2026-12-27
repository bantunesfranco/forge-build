import * as assert from 'node:assert/strict';
import type { ProjectOption } from '../../src/metadata';
import { checkInput, optionChoices, optionTooltip } from '../../src/options';
import { plain } from '../../src/text';

const option = (more: Partial<ProjectOption>): ProjectOption => ({
  name: 'o',
  type: 'string',
  values: [],
  value: '',
  source: 'default',
  doc: null,
  line: null,
  ...more,
});

describe('options', () => {
  it('picks a bool from true and false, marking the value', () => {
    assert.deepEqual(optionChoices(option({ type: 'bool', value: 'false' })), [
      { label: 'true', value: 'true', current: false },
      { label: 'false', value: 'false', description: 'current', current: true },
    ]);
  });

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

  it('has a string or an int typed', () => {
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
    assert.equal(
      optionTooltip(option({ type: 'enum', values: ['a', 'b'], value: 'a', doc: 'Which.' })),
      "Which.\nenum: a, b\nThe manifest's default",
    );
    assert.equal(
      optionTooltip(option({ type: 'int', source: 'cache' })),
      'int\nSaved in build/options.toml',
    );
    assert.equal(
      optionTooltip(option({ type: 'bool', source: 'cli' })),
      'bool\nSaved in build/options.toml',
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
