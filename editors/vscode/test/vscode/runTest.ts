// Starts VS Code with the extension and runs index.ts inside it, once for each
// kind of workspace: a trusted one, a copy of examples/ alone, one with two
// folders and one that is not trusted.
import * as fs from 'node:fs';
import * as path from 'node:path';
import { runTests } from '@vscode/test-electron';
import { exe, forgeBin, remove, root, tempDir } from '../unit/support';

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

/**
 * A project with tests that fail, one that takes too long, two tables with a
 * program of one name, and a name that another starts with.
 */
const TO_TEST = `[workspace]
name = "totest"
version = "0.1.0"
c = "17"

[lib.greet]
sources = ["greet.c"]

[lib.greet.test.unit]
programs = ["unit/*.c"]
labels = ["unit"]

[lib.other]
sources = ["other.c"]

[lib.other.test.unit]
programs = ["other_unit/*.c"]

[test.slow]
sources = ["slow.c"]
timeout = "1s"
`;

const SLOW = `#ifdef _WIN32
#include <windows.h>
#define nap() Sleep(1000)
#else
#include <unistd.h>
#define nap() sleep(1)
#endif
int main(void) {
  for (;;) nap();
}
`;

/** Programs of \`TO_TEST\`: what each prints, and its exit code. */
const PROGRAMS: [string, string, number][] = [
  ['unit/pass', 'hello from pass', 0],
  ['unit/pass_more', 'and from pass_more', 0],
  ['unit/fail', 'this is why', 1],
  ['other_unit/pass', 'the other pass', 0],
];

function write(file: string, text: string): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
}

/** A workspace of two folders, so that the second can be removed. */
function folders(dir: string): void {
  write(path.join(dir, 'a', 'project.toml'), BROKEN);
  write(path.join(dir, 'b', 'closed', 'project.toml'), BROKEN);
  write(path.join(dir, 'b', 'open', 'project.toml'), BROKEN);
  write(
    path.join(dir, 'two.code-workspace'),
    JSON.stringify({ folders: [{ path: 'a' }, { path: 'b' }] }),
  );
}

/** A copy of examples/, which the tests may change. */
function examples(dir: string): void {
  fs.cpSync(path.join(root, '..', '..', 'examples'), dir, {
    recursive: true,
    filter: (source) => path.basename(source) !== 'build',
  });
}

/** `examples`, with projects of the tests' own, and manifests to pass over. */
function projects(dir: string): void {
  examples(dir);
  write(path.join(dir, 'options', 'project.toml'), OPTIONS);
  write(path.join(dir, 'options', 'main.c'), 'int main(void) { return 0; }\n');
  write(path.join(dir, 'to run (here)', 'project.toml'), TO_RUN);
  write(path.join(dir, 'to run (here)', 'main.c'), HELLO);
  write(path.join(dir, 'to run (here)', 'greet.c'), 'int greet(void) { return 0; }\n');
  write(path.join(dir, 'to run (here)', 'other.c'), 'int main(void) { return 0; }\n');
  write(path.join(dir, 'to test', 'project.toml'), TO_TEST);
  write(path.join(dir, 'to test', 'greet.c'), 'int greet(void) { return 0; }\n');
  write(path.join(dir, 'to test', 'other.c'), 'int other(void) { return 0; }\n');
  write(path.join(dir, 'to test', 'slow.c'), SLOW);
  for (const [name, text, code] of PROGRAMS) {
    write(
      path.join(dir, 'to test', `${name}.c`),
      `#include <stdio.h>\nint main(void) {\n  puts("${text}");\n  return ${code};\n}\n`,
    );
  }
  write(path.join(dir, 'c-library', 'build', 'project.toml'), BROKEN);
  write(path.join(dir, 'c-library', 'node_modules', 'x', 'project.toml'), BROKEN);
}

/**
 * A stand-in for cpptools, which is not installed for the tests: only the
 * setting that the extension reads and writes.
 */
function cpptools(dir: string): string {
  write(
    path.join(dir, 'package.json'),
    JSON.stringify({
      name: 'cpptools',
      publisher: 'ms-vscode',
      version: '0.0.0',
      engines: { vscode: '^1.0.0' },
      contributes: {
        configuration: {
          properties: {
            'C_Cpp.default.compileCommands': { type: 'string', default: '', scope: 'resource' },
          },
        },
      },
    }),
  );
  return dir;
}

async function main(): Promise<void> {
  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')) as {
    engines: { vscode: string };
  };
  const forge = forgeBin();
  const temp = tempDir();

  /**
   * `open` is a file of the workspace to open instead of its folder. With
   * `lsp`, forge-lsp is looked for as usual; else there is none, so that the
   * problems of a manifest are those of `forge metadata` alone.
   */
  async function suite(
    name: string,
    fill: (workspace: string) => void,
    { trust = false, open = '', lsp = false } = {},
  ) {
    const workspace = path.join(temp, name, 'workspace');
    const userData = path.join(temp, name, 'user-data');
    fill(workspace);
    write(
      path.join(userData, 'User', 'settings.json'),
      JSON.stringify({
        'forge.path': forge,
        ...(lsp ? {} : { 'forge.lspPath': path.join(temp, exe('no-forge-lsp')) }),
        'security.workspace.trust.startupPrompt': 'never',
        'telemetry.telemetryLevel': 'off',
        // So that the tests see the extension save.
        'task.saveBeforeRun': 'never',
      }),
    );
    await runTests({
      // The oldest VS Code that package.json allows.
      version: manifest.engines.vscode.replace('^', ''),
      extensionDevelopmentPath: [root, cpptools(path.join(temp, name, 'cpptools'))],
      extensionTestsPath: path.join(__dirname, 'index.js'),
      extensionTestsEnv: { FORGE_TEST_SUITE: name },
      enableWorkspaceTrust: trust,
      launchArgs: [
        path.join(workspace, open),
        `--user-data-dir=${userData}`,
        '--disable-extensions',
        // Nothing of the user's shell profile, on Linux and macOS.
        '--force-disable-user-env',
      ],
    });
  }

  try {
    await suite('trusted', projects);
    await suite('examples', examples);
    await suite('folders', folders, { open: 'two.code-workspace' });
    await suite(
      'untrusted',
      (workspace) => write(path.join(workspace, 'project.toml'), BROKEN),
      // One would be found, so that none running says something.
      { trust: true, lsp: true },
    );
  } finally {
    remove(temp);
  }
}

main().catch((error: unknown) => {
  console.error(error);
  process.exit(1);
});
