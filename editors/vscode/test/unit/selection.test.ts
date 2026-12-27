import * as assert from 'node:assert/strict';
import type { Project } from '../../src/metadata';
import {
  profileChoices,
  programChoices,
  programToRun,
  projectChoices,
  selection,
  statusTexts,
  targetChoices,
} from '../../src/selection';
import { error, loaded, project, storeOf } from './support';

const A = '/w/a/project.toml';
const B = '/w/b/project.toml';

const PROJECT: Project = project('demo', {
  profiles: ['debug', 'release', 'tiny'],
  // In the order of the manifest; the picker has the libraries first.
  targets: [
    { name: 'app', kind: 'bin', line: 1 },
    { name: 'core', kind: 'static', line: 2 },
    { name: 'hdr', kind: 'interface', line: 3 },
  ],
});

describe('selection', () => {
  it('is debug and all until something is chosen', async () => {
    const { store } = await storeOf({ [A]: loaded(PROJECT) });
    assert.deepEqual(selection(store.state(A)), { profile: 'debug', target: null });
    // Also before forge has answered.
    assert.deepEqual(selection(store.state(B)), { profile: 'debug', target: null });
  });

  it('shows the profile forge reports', async () => {
    const { store } = await storeOf({ [A]: loaded({ ...PROJECT, profile: 'tiny' }) });
    assert.equal(selection(store.state(A)).profile, 'tiny');
  });

  it('falls back to all for a target that is gone, and keeps it while broken', async () => {
    const answers = { [A]: loaded(PROJECT) };
    const { store } = await storeOf(answers);
    await store.setTarget(A, 'core');
    assert.equal(selection(store.state(A)).target, 'core');

    answers[A] = loaded(null, [error('broken')]);
    await store.load(A);
    assert.equal(selection(store.state(A)).target, 'core');

    answers[A] = loaded({ ...PROJECT, targets: PROJECT.targets.slice(0, 1) });
    await store.load(A);
    assert.equal(selection(store.state(A)).target, null);

    await store.setTarget(A, null);
    answers[A] = loaded(PROJECT);
    await store.load(A);
    assert.equal(selection(store.state(A)).target, null);
  });

  it('offers the profiles of the manifest, marking the current one', async () => {
    const { store } = await storeOf({ [A]: loaded(PROJECT) });
    assert.deepEqual(profileChoices(store.state(A)), [
      { label: 'debug', value: 'debug', description: 'current', current: true },
      { label: 'release', value: 'release', current: false },
      { label: 'tiny', value: 'tiny', current: false },
    ]);
  });

  it('offers all, then the libraries, then the programs', async () => {
    const { store } = await storeOf({ [A]: loaded(PROJECT) });
    await store.setTarget(A, 'hdr');
    assert.deepEqual(targetChoices(store.state(A)), [
      { label: 'all', value: null, current: false },
      { label: 'core', value: 'core', description: 'library', current: false },
      { label: 'hdr', value: 'hdr', description: 'header-only library, current', current: true },
      { label: 'app', value: 'app', description: 'program', current: false },
    ]);
  });

  it('offers the projects, by name once forge has given one', async () => {
    const named = project('a $(zap) [x](command:y)');
    const { store } = await storeOf({ [A]: loaded(named), [B]: loaded(PROJECT) });
    const [first, second] = projectChoices(store, (manifest) => manifest.slice('/w/'.length));
    assert.deepEqual(second, {
      label: 'b',
      value: B,
      description: 'b/project.toml',
      current: false,
    });
    assert.equal(first.value, A);
    assert.equal(first.current, true);
    assert.equal(first.description, 'a/project.toml, current');
    // A picker would draw an icon for `$(zap)`.
    assert.ok(!first.label.includes('$('), first.label);
    assert.equal(first.label.replaceAll('\u200B', ''), 'a $(zap) [x](command:y)');
  });

  it('runs the chosen program, else the only one, else one to be asked for', async () => {
    const two = {
      ...PROJECT,
      targets: [...PROJECT.targets, { name: 'tool', kind: 'bin' as const, line: 4 }],
    };
    const { store } = await storeOf({ [A]: loaded(PROJECT), [B]: loaded(two) });
    // Only the current project is loaded by itself.
    await store.load(B);
    assert.equal(programToRun(store.state(A)), 'app');
    // A chosen library does not change which program there is to run.
    await store.setTarget(A, 'core');
    assert.equal(programToRun(store.state(A)), 'app');
    assert.equal(programToRun(store.state(B)), undefined);
    await store.setTarget(B, 'core');
    assert.equal(programToRun(store.state(B)), undefined);
    await store.setTarget(B, 'tool');
    assert.equal(programToRun(store.state(B)), 'tool');
    assert.deepEqual(
      programChoices(store.state(B)).map(({ label, value, current }) => [label, value, current]),
      [
        ['app', 'app', false],
        ['tool', 'tool', true],
      ],
    );
  });

  it('writes the status bar texts, names as plain text', () => {
    assert.deepEqual(statusTexts({ profile: 'release', target: 'core' }), {
      profile: 'Forge: release',
      target: '$(target) core',
    });
    assert.equal(statusTexts({ profile: 'debug', target: null }).target, '$(target) all');
    const odd = statusTexts({ profile: '$(zap)', target: '$(bug)' });
    assert.ok(!odd.profile.includes('$('));
    assert.ok(!odd.target.slice('$(target)'.length).includes('$('));
  });
});
