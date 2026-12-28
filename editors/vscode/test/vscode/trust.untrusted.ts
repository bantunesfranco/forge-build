import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as vscode from 'vscode';
import { activate, workspaceFile } from './support';

describe('an untrusted workspace', () => {
  it('starts no forge', async () => {
    assert.equal(vscode.workspace.isTrusted, false);
    const { store, sidebar, builds, testing, languageServer } = await activate();
    const manifest = workspaceFile('project.toml');
    await vscode.workspace.openTextDocument(manifest);
    // A trusted one would have an error here, once this resolves.
    await store.refresh();
    await store.load(manifest.fsPath);
    assert.deepEqual(store.manifests, [manifest.fsPath]);
    assert.equal(store.current?.problem, undefined);
    assert.deepEqual(vscode.languages.getDiagnostics(manifest), []);
    // No rows, so VS Code shows the welcome text about trust.
    assert.deepEqual(await sidebar.getChildren(), []);
    // Nothing builds or runs. VS Code itself would ask for trust before it
    // listed or started a task, so none may be asked of it.
    assert.equal(await builds.build({ manifest: manifest.fsPath }), false);
    await builds.run({ manifest: manifest.fsPath, name: 'anything' });
    assert.deepEqual(vscode.tasks.taskExecutions, []);
    // No tests, and running none asks nothing of forge.
    assert.equal(testing.controller.items.size, 0);
    const stop = new vscode.CancellationTokenSource();
    await testing.profile.runHandler(new vscode.TestRunRequest(), stop.token);
    assert.deepEqual(vscode.languages.getDiagnostics(manifest), []);
    // No language server, also when asked for.
    await vscode.commands.executeCommand('forge.restartLanguageServer');
    assert.equal(languageServer.running, undefined);
    // Nor do the other commands of forge.
    const source = workspaceFile('main.c');
    await vscode.commands.executeCommand('forge.explain', source);
    await vscode.commands.executeCommand('forge.updateCompletion');
    await vscode.commands.executeCommand('forge.clean');
    const tabs = vscode.window.tabGroups.all.flatMap((group) => group.tabs);
    const explained = tabs.filter(
      ({ input }) =>
        input instanceof vscode.TabInputText && input.uri.scheme === 'forge-explain',
    );
    assert.deepEqual(explained, []);
    assert.equal(fs.existsSync(workspaceFile('build').fsPath), false);
  });
});
