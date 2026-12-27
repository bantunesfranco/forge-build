// Where in a manifest to underline what forge says about it.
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
