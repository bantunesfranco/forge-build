// Bundles the extension into dist/extension.js, and checks that
// THIRD-PARTY-NOTICES.txt has the licences of what is in it; --notices writes
// that file. With --tests=unit or --tests=vscode, builds that kind of test into
// out/ instead.
import { globSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { build } from 'esbuild';
import { notices } from './notices.mjs';

const NOTICES = 'THIRD-PARTY-NOTICES.txt';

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
  const { metafile } = await build({
    ...common,
    entryPoints: ['src/extension.ts'],
    outfile: 'dist/extension.js',
    // VS Code provides it at run time.
    external: ['vscode'],
    minify: production,
    sourcemap: !production,
    metafile: true,
  });
  const { text, titles } = notices(metafile);
  if (process.argv.includes('--notices')) {
    writeFileSync(NOTICES, text);
  } else {
    const written = readFileSync(NOTICES, 'utf8').replaceAll('\r\n', '\n');
    if (written !== text) {
      const missing = titles.filter((title) => !written.includes(`\n${title} (`));
      console.error(
        `${NOTICES} is not that of what the bundle holds` +
          `${missing.length ? `; it misses ${missing.join('; ')}` : ''}. Run \`pnpm run notices\`.`,
      );
      process.exitCode = 1;
    }
  }
}
