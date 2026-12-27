import * as assert from 'node:assert/strict';
import { setTimeout } from 'node:timers/promises';
import * as vscode from 'vscode';

describe('extension', () => {
  it('gives project.toml the language forge-manifest and activates', async () => {
    const [folder] = vscode.workspace.workspaceFolders ?? [];
    assert.ok(folder, 'no workspace folder');
    const document = await vscode.workspace.openTextDocument(
      vscode.Uri.joinPath(folder.uri, 'c-library', 'project.toml'),
    );
    assert.equal(document.languageId, 'forge-manifest');

    const extension = vscode.extensions.getExtension('bantunesfranco.forge-build');
    assert.ok(extension, 'extension not found');
    // Opening the file activates it, a moment later. The mocha timeout ends a
    // wait that never does.
    while (!extension.isActive) {
      await setTimeout(50);
    }
  });
});
