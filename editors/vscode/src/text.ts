// Text from a manifest is shown as it is written. Tree labels, string tooltips
// and placeholders do that by themselves; the status bar, quick pick entries,
// input box prompts and notifications do not.

/** A zero-width space. */
const BREAK = '\u200B';

/** `text` with nothing that VS Code would draw as an icon or make a link of. */
export function plain(text: string): string {
  // `$(name)` is an icon, `[label](command:x)` a link in a notification.
  return text.replace(/\$\(/g, `$${BREAK}(`).replace(/\]\(/g, `]${BREAK}(`);
}

/** With the line ends that a terminal wants. */
export function crlf(text: string): string {
  return text.replace(/(?<!\r)\n/g, '\r\n');
}

/** For a label, which is one line. */
export function oneLine(text: string): string {
  // Each run of white space is looked at once. A pattern that asks for a line
  // break among them takes far too long over many spaces without one.
  return text.replace(/\s+/g, (space) => (/[\r\n]/.test(space) ? ' ' : space));
}
