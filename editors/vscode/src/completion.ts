// Code completion: `compile_commands.json`, which forge writes for cpptools and
// clangd, and the offer to make it. It needs nothing of VS Code.
import * as path from 'node:path';
import { forgeArgs, forgeOutput, prepare, type BuildHost } from './build';
import { runForge, type RunForge, type StopToken } from './forge';
import { isInside, type Host, type ProjectState } from './projects';
import { projectName } from './selection';
import { plain } from './text';

/** Set in `workspaceState` once the user does not want to be asked. */
const DECLINED = 'forge.noCompletionOffer';

/** Where clangd looks, and forge keeps the database written last. */
function database(manifest: string): string {
  return path.join(path.dirname(manifest), 'build', 'compile_commands.json');
}

/** `forge compdb` for the project; `false` if `token` stopped it. */
export async function updateDatabase(
  host: BuildHost,
  manifest: string,
  token: StopToken,
  log: (text: string) => void,
  run: RunForge = runForge,
): Promise<boolean> {
  const ready = await prepare(host, manifest, token);
  if (!ready) {
    return false;
  }
  const args = forgeArgs(ready.state, 'compdb');
  const where = { cwd: path.dirname(manifest), env: ready.env, token };
  return (await forgeOutput(args, where, log, run)) !== undefined;
}

/**
 * The value of `C_Cpp.default.compileCommands` for the project: from the
 * workspace folder, if one has it, so that the setting can be shared.
 */
export function compileCommandsValue(manifest: string, folder: string | undefined): string {
  const file = database(manifest);
  const inside = folder !== undefined && isInside(folder, file);
  const value = inside ? `\${workspaceFolder}/${path.relative(folder, file)}` : file;
  return value.replaceAll('\\', '/');
}

export interface OfferHost {
  /** The current project; none in an untrusted workspace. */
  current(): ProjectState | undefined;
  exists(file: string): boolean;
  /** `workspaceState`. */
  memento: Host['memento'];
  /** A notification; resolves with the button that was clicked, if one was. */
  ask(message: string, ...actions: string[]): PromiseLike<unknown>;
  /** What `Forge: Update Code Completion` does; `false` if it did not. */
  create(manifest: string): Promise<boolean>;
  cpptools: {
    installed(): boolean;
    /** Whether `C_Cpp.default.compileCommands` is set at any level for the project. */
    isSet(manifest: string): boolean;
    /** Sets it, in the workspace's settings, to the project's database. */
    set(manifest: string): PromiseLike<void>;
  };
}

/** Offers to create the database of a project that has none. */
export class CompletionOffer {
  /** The project that was current at the last look. */
  private seen: string | undefined;
  /** The projects asked about in this session. */
  private readonly offered = new Set<string>();

  constructor(private readonly host: OfferHost) {}

  /**
   * Asks about the project that has become current, if that is due. Call it
   * whenever the current project or what is known of it changes.
   */
  async consider(): Promise<void> {
    const state = this.host.current();
    // Not before the project is read, nor while forge is missing or the
    // manifest is broken.
    if (
      !state?.lastGood ||
      state.problem ||
      state.diagnostics.some(({ severity }) => severity === 'error')
    ) {
      return;
    }
    const { manifest } = state;
    const stayed = manifest === this.seen;
    this.seen = manifest;
    if (
      stayed ||
      this.offered.has(manifest) ||
      this.host.memento.get<boolean>(DECLINED) ||
      this.host.exists(database(manifest))
    ) {
      return;
    }
    this.offered.add(manifest);
    const answer = await this.host.ask(
      plain(
        `Create compile_commands.json for C/C++ code completion in ${projectName(state)}? ` +
          'It runs forge compdb.',
      ),
      'Create',
      'Not Now',
      "Don't Ask Again",
    );
    if (answer === "Don't Ask Again") {
      await this.host.memento.update(DECLINED, true);
    }
    if (answer !== 'Create' || !(await this.host.create(manifest))) {
      return;
    }
    const { cpptools } = this.host;
    const unset = () => !cpptools.isSet(manifest);
    if (!cpptools.installed() || !unset()) {
      return;
    }
    const second = await this.host.ask(
      'Have the C/C++ extension use it? ' +
        'This sets C_Cpp.default.compileCommands in the workspace settings.',
      'Set It',
      'Not Now',
    );
    // It may have been set while the question was open.
    if (second === 'Set It' && unset()) {
      await cpptools.set(manifest);
    }
  }
}
