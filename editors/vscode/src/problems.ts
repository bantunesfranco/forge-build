// What of forge's diagnostics is shown in a manifest beside what forge-lsp says
// there, and where. Needs nothing of VS Code.
import * as path from 'node:path';
import type { Diagnostic } from './metadata';

export interface Underline {
  /** From 0, as VS Code counts. */
  line: number;
  start: number;
  end: number;
  severity: Diagnostic['severity'];
  message: string;
}

/**
 * The whole line of each diagnostic, without the space around it: forge knows
 * no columns. `text` is the manifest.
 */
export function underlines(text: string, diagnostics: readonly Diagnostic[]): Underline[] {
  // VS Code does not count a byte order mark as a column.
  const lines = text.replace(/^\uFEFF/, '').split('\n');
  return diagnostics.map(({ severity, message, line }) => {
    // Forge counts from 1, and gives no line for what is about no place.
    const index = Math.min(Math.max((line ?? 1) - 1, 0), lines.length - 1);
    const content = lines[index].trimEnd();
    return {
      line: index,
      start: content.length - content.trimStart().length,
      end: content.length,
      severity,
      message,
    };
  });
}

/** An error that forge-lsp gives, on a line counted from 0. */
export interface Said {
  line: number;
  message: string;
}

interface Beside {
  /** The server has answered for the manifest, and has not ended since. */
  serving: boolean;
  /** An editor has the manifest, so that the server reads it. */
  open: boolean;
  /** The text is no longer the one that forge read. */
  changed: boolean;
  said: readonly Said[];
}

/**
 * What of forge's diagnostics is shown beside the server's, which wins: it reads
 * the text in the editor, forge the file. It gives errors only, in forge's words
 * and on forge's lines.
 */
export function forgesOwn(
  diagnostics: readonly Diagnostic[],
  { serving, open, changed, said }: Beside,
): Diagnostic[] {
  if (!serving || !open) {
    return [...diagnostics];
  }
  if (changed) {
    return [];
  }
  return diagnostics.filter(
    ({ severity, message, line }) =>
      severity !== 'error' ||
      // Without a line, both put it on the first.
      !said.some((one) => one.line === (line ?? 1) - 1 && one.message === message),
  );
}

/**
 * Whether forge-lsp is given the document. By the exact name: VS Code ignores
 * case where it gives a language, so Julia's Project.toml has forge's too.
 */
export function isServed(document: {
  uri: { scheme: string; fsPath: string };
  languageId: string;
}): boolean {
  return (
    document.uri.scheme === 'file' &&
    document.languageId === 'forge-manifest' &&
    path.basename(document.uri.fsPath) === 'project.toml'
  );
}

export interface Editors {
  /** The open document of the manifest that the server is given, if there is one. */
  document(manifest: string): { text: string; dirty: boolean } | undefined;
  /** The text of the file, if it can be read. */
  file(manifest: string): string | undefined;
  /** Sets forge's problems of the manifest; none clears them. */
  show(manifest: string, underlines: Underline[]): void;
}

interface Found {
  diagnostics: readonly Diagnostic[];
  /** The text that forge read. */
  read: string;
  /** What is shown of it. */
  shown: string;
}

/** VS Code has a document without a byte order mark, and with one kind of line end. */
const comparable = (text: string) => text.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n');

/** Forge's problems of each manifest, kept up with what forge-lsp says there. */
export class ManifestProblems {
  private readonly found = new Map<string, Found>();
  private readonly server = new Map<string, readonly Said[]>();

  constructor(private readonly editors: Editors) {}

  /** What forge found in `read`, the text of the manifest. */
  report(manifest: string, diagnostics: readonly Diagnostic[], read: string): void {
    if (diagnostics.length === 0) {
      this.found.delete(manifest);
      this.editors.show(manifest, []);
      return;
    }
    const found = { diagnostics, read, shown: '' };
    this.found.set(manifest, found);
    // Also if it is what was there: VS Code moves underlines as one types.
    this.show(manifest, found, true);
  }

  /** What the server now says of the manifest; `undefined` if it says nothing of it. */
  serverSaid(manifest: string, said: readonly Said[] | undefined): void {
    if (said) {
      this.server.set(manifest, said);
    } else {
      this.server.delete(manifest);
    }
    this.update(manifest);
  }

  /** The server has ended, and what it said with it. */
  serverGone(): void {
    const served = [...this.server.keys()];
    this.server.clear();
    served.forEach((manifest) => this.update(manifest));
  }

  /**
   * Sets nothing from now on: what it would be set in is disposed before the
   * server has ended.
   */
  dispose(): void {
    this.found.clear();
    this.server.clear();
  }

  /** The document or the file of the manifest may have changed. */
  update(manifest: string): void {
    const found = this.found.get(manifest);
    if (found) {
      this.show(manifest, found, false);
    }
  }

  private show(manifest: string, found: Found, anyway: boolean): void {
    const said = this.server.get(manifest);
    const document = said && this.editors.document(manifest);
    const own = forgesOwn(found.diagnostics, {
      serving: said !== undefined,
      open: document !== undefined,
      changed: document !== undefined && this.changed(manifest, document, found.read),
      said: said ?? [],
    });
    const shown = underlines(found.read, own);
    const key = JSON.stringify(shown);
    if (anyway || key !== found.shown) {
      found.shown = key;
      this.editors.show(manifest, shown);
    }
  }

  private changed(
    manifest: string,
    { text, dirty }: { text: string; dirty: boolean },
    read: string,
  ): boolean {
    // Without changes it is the file, also if VS Code decodes that differently
    // than forge does, and not yet the file that a save has just written.
    const now = dirty ? text : (this.editors.file(manifest) ?? text);
    return comparable(now) !== comparable(read);
  }
}
