// The Testing panel: the items of testTree.ts in a TestController, and its
// runs, which testRun.ts makes.
import * as vscode from 'vscode';
import { Stopper } from './operations';
import type { ProjectStore } from './projects';
import type { Builds } from './tasks';
import { oneLine, plain } from './text';
import { selectedPrograms, testProject, type TestRef, type TestReport } from './testRun';
import { testId, testTree, type TestNode } from './testTree';

export interface Testing {
  controller: vscode.TestController;
  /** The one that runs tests. */
  profile: vscode.TestRunProfile;
}

export interface TestingParts {
  store: ProjectStore;
  builds: Builds;
}

export function showTesting(
  context: vscode.ExtensionContext,
  { store, builds }: TestingParts,
): Testing {
  // The id is what `@forge:label` in the filter names.
  const controller = vscode.tests.createTestController('forge', 'Forge');
  /** What each item was made of, also items that are gone. */
  const nodes = new WeakMap<vscode.TestItem, TestNode>();
  /** The items of the programs shown now, by id. */
  const programs = new Map<string, vscode.TestItem>();

  /** Makes `items` those of `wanted`, keeping the ones that stay. */
  function sync(items: vscode.TestItemCollection, wanted: readonly TestNode[]): void {
    const ids = new Set(wanted.map(({ id }) => id));
    for (const id of [...items].map(([id]) => id)) {
      if (!ids.has(id)) {
        items.delete(id);
      }
    }
    for (const node of wanted) {
      const uri = vscode.Uri.file(node.file);
      const label = plain(oneLine(node.label));
      let item = items.get(node.id);
      // An item's file cannot change; a new one with its id keeps the results.
      if (!item || item.uri?.toString() !== uri.toString()) {
        item = controller.createTestItem(node.id, label, uri);
        items.add(item);
      }
      item.label = label;
      const line = (node.line ?? 1) - 1;
      item.range = new vscode.Range(line, 0, line, 0);
      item.tags = node.tags.map((tag) => new vscode.TestTag(tag));
      nodes.set(item, node);
      if (node.kind === 'program') {
        programs.set(node.id, item);
      }
      sync(item.children, node.children);
    }
  }

  function update(): void {
    programs.clear();
    sync(controller.items, testTree(store));
  }

  const refs = (items: readonly vscode.TestItem[]): TestRef[] =>
    items.flatMap((item) => {
      const node = nodes.get(item);
      return node ? [{ kind: node.kind, name: node.name }] : [];
    });

  async function runTests(
    request: vscode.TestRunRequest,
    token: vscode.CancellationToken,
  ): Promise<void> {
    const testRun = controller.createTestRun(request);
    const stop = new Stopper();
    const listening = [token, testRun.token].map((one) => {
      if (one.isCancellationRequested) {
        stop.cancel();
      }
      return one.onCancellationRequested(() => stop.cancel());
    });
    try {
      const state = store.current;
      // Else there are no items, and forge is not to be started.
      if (!store.trusted || !state?.lastGood) {
        return;
      }
      const { manifest } = state;
      const include = request.include && refs(request.include);
      const exclude = refs(request.exclude ?? []);
      const shown = selectedPrograms(state.lastGood.tests, include, exclude);
      // The view may show another project before the run ends.
      const before = new Map(programs);
      const itemOf = (name: string) => {
        const id = testId(manifest, 'program', name);
        return programs.get(id) ?? before.get(id);
      };
      const on = (name: string, say: (item: vscode.TestItem) => void) => {
        const item = itemOf(name);
        if (item) {
          say(item);
        }
      };
      // A string is shown as it is written, Markdown would not be.
      const message = (text: string) => new vscode.TestMessage(text);
      const report: TestReport = {
        enqueued: (name) => on(name, (item) => testRun.enqueued(item)),
        started: (name) => on(name, (item) => testRun.started(item)),
        passed: (name, ms) => on(name, (item) => testRun.passed(item, ms)),
        failed: (name, text, ms) =>
          on(name, (item) => testRun.failed(item, message(text), ms)),
        errored: (name, text) => on(name, (item) => testRun.errored(item, message(text))),
        output: (text, name) =>
          testRun.appendOutput(
            text,
            undefined,
            name === undefined ? undefined : itemOf(name),
          ),
        problems: (all) => builds.publish(manifest, all),
        explain: (error) => builds.report(error),
      };
      await builds.operations.run(
        manifest,
        { what: 'a test run', confirm: builds.confirmStop(manifest), token: stop },
        (running) =>
          testProject(builds.host, manifest, { include, exclude, shown }, report, running),
      );
    } finally {
      for (const one of listening) {
        one.dispose();
      }
      testRun.end();
    }
  }

  const profile = controller.createRunProfile(
    'Run',
    vscode.TestRunProfileKind.Run,
    runTests,
    true,
  );
  context.subscriptions.push(controller, store.onDidChange(update));
  update();
  return { controller, profile };
}
