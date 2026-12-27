// The entry point inside VS Code: runs every *.test.js next to it in the
// trusted workspace, and in another one every *.<its name>.js.
import * as fs from 'node:fs';
import * as path from 'node:path';
import Mocha from 'mocha';

export async function run(): Promise<void> {
  const mocha = new Mocha({ color: true, timeout: 30_000 });
  const name = process.env.FORGE_TEST_SUITE ?? 'trusted';
  const suite = name === 'trusted' ? '.test.js' : `.${name}.js`;
  for (const file of fs.readdirSync(__dirname)) {
    if (file.endsWith(suite)) {
      mocha.addFile(path.join(__dirname, file));
    }
  }
  await new Promise<void>((resolve, reject) => {
    mocha.run((failures) => {
      if (failures === 0) {
        resolve();
      } else {
        reject(new Error(`${failures} test(s) failed`));
      }
    });
  });
}
