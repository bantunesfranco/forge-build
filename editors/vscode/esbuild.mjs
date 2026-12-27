// Bundles the extension into dist/extension.js. With --tests, builds the tests
// into out/ instead.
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

if (process.argv.includes('--tests')) {
  // A deleted test must not keep running from an earlier build.
  rmSync('out', { recursive: true, force: true });
  await build({
    ...common,
    entryPoints: globSync('test/**/*.ts'),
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
