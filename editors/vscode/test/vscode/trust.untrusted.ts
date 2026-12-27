import * as assert from 'node:assert/strict';
import * as vscode from 'vscode';
import { activate, workspaceFile } from './support';

describe('an untrusted workspace', () => {
  it('starts no forge', async () => {
    assert.equal(vscode.workspace.isTrusted, false);
    const { store } = await activate();
    const manifest = workspaceFile('project.toml');
    await vscode.workspace.openTextDocument(manifest);
    // A trusted one would have an error here, once this resolves.
    await store.refresh();
    await store.load(manifest.fsPath);
    assert.deepEqual(store.manifests, [manifest.fsPath]);
    assert.equal(store.current?.problem, undefined);
    assert.deepEqual(vscode.languages.getDiagnostics(manifest), []);
  });
});
