// On Windows `cl` is on the PATH only in a Developer Command Prompt. This finds
// Visual Studio and takes the environment its vcvars script makes, for the
// builds, runs and tests that forge is started for, and for nothing else.
import { spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { timeout, type Schedule } from './forge';

/** An install with the C++ tools. */
export interface Install {
  name: string;
  version: string;
  folder: string;
}

export interface ToolResult {
  code: number;
  stdout: Buffer;
  stderr: Buffer;
}

export interface ToolOptions {
  env: NodeJS.ProcessEnv;
  cwd: string;
  /** How long it may take. */
  ms: number;
  /** The arguments are a command line that is already quoted, for cmd. */
  verbatim?: boolean;
  /** For tests: the timers. */
  schedule?: Schedule;
}

export type RunTool = (
  file: string,
  args: string[],
  options: ToolOptions,
) => Promise<ToolResult>;

export interface VisualStudioHost {
  /** The `forge.visualStudioPath` setting. */
  setting(): string | undefined;
  /** Writes it, in the user's settings. */
  save(folder: string): PromiseLike<void>;
  /** Asks which install; `undefined` if the user does not say. */
  pick(installs: Install[]): PromiseLike<Install | undefined>;
  /** For the Forge output. */
  log(text: string): void;
  // For tests, instead of this machine.
  platform?: NodeJS.Platform;
  arch?: string;
  env?: NodeJS.ProcessEnv;
  exists?: (file: string) => boolean;
  run?: RunTool;
}

/** Why there is no environment, in words for the user. */
export class VisualStudioError extends Error {}

/** The user did not say which install. */
export class Cancelled extends Error {
  constructor() {
    super('no Visual Studio was chosen');
  }
}

const SCRIPT = ['VC', 'Auxiliary', 'Build', 'vcvarsall.bat'];
/** For each architecture: the argument of vcvarsall, and the component with its tools. */
const ARCHITECTURES: Record<string, [string, string]> = {
  x64: ['x64', 'x86.x64'],
  ia32: ['x86', 'x86.x64'],
  arm64: ['arm64', 'ARM64'],
};
const VSWHERE_MS = 30_000;
const VCVARS_MS = 120_000;
/** How long the output of an ended tool may stay open. */
const DRAIN_MS = 2_000;

/**
 * In a folder name, what follows `&` runs as a command inside Microsoft's own
 * scripts, and they lose `^` and `%`.
 */
const UNSAFE = /[&^%"\r\n]/;

/** A path with a drive or a share, which no current directory changes. */
const absolute = (file: string) => /^([a-z]:[\\/]|[\\/]{2})/i.test(file);

function findOnPath(
  env: NodeJS.ProcessEnv,
  name: string,
  exists: (file: string) => boolean,
): boolean {
  const variable = Object.keys(env).find((key) => key.toLowerCase() === 'path');
  return (variable === undefined ? '' : (env[variable] ?? ''))
    .split(';')
    .map((entry) => entry.replaceAll('"', ''))
    .some((dir) => absolute(dir) && exists(path.win32.join(dir, name)));
}

/** The lines of `set`, with each name once and the PATH as `PATH`. */
function parseEnv(text: string): NodeJS.ProcessEnv {
  const variables = new Map<string, [string, string]>();
  for (const line of text.split(/\r?\n/)) {
    const at = line.indexOf('=');
    if (at > 0) {
      const name = line.slice(0, at);
      const key = name.toLowerCase();
      variables.set(key, [key === 'path' ? 'PATH' : name, line.slice(at + 1)]);
    }
  }
  return Object.fromEntries(variables.values());
}

/** The variables of `env` that `base` does not have so. */
export function changedEnv(
  env: NodeJS.ProcessEnv,
  base: NodeJS.ProcessEnv,
): Record<string, string> {
  const before = new Map(
    Object.entries(base).map(([name, value]) => [name.toLowerCase(), value]),
  );
  return Object.fromEntries(
    Object.entries(env).filter(
      (entry): entry is [string, string] =>
        entry[1] !== undefined && before.get(entry[0].toLowerCase()) !== entry[1],
    ),
  );
}

interface Loaded {
  /** The setting this was loaded for. */
  asked: string;
  /** The folder that was picked, which the setting then names. */
  folder?: string;
  env: Promise<NodeJS.ProcessEnv>;
}

export class VisualStudio {
  /** Kept until the setting says something else. A failure is not kept. */
  private loaded: Loaded | undefined;

  constructor(private readonly host: VisualStudioHost) {}

  private get windows(): boolean {
    return (this.host.platform ?? process.platform) === 'win32';
  }

  private get env(): NodeJS.ProcessEnv {
    return this.host.env ?? process.env;
  }

  private exists(file: string): boolean {
    return (this.host.exists ?? fs.existsSync)(file);
  }

  private get architecture(): [string, string] {
    return ARCHITECTURES[this.host.arch ?? os.arch()] ?? ARCHITECTURES.x64;
  }

  private get setting(): string {
    // Explorer's "Copy as path" puts quotes around it.
    return (this.host.setting() ?? '').trim().replace(/^"(.*)"$/, '$1');
  }

  /**
   * The environment to start forge with for a project that `compiler` builds:
   * `undefined` for this process's own, which is right unless the compiler is
   * one of Visual Studio's and `cl` is not on the PATH. Rejects with a
   * `VisualStudioError`, or `Cancelled`.
   */
  async visualStudioEnv(compiler: string): Promise<NodeJS.ProcessEnv | undefined> {
    if (
      !this.windows ||
      (compiler !== 'msvc' && compiler !== 'clang_cl') ||
      findOnPath(this.env, 'cl.exe', (file) => this.exists(file))
    ) {
      return undefined;
    }
    const setting = this.setting;
    let loaded = this.loaded;
    // Whoever asks while it loads waits for the same one, and the same picker.
    if (!loaded || (setting !== loaded.asked && setting !== loaded.folder)) {
      loaded = this.loaded = this.start(setting);
    }
    return loaded.env;
  }

  /** Asks which install to use, and saves that in the setting. */
  async select(): Promise<void> {
    if (!this.windows) {
      return;
    }
    const picked = await this.host.pick(await this.find());
    if (picked) {
      this.loaded = undefined;
      await this.host.save(picked.folder);
    }
  }

  private start(setting: string): Loaded {
    const loaded = { asked: setting } as Loaded;
    const load = async () =>
      setting
        ? this.vcvars(setting, ' (forge.visualStudioPath)')
        : this.vcvars(await this.choose(loaded), '');
    loaded.env = load().catch((error: unknown) => {
      if (this.loaded === loaded) {
        this.loaded = undefined;
      }
      throw error;
    });
    return loaded;
  }

  /** The folder of the only install, or of the one the user picks. */
  private async choose(loaded: Loaded): Promise<string> {
    const installs = await this.find();
    if (installs.length === 1) {
      return installs[0].folder;
    }
    const picked = await this.host.pick(installs);
    if (!picked) {
      throw new Cancelled();
    }
    loaded.folder = picked.folder;
    try {
      await this.host.save(picked.folder);
      // From now on only that setting means this environment.
      loaded.asked = picked.folder;
    } catch (error) {
      this.host.log(`cannot save forge.visualStudioPath: ${String(error)}`);
    }
    return picked.folder;
  }

  /** Every install with the C++ tools, the newest first; at least one. */
  private async find(): Promise<Install[]> {
    const none = (why: string) =>
      new VisualStudioError(
        `No Visual Studio with the C++ tools was found (${why}). Install them, or set ` +
          'forge.visualStudioPath to an installation folder.',
      );
    const programs = this.env['ProgramFiles(x86)'] ?? 'C:\\Program Files (x86)';
    const vswhere = path.win32.join(
      programs,
      'Microsoft Visual Studio',
      'Installer',
      'vswhere.exe',
    );
    if (!absolute(vswhere) || !this.exists(vswhere)) {
      throw none(`there is no ${vswhere}`);
    }
    const [, component] = this.architecture;
    const { code, stdout } = await (this.host.run ?? runTool)(
      vswhere,
      [
        '-products',
        '*',
        '-requires',
        `Microsoft.VisualStudio.Component.VC.Tools.${component}`,
        '-prerelease',
        '-format',
        'json',
        '-utf8',
      ],
      { env: this.env, cwd: path.win32.dirname(vswhere), ms: VSWHERE_MS },
    );
    let found: {
      installationPath: string;
      installationVersion: string;
      displayName?: string;
      isPrerelease?: boolean;
      catalog?: { productDisplayVersion?: string };
    }[];
    try {
      found = JSON.parse(stdout.toString('utf8')) as typeof found;
    } catch {
      throw none(`vswhere failed with exit code ${code}`);
    }
    if (code !== 0 || found.length === 0) {
      throw none(code === 0 ? 'vswhere lists none' : `vswhere failed with exit code ${code}`);
    }
    const releases = found.filter((one) => !one.isPrerelease);
    return (releases.length > 0 ? releases : found)
      .sort((a, b) =>
        b.installationVersion.localeCompare(a.installationVersion, 'en', { numeric: true }),
      )
      .map((one) => ({
        name: one.displayName ?? 'Visual Studio',
        version: one.catalog?.productDisplayVersion ?? one.installationVersion,
        folder: one.installationPath,
      }));
  }

  /**
   * The environment that vcvarsall in `folder` leaves. It is a batch file, so
   * this is the one place where a shell runs; no path is part of its command
   * line, which takes them from variables, inside quotes.
   */
  private async vcvars(folder: string, from: string): Promise<NodeJS.ProcessEnv> {
    const wrong = (why: string) => new VisualStudioError(`${why}${from}`);
    if (!absolute(folder)) {
      throw wrong(`The Visual Studio folder must be an absolute path, not "${folder}"`);
    }
    if (UNSAFE.test(folder)) {
      throw wrong(
        `Visual Studio's scripts cannot run from a folder with &, ^ or % in its name: "${folder}"`,
      );
    }
    const script = path.win32.join(folder, ...SCRIPT);
    if (!this.exists(script)) {
      throw wrong(`There is no ${SCRIPT.join('\\')} in "${folder}"`);
    }
    const root = this.env.SystemRoot ?? 'C:\\Windows';
    const cmd = path.win32.join(root, 'System32', 'cmd.exe');
    if (!absolute(cmd)) {
      throw new VisualStudioError(`SystemRoot is not an absolute path: "${root}"`);
    }
    const [arch] = this.architecture;
    this.host.log(`$ "${script}" ${arch}`);
    const own = {
      FORGE_VCVARS: script,
      FORGE_CMD: cmd,
      // vcvars would report its use to Microsoft.
      VSCMD_SKIP_SENDTELEMETRY: '1',
    };
    const { code, stdout, stderr } = await (this.host.run ?? runTool)(
      cmd,
      [
        '/d',
        '/s',
        '/v:off',
        '/c',
        // The script's own output goes to stderr, so that stdout holds only
        // what `set` lists, which /u writes as UTF-16.
        `""%FORGE_VCVARS%" ${arch} 1>&2 && "%FORGE_CMD%" /d /u /c set"`,
      ],
      // The script runs tools by name, which cmd first looks for in the cwd.
      {
        env: { ...this.env, ...own },
        cwd: path.win32.dirname(cmd),
        ms: VCVARS_MS,
        verbatim: true,
      },
    );
    this.host.log(stderr.toString('utf8').trimEnd());
    if (code !== 0) {
      throw wrong(`"${script}" failed with exit code ${code}; its output is in the Forge output`);
    }
    const env = parseEnv(stdout.toString('utf16le'));
    for (const name of Object.keys(own)) {
      if (this.env[name] === undefined) {
        delete env[name];
      }
    }
    if (!findOnPath(env, 'cl.exe', (file) => this.exists(file))) {
      throw wrong(
        `"${script}" did not put cl.exe on the PATH; its output is in the Forge output`,
      );
    }
    return env;
  }
}

/** Runs a program with no input, and kills it and what it started after `ms`. */
export function runTool(
  file: string,
  args: string[],
  { env, cwd, ms, verbatim, schedule = timeout }: ToolOptions,
): Promise<ToolResult> {
  return new Promise((resolve, reject) => {
    const child = spawn(file, args, {
      env,
      cwd,
      windowsHide: true,
      windowsVerbatimArguments: verbatim,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    const stdout: Buffer[] = [];
    const stderr: Buffer[] = [];
    child.stdout.on('data', (chunk: Buffer) => stdout.push(chunk));
    child.stderr.on('data', (chunk: Buffer) => stderr.push(chunk));
    const drop = () => {
      child.stdout.destroy();
      child.stderr.destroy();
    };
    const cancel = schedule(() => {
      // Its children would go on, holding the pipes.
      if (process.platform === 'win32' && child.pid !== undefined) {
        const taskkill = path.join(env.SystemRoot ?? 'C:\\Windows', 'System32', 'taskkill.exe');
        spawn(taskkill, ['/pid', String(child.pid), '/t', '/f'], { windowsHide: true }).on(
          'error',
          () => child.kill(),
        );
      } else {
        child.kill('SIGKILL');
      }
      drop();
      reject(new VisualStudioError(`${path.basename(file)} took more than ${ms / 1000} s`));
    }, ms);
    let cancelDrain: (() => void) | undefined;
    child.on('error', (error) => {
      cancel();
      reject(new VisualStudioError(`cannot run ${file}: ${error.message}`));
    });
    child.on('exit', () => {
      cancel();
      // What it left running can hold the pipes open, and 'close' waits for them.
      cancelDrain = schedule(drop, DRAIN_MS);
    });
    child.on('close', (code) => {
      cancelDrain?.();
      resolve({ code: code ?? 1, stdout: Buffer.concat(stdout), stderr: Buffer.concat(stderr) });
    });
  });
}
