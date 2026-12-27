import * as assert from 'node:assert/strict';
import * as vscode from 'vscode';
import { activate, until } from './support';

describe('a folder that is removed from the workspace', () => {
  it('takes its problems along, but for the errors of an open manifest', async () => {
    const { store, builds } = await activate();
    const [, removed] = vscode.workspace.workspaceFolders ?? [];
    assert.ok(removed, 'no second folder');
    const file = (...parts: string[]) => vscode.Uri.joinPath(removed.uri, ...parts);
    const closed = file('closed', 'project.toml');
    const open = file('open', 'project.toml');
    const sources = [file('closed', 'main.c'), file('open', 'main.c')];
    const sourcesOf = (uri: vscode.Uri) => vscode.languages.getDiagnostics(uri).length;

    await vscode.window.showTextDocument(open);
    await store.refresh();
    for (const [manifest, source] of [
      [closed, sources[0]],
      [open, sources[1]],
    ]) {
      await store.load(manifest.fsPath);
      // As a build of it would.
      builds.publish(manifest.fsPath, [
        {
          file: source.fsPath,
          line: 1,
          column: null,
          severity: 'error',
          message: 'no',
          related: [],
        },
      ]);
    }
    await until(store, () => sourcesOf(closed) === 1 && sourcesOf(open) === 1);
    assert.deepEqual(sources.map(sourcesOf), [1, 1]);

    assert.ok(vscode.workspace.updateWorkspaceFolders(1, 1));
    await until(store, () => sourcesOf(closed) === 0 && sources.every((one) => !sourcesOf(one)));
    await store.refresh();
    assert.equal(sourcesOf(closed), 0);
    const [error, ...more] = vscode.languages.getDiagnostics(open);
    assert.deepEqual(more, []);
    assert.equal(error.source, 'forge');
    assert.ok(!store.manifests.includes(open.fsPath));

    // Outside the workspace it is of interest only while it is open.
    const tabs = vscode.window.tabGroups.all
      .flatMap((group) => group.tabs)
      .filter(
        ({ input }) =>
          input instanceof vscode.TabInputText && input.uri.fsPath === open.fsPath,
      );
    await vscode.window.tabGroups.close(tabs);
    await until(store, () => !vscode.languages.getDiagnostics(open).length);
    await store.refresh();
    assert.deepEqual(vscode.languages.getDiagnostics(open), []);
    assert.ok(!store.known.includes(open.fsPath));

    // VS Code may still have the document, and says nothing of opening it.
    await vscode.window.showTextDocument(open);
    await until(store, () => vscode.languages.getDiagnostics(open).length === 1);
  });
});
