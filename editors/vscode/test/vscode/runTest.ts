// Starts VS Code with the extension and runs index.ts inside it: once in a
// trusted workspace and once in one that is not.
import * as fs from 'node:fs';
import * as path from 'node:path';
import { runTests } from '@vscode/test-electron';
import { forgeBin, remove, root, tempDir } from '../unit/support';

const BROKEN = '[workspace]\nname = 1\n';

/** An option of each type, with what a picker would read as icons and links. */
const OPTIONS = `[workspace]
name = "options"
version = "0.1.0"
c = "17"

[profile.tiny]
opt = "size"

[option.flag]
type = "bool"
default = false

[option.mode]
type = "enum"
values = ["$(zap)", "plain"]
default = "plain"
doc = "Say $(bug) [here](command:x)"

[option.text]
type = "string"
default = "x"
doc = "Say $(bug) [here](command:x)"

[option.count]
type = "int"
default = 1

[bin.tool]
sources = ["main.c"]
`;

/** A project to build and run, in a folder that needs quoting anywhere. */
const TO_RUN = `[workspace]
name = "torun"
version = "0.1.0"
c = "17"

[lib.greet]
sources = ["greet.c"]

[bin.hello]
sources = ["main.c"]
deps = ["greet"]

[bin.other]
sources = ["other.c"]
`;

/** It leaves a file behind, to show that it ran. */
const HELLO = `#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
int greet(void);
int main(void) {
  FILE *ran = fopen("ran.txt", "w");
  if (!ran) return 1;
  fclose(ran);
  return greet();
}
`;

function write(file: string, text: string): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
}

/**
 * A copy of examples/, which the tests may change, a project of their own, and
 * manifests to pass over.
 */
function examples(dir: string): void {
  fs.cpSync(path.join(root, '..', '..', 'examples'), dir, {
    recursive: true,
    filter: (source) => path.basename(source) !== 'build',
  });
  write(path.join(dir, 'options', 'project.toml'), OPTIONS);
  write(path.join(dir, 'options', 'main.c'), 'int main(void) { return 0; }\n');
  write(path.join(dir, 'to run (here)', 'project.toml'), TO_RUN);
  write(path.join(dir, 'to run (here)', 'main.c'), HELLO);
  write(path.join(dir, 'to run (here)', 'greet.c'), 'int greet(void) { return 0; }\n');
  write(path.join(dir, 'to run (here)', 'other.c'), 'int main(void) { return 0; }\n');
  write(path.join(dir, 'c-library', 'build', 'project.toml'), BROKEN);
  write(path.join(dir, 'c-library', 'node_modules', 'x', 'project.toml'), BROKEN);
}

async function main(): Promise<void> {
  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')) as {
    engines: { vscode: string };
  };
  const forge = forgeBin();
  const temp = tempDir();

  async function suite(name: string, fill: (workspace: string) => void, trust: boolean) {
    const workspace = path.join(temp, name, 'workspace');
    const userData = path.join(temp, name, 'user-data');
    fill(workspace);
    write(
      path.join(userData, 'User', 'settings.json'),
      JSON.stringify({
        'forge.path': forge,
        'security.workspace.trust.startupPrompt': 'never',
        'telemetry.telemetryLevel': 'off',
        // So that the tests see the extension save.
        'task.saveBeforeRun': 'never',
      }),
    );
    await runTests({
      // The oldest VS Code that package.json allows.
      version: manifest.engines.vscode.replace('^', ''),
      extensionDevelopmentPath: root,
      extensionTestsPath: path.join(__dirname, 'index.js'),
      extensionTestsEnv: { FORGE_TEST_SUITE: name },
      enableWorkspaceTrust: trust,
      launchArgs: [workspace, `--user-data-dir=${userData}`, '--disable-extensions'],
    });
  }

  try {
    await suite('trusted', examples, false);
    await suite(
      'untrusted',
      (workspace) => write(path.join(workspace, 'project.toml'), BROKEN),
      true,
    );
  } finally {
    remove(temp);
  }
}

main().catch((error: unknown) => {
  console.error(error);
  process.exit(1);
});
