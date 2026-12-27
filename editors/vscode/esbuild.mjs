// Bundles the extension into dist/extension.js. With --tests=unit or
// --tests=vscode, builds that kind of test into out/ instead.
import { globSync, rmSync } from 'node:fs';
import { build } from 'esbuild';

const common = {
  bundle: true,
  platform: 'node',
  format: 'cjs',
  // The Node.js of the oldest VS Code that package.json allows.
  target: 'node20',
  logLevel: 'warning',
};

// Each kind has its own folders, so that both can run at once.
const TESTS = { unit: ['unit', 'grammar'], vscode: ['vscode'] };

const tests = process.argv.find((arg) => arg.startsWith('--tests='));
if (tests) {
  const folders = TESTS[tests.slice('--tests='.length)];
  // A deleted test must not keep running from an earlier build.
  for (const folder of folders) {
    rmSync(`out/${folder}`, { recursive: true, force: true });
  }
  await build({
    ...common,
    entryPoints: folders.flatMap((folder) => globSync(`test/${folder}/**/*.ts`)),
    outbase: 'test',
    outdir: 'out',
    // Tests load their dependencies from node_modules.
    packages: 'external',
  });
} else {
  const production = process.argv.includes('--production');
  await build({
    ...common,
    entryPoints: ['src/extension.ts'],
    outfile: 'dist/extension.js',
    // VS Code provides it at run time.
    external: ['vscode'],
    minify: production,
    sourcemap: !production,
  });
}
