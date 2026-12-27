import * as assert from 'node:assert/strict';
import * as vscode from 'vscode';
import type { Api } from '../../src/extension';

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
