import * as assert from 'node:assert/strict';
import { Operations, Stopper, type StopToken } from '../../src/operations';
import { deferred, type Deferred } from './support';

/** Lets every promise that can go on do so. */
const settle = () => new Promise<void>((done) => setImmediate(done));

/** A task that runs until the test ends it, and says what happened to it. */
function task(value = 0) {
  const end: Deferred<number> = deferred<number>();
  const state = { started: false, stopped: false };
  return {
    state,
    end: () => end.resolve(value),
    run: (token: StopToken) => {
      state.started = true;
      token.onCancellationRequested(() => (state.stopped = true));
      return end.promise;
    },
  };
}

/** A question that the test answers. */
function question() {
  const asked: { running: string; answer: (stop: boolean) => void }[] = [];
  return {
    asked,
    confirm: (running: string) =>
      new Promise<boolean>((answer) => asked.push({ running, answer })),
  };
}

const never = () => Promise.reject(new Error('asked'));

describe('operations', () => {
  it('runs one and gives its result, and the next one after it without asking', async () => {
    const operations = new Operations();
    const run = () => operations.run('a', { what: 'a build', confirm: never }, () => Promise.resolve(7));
    assert.equal(await run(), 7);
    assert.equal(await run(), 7);
  });

  it('asks before a second one, and on no leaves the first alone', async () => {
    const operations = new Operations();
    const ui = question();
    const [first, second] = [task(1), task(2)];
    const one = operations.run('a', { what: 'a build', confirm: never }, first.run);
    const two = operations.run('a', { what: 'a test run', confirm: ui.confirm }, second.run);
    await settle();
    assert.deepEqual(
      ui.asked.map(({ running }) => running),
      ['a build'],
    );
    ui.asked[0].answer(false);
    assert.equal(await two, undefined);
    assert.deepEqual([first.state.stopped, second.state.started], [false, false]);
    first.end();
    assert.equal(await one, 1);
  });

  it('on yes stops the first, and starts the second once the first has ended', async () => {
    const operations = new Operations();
    const ui = question();
    const [first, second] = [task(1), task(2)];
    const one = operations.run('a', { what: 'a build', confirm: never }, first.run);
    const two = operations.run('a', { what: 'a build', confirm: ui.confirm }, second.run);
    await settle();
    ui.asked[0].answer(true);
    await settle();
    assert.deepEqual([first.state.stopped, second.state.started], [true, false]);
    first.end();
    await settle();
    assert.equal(second.state.started, true);
    second.end();
    assert.deepEqual([await one, await two], [1, 2]);
  });

  it('does not let one project hold up another', async () => {
    const operations = new Operations();
    const [first, second] = [task(1), task(2)];
    const one = operations.run('a', { what: 'a build', confirm: never }, first.run);
    const two = operations.run('b', { what: 'a build', confirm: never }, second.run);
    assert.deepEqual([first.state.started, second.state.started], [true, true]);
    first.end();
    second.end();
    assert.deepEqual([await one, await two], [1, 2]);
  });

  it('is free again after a task that failed to start', async () => {
    const operations = new Operations();
    const failing = () => {
      throw new Error('no forge');
    };
    await assert.rejects(
      operations.run('a', { what: 'a build', confirm: never }, failing),
      /no forge/,
    );
    await assert.rejects(
      operations.run('a', { what: 'a build', confirm: never }, () =>
        Promise.reject(new Error('later')),
      ),
      /later/,
    );
    assert.equal(
      await operations.run('a', { what: 'a build', confirm: never }, () => Promise.resolve(3)),
      3,
    );
  });

  it('stops a task through the token of its request', async () => {
    const operations = new Operations();
    const token = new Stopper();
    const first = task(130);
    const one = operations.run('a', { what: 'a build', confirm: never, token }, first.run);
    token.cancel();
    assert.equal(first.state.stopped, true);
    first.end();
    assert.equal(await one, 130);
  });

  it('does not start what was stopped while it waited', async () => {
    const operations = new Operations();
    const ui = question();
    const token = new Stopper();
    const [first, second] = [task(), task()];
    const one = operations.run('a', { what: 'a build', confirm: never }, first.run);
    const two = operations.run('a', { what: 'b', confirm: ui.confirm, token }, second.run);
    await settle();
    token.cancel();
    // It does not wait for an answer that it no longer needs.
    assert.equal(await two, undefined);
    ui.asked[0].answer(true);
    await settle();
    assert.deepEqual([first.state.stopped, second.state.started], [false, false]);
    first.end();
    await one;

    token.cancel();
    assert.equal(
      await operations.run('a', { what: 'b', confirm: never, token }, second.run),
      undefined,
    );
    assert.equal(second.state.started, false);
  });

  it('does not ask about one that is already stopping', async () => {
    const operations = new Operations();
    const token = new Stopper();
    const [first, second] = [task(1), task(2)];
    const one = operations.run('a', { what: 'a build', confirm: never, token }, first.run);
    token.cancel();
    const two = operations.run('a', { what: 'a build', confirm: never }, second.run);
    await settle();
    assert.equal(second.state.started, false);
    first.end();
    await settle();
    second.end();
    assert.deepEqual([await one, await two], [1, 2]);
  });

  it('asks again about what took the place of the one it asked about', async () => {
    const operations = new Operations();
    const [ui, other] = [question(), question()];
    const [first, second, third] = [task(1), task(2), task(3)];
    const one = operations.run('a', { what: 'the first', confirm: never }, first.run);
    const two = operations.run('a', { what: 'the second', confirm: ui.confirm }, second.run);
    const three = operations.run('a', { what: 'the third', confirm: other.confirm }, third.run);
    await settle();
    ui.asked[0].answer(true);
    other.asked[0].answer(true);
    await settle();
    first.end();
    await settle();
    assert.equal(second.state.started, true);
    assert.deepEqual(
      other.asked.map(({ running }) => running),
      ['the first', 'the second'],
    );
    other.asked[1].answer(false);
    second.end();
    assert.deepEqual([await one, await two, await three], [1, 2, undefined]);
  });

  describe('a stopper', () => {
    it('tells its listeners once, and one that is late at once', () => {
      const stopper = new Stopper();
      let told = 0;
      let not = 0;
      stopper.onCancellationRequested(() => told++);
      stopper.onCancellationRequested(() => not++).dispose();
      stopper.cancel();
      stopper.cancel();
      assert.deepEqual([stopper.isCancellationRequested, told, not], [true, 1, 0]);
      stopper.onCancellationRequested(() => told++);
      assert.equal(told, 2);
    });
  });
});
