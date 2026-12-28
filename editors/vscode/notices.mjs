// The licences of the code of others in the bundle, for
// THIRD-PARTY-NOTICES.txt: of each package that esbuild took something from,
// and of those that such a package was built with.
import { existsSync, readFileSync, readdirSync, realpathSync } from 'node:fs';
import { dirname, join } from 'node:path';

const LICENCE = /^(licen[sc]e|copying|notice|thirdpartynotices)/i;
/** The folder and name of the package that a file under node_modules is of. */
const PACKAGE = /^(.*node_modules\/)((?:@[^/]+\/)?[^/]+)\//;
const RULE = '-'.repeat(80);

const read = (file) => readFileSync(file, 'utf8').replaceAll('\r\n', '\n');
const manifest = (folder) => JSON.parse(read(join(folder, 'package.json')));

/** Where `name` is, as `from` would get it. */
function locate(name, from) {
  for (let folder = from; ; folder = dirname(folder)) {
    const there = join(folder, 'node_modules', name);
    if (existsSync(join(there, 'package.json'))) {
      return realpathSync(there);
    }
    if (dirname(folder) === folder) {
      return undefined;
    }
  }
}

/** The folder of `name` among what `from` depends on. */
function dependency(name, from) {
  const queue = [realpathSync(from)];
  const seen = new Set(queue);
  for (const folder of queue) {
    for (const one of Object.keys(manifest(folder).dependencies ?? {})) {
      const there = locate(one, folder);
      if (there && one === name) {
        return there;
      }
      if (there && !seen.has(there)) {
        seen.add(there);
        queue.push(there);
      }
    }
  }
  throw new Error(`no licence: ${name} is built into ${from}, which does not depend on it`);
}

function section(folder, title) {
  const files = readdirSync(folder)
    .filter((file) => LICENCE.test(file))
    .sort();
  if (files.length === 0) {
    throw new Error(`no licence file in ${folder}`);
  }
  const texts = files.map((file) => read(join(folder, file)).trim());
  return [RULE, `${title} (${manifest(folder).license})`, RULE, '', texts.join('\n\n')].join('\n');
}

/**
 * The bundled packages of an esbuild `metafile`, as the titles and folders of
 * their sections.
 */
function bundled({ inputs }) {
  const found = new Map();
  const built = [];
  for (const file of Object.keys(inputs)) {
    const match = PACKAGE.exec(file);
    if (!match) {
      continue;
    }
    const folder = match[1] + match[2];
    const { name, version } = manifest(folder);
    found.set(`${name} ${version}`, folder);
    // A package can come with others built into its files, which its source map
    // names and esbuild cannot see.
    if (existsSync(`${file}.map`)) {
      for (const source of JSON.parse(read(`${file}.map`)).sources) {
        const inside = PACKAGE.exec(source);
        if (inside) {
          built.push([inside[2], folder, `${name} ${version}`]);
        }
      }
    }
  }
  for (const [name, folder, host] of built) {
    found.set(`${name}, built into ${host}`, dependency(name, folder));
  }
  return [...found].sort(([a], [b]) => (a < b ? -1 : 1));
}

/** What THIRD-PARTY-NOTICES.txt has to say, and the packages it is about. */
export function notices(metafile) {
  const packages = bundled(metafile);
  const text = [
    'THIRD-PARTY NOTICES',
    '',
    "The Forge extension's dist/extension.js holds code of the packages below, under",
    'the licences that follow. Written by `pnpm run notices`.',
    '',
    ...packages.map(([title, folder]) => `${section(folder, title)}\n`),
  ].join('\n');
  return { text, titles: packages.map(([title]) => title) };
}
