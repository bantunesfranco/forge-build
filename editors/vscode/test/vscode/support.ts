import * as assert from 'node:assert/strict';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';
import type { ProjectStore } from '../../src/projects';

export async function activate(): Promise<Api> {
  const extension = vscode.extensions.getExtension<Api>('bantunesfranco.forge-build');
  assert.ok(extension, 'extension not found');
  return extension.activate();
}

export function workspaceFile(...parts: string[]): vscode.Uri {
  const [folder] = vscode.workspace.workspaceFolders ?? [];
  assert.ok(folder, 'no workspace folder');
  return vscode.Uri.joinPath(folder.uri, ...parts);
}

/** Resolves once `condition` holds; the mocha timeout ends a wait that never does. */
export function until(store: ProjectStore, condition: () => boolean): Promise<void> {
  return new Promise((resolve) => {
    const listening = [store.onDidChange(check), vscode.languages.onDidChangeDiagnostics(check)];
    function check(): void {
      if (condition()) {
        for (const one of listening) {
          one.dispose();
        }
        resolve();
      }
    }
    check();
  });
}
