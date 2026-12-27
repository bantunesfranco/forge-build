// What builds write into the one output channel for them. It needs nothing of
// VS Code.
import { ESCAPES } from './compilerOutput';

/** A `vscode.OutputChannel`, as far as this needs one. */
export interface Channel {
  append(text: string): void;
  clear(): void;
  show(preserveFocus: boolean): void;
}

/** One build's part of the channel. */
export interface BuildLog {
  /** Output as it comes, cut anywhere. */
  write: (chunk: string) => void;
  /** No more comes: `last` says how the build ended. */
  end: (last: string) => void;
}

/**
 * What starts the part of a build of the project `name`, which shows the
 * channel, and clears it unless another build still writes. From then until it
 * is cleared again, each line begins with the name of its project.
 */
export function buildLog(channel: Channel): (name: string) => BuildLog {
  let writing = 0;
  let shared = false;
  return (name) => {
    shared = writing++ > 0;
    if (!shared) {
      channel.clear();
    }
    channel.show(true);
    /** A line is written only when it is whole: others may write in between. */
    let rest = '';
    // The channel draws no colours.
    const append = (lines: string[]) =>
      channel.append(
        lines
          .map((line) => line.replace(ESCAPES, '').replace(/\r+$/, ''))
          .map((line) => `${shared ? `[${name}] ` : ''}${line}\n`)
          .join(''),
      );
    return {
      write: (chunk) => {
        const lines = (rest + chunk).split('\n');
        rest = lines.pop() ?? '';
        if (lines.length > 0) {
          append(lines);
        }
      },
      end: (last) => {
        append(rest ? [rest, last] : [last]);
        writing--;
      },
    };
  };
}
