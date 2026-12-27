// Tokenizes text with the grammar, the way VS Code does.
import * as fs from 'node:fs';
import * as path from 'node:path';
import * as oniguruma from 'vscode-oniguruma';
import { INITIAL, Registry, parseRawGrammar, type IGrammar } from 'vscode-textmate';

// This runs from out/grammar/.
export const root = path.resolve(__dirname, '..', '..');

export interface Token {
  text: string;
  /** Outermost first, without the scope of the whole file. */
  scopes: string[];
}

export interface Line {
  text: string;
  /** Blank stretches are left out. */
  tokens: Token[];
}

interface Manifest {
  contributes: { grammars: { scopeName: string; path: string }[] };
}

async function load(): Promise<IGrammar> {
  // The grammar is the one package.json gives VS Code.
  const manifest = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')) as Manifest;
  const [contribution] = manifest.contributes.grammars;
  const file = path.join(root, contribution.path);
  await oniguruma.loadWASM(
    fs.readFileSync(require.resolve('vscode-oniguruma/release/onig.wasm')),
  );
  const registry = new Registry({
    onigLib: Promise.resolve({
      createOnigScanner: (patterns) => new oniguruma.OnigScanner(patterns),
      createOnigString: (text) => new oniguruma.OnigString(text),
    }),
    loadGrammar: (scopeName) =>
      Promise.resolve(
        scopeName === contribution.scopeName
          ? parseRawGrammar(fs.readFileSync(file, 'utf8'), file)
          : null,
      ),
  });
  const grammar = await registry.loadGrammar(contribution.scopeName);
  if (!grammar) {
    throw new Error(`no grammar for ${contribution.scopeName}`);
  }
  return grammar;
}

let loading: Promise<IGrammar> | undefined;

/** Splits on LF and CRLF, so results do not depend on git's line endings. */
export async function tokenize(source: string): Promise<Line[]> {
  const grammar = await (loading ??= load());
  let stack = INITIAL;
  return source.split(/\r?\n/).map((text) => {
    const result = grammar.tokenizeLine(text, stack);
    stack = result.ruleStack;
    const tokens = result.tokens
      .map((token) => ({
        text: text.slice(token.startIndex, token.endIndex).trim(),
        scopes: token.scopes.slice(1),
      }))
      .filter((token) => token.text !== '');
    return { text, tokens };
  });
}
