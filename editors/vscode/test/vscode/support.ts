import * as assert from 'node:assert/strict';
import { setTimeout } from 'node:timers/promises';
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

/** Why tests that compile are skipped, if they are. */
let noCompiler: string | undefined;

/** Skips a test that needs a compiler on a Windows without Visual Studio. */
export async function compiles(test: Mocha.Context, api: Api): Promise<void> {
  const compiler = api.store.lastGood?.platform.compiler;
  assert.ok(compiler);
  try {
    await api.builds.host.environment(compiler);
  } catch (error) {
    // By its message: the extension's bundle has error classes of its own.
    if (!(error instanceof Error && /No Visual Studio/.test(error.message))) {
      throw error;
    }
    noCompiler = error.message;
  }
  if (noCompiler) {
    console.log(`      skipped: ${noCompiler}`);
    test.skip();
  }
}

/** Holds the project's lock, as a build would, until stopped or released. */
export function hold(api: Api, manifest: string) {
  let release!: () => void;
  let stopped = false;
  const done = api.builds.operations.run(
    manifest,
    { what: 'a build', confirm: () => Promise.resolve(false) },
    (token) =>
      new Promise<void>((resolve) => {
        release = resolve;
        token.onCancellationRequested(() => {
          stopped = true;
          resolve();
        });
      }),
  );
  return { done, release: () => release(), stopped: () => stopped };
}

export function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** Resolves once `condition` holds; the mocha timeout ends a wait that never does. */
export async function eventually(condition: () => boolean): Promise<void> {
  while (!condition()) {
    await setTimeout(50);
  }
}

/** It says which process it is, and runs until it is stopped. */
export const FOREVER = `#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#ifdef _WIN32
#include <process.h>
#include <windows.h>
#define getpid _getpid
#define nap() Sleep(1000)
#else
#include <unistd.h>
#define nap() sleep(1)
#endif
int main(void) {
  FILE *pid = fopen("pid.tmp", "w");
  if (!pid) return 1;
  fprintf(pid, "%d", (int)getpid());
  fclose(pid);
  if (rename("pid.tmp", "pid.txt")) return 1;
  for (;;) nap();
}
`;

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
