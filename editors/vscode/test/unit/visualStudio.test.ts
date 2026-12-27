import * as assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as path from 'node:path';
import {
  Cancelled,
  VisualStudio,
  VisualStudioError,
  changedEnv,
  runTool,
  type Install,
  type RunTool,
  type VisualStudioHost,
} from '../../src/visualStudio';
import { deferred, remove, tempDir } from './support';

const PF = 'C:\\Program Files (x86)';
const VSWHERE = `${PF}\\Microsoft Visual Studio\\Installer\\vswhere.exe`;
const CMD = 'C:\\Windows\\System32\\cmd.exe';

const scriptOf = (folder: string) => `${folder}\\VC\\Auxiliary\\Build\\vcvarsall.bat`;

/** An install, as vswhere describes it. */
const listed = (name: string, version: string, isPrerelease = false) => ({
  installationPath: `C:\\VS\\${name}`,
  installationVersion: version,
  displayName: `Visual Studio ${name}`,
  isPrerelease,
  catalog: { productDisplayVersion: version.split('.').slice(0, 2).join('.') },
});

const COMMUNITY = listed('Community', '18.13.1.5');
const BUILD_TOOLS = listed('BuildTools', '18.13.2.1');

interface Call {
  file: string;
  args: string[];
  env: NodeJS.ProcessEnv;
}

/**
 * A Windows machine with these installs, whose vswhere and vcvars scripts
 * answer at once, and a user who picks what `picks` says, in turn.
 */
function machine({ installs = [COMMUNITY] as object[], setting = '', arch = 'x64' } = {}) {
  const made = {
    setting,
    /** What exists besides the installs. */
    files: new Set([VSWHERE]),
    calls: [] as Call[],
    saved: [] as string[],
    logged: [] as string[],
    asked: [] as Install[][],
    picks: [] as (string | undefined | Promise<string | undefined>)[],
    /** What the next runs of a script give instead. */
    script: { code: 0, output: undefined as string | undefined },
    vswhere: { code: 0, stdout: JSON.stringify(installs) },
    env: {
      SystemRoot: 'C:\\Windows',
      'ProgramFiles(x86)': PF,
      Path: 'C:\\Windows\\System32',
    } as NodeJS.ProcessEnv,
  };
  const addInstall = (folder: string) => {
    made.files.add(scriptOf(folder));
    made.files.add(`${folder}\\bin\\cl.exe`);
  };
  for (const one of installs) {
    addInstall((one as { installationPath: string }).installationPath);
  }
  const run: RunTool = (file, args, { env }) => {
    made.calls.push({ file, args, env });
    const stderr = Buffer.from('** Visual Studio Developer Command Prompt\r\nBANNER=no\r\n');
    if (file === VSWHERE) {
      return Promise.resolve({
        code: made.vswhere.code,
        stdout: Buffer.from(made.vswhere.stdout),
        stderr: Buffer.from(''),
      });
    }
    const folder = env.FORGE_VCVARS?.replace(scriptOf(''), '') ?? '';
    const output =
      made.script.output ??
      [
        ...Object.entries(env)
          .filter(([name]) => name !== 'Path')
          .map(([name, value]) => `${name}=${value}`),
        `Path=${folder}\\bin;C:\\Windows\\System32`,
        `INCLUDE=${folder}\\include`,
        'Odd=héllo=日本=a & b',
        'EMPTY=',
        '',
      ].join('\r\n');
    return Promise.resolve({
      code: made.script.code,
      // What `cmd /u` writes.
      stdout: Buffer.from(output, 'utf16le'),
      stderr,
    });
  };
  const host: VisualStudioHost = {
    platform: 'win32',
    arch,
    env: made.env,
    exists: (file) => made.files.has(file),
    run,
    setting: () => made.setting,
    save: (folder) => {
      made.saved.push(folder);
      made.setting = folder;
      return Promise.resolve();
    },
    pick: async (offered) => {
      made.asked.push(offered);
      const answer = await made.picks.shift();
      return offered.find(({ folder }) => folder === answer);
    },
    log: (text) => made.logged.push(text),
  };
  const scripts = () => made.calls.filter(({ file }) => file === CMD);
  return Object.assign(made, { host, studio: new VisualStudio(host), addInstall, scripts });
}

const includeOf = (env: NodeJS.ProcessEnv | undefined) => env?.INCLUDE;

describe('Visual Studio', () => {
  describe('when its environment is not needed', () => {
    it('does nothing outside Windows, for another compiler, or with cl on the PATH', async () => {
      const pc = machine();
      for (const compiler of ['gcc', 'clang', 'apple_clang']) {
        assert.equal(await pc.studio.visualStudioEnv(compiler), undefined);
      }
      const linux = new VisualStudio({ ...pc.host, platform: 'linux' });
      assert.equal(await linux.visualStudioEnv('msvc'), undefined);
      await linux.select();
      pc.env.Path = `relative;"C:\\dev tools"`;
      pc.files.add('C:\\dev tools\\cl.exe');
      pc.files.add('relative\\cl.exe');
      assert.equal(await pc.studio.visualStudioEnv('msvc'), undefined);
      assert.equal(await pc.studio.visualStudioEnv('clang_cl'), undefined);
      assert.deepEqual([pc.calls, pc.asked], [[], []]);
    });

    it('does not take a cl that a relative PATH entry names', async () => {
      const pc = machine();
      pc.env.Path = 'relative';
      pc.files.add('relative\\cl.exe');
      assert.ok(await pc.studio.visualStudioEnv('msvc'));
    });
  });

  describe('finding it', () => {
    it('asks vswhere for every product with the C++ tools of this machine', async () => {
      const pc = machine();
      await pc.studio.visualStudioEnv('msvc');
      assert.equal(pc.calls[0].file, VSWHERE);
      assert.deepEqual(pc.calls[0].args, [
        '-products',
        '*',
        '-requires',
        'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
        '-prerelease',
        '-format',
        'json',
        '-utf8',
      ]);
      assert.match(pc.scripts()[0].args.at(-1) ?? '', /" x64 /);

      const arm = machine({ arch: 'arm64' });
      await arm.studio.visualStudioEnv('clang_cl');
      assert.ok(arm.calls[0].args.includes('Microsoft.VisualStudio.Component.VC.Tools.ARM64'));
      assert.match(arm.scripts()[0].args.at(-1) ?? '', /" arm64 /);
    });

    it('takes the folder of the setting, without asking vswhere', async () => {
      const pc = machine({ setting: ' "D:\\my VS (2)" ' });
      pc.addInstall('D:\\my VS (2)');
      assert.equal(includeOf(await pc.studio.visualStudioEnv('msvc')), 'D:\\my VS (2)\\include');
      assert.deepEqual(
        pc.calls.map(({ file }) => file),
        [CMD],
      );
      assert.deepEqual([pc.asked, pc.saved], [[], []]);
    });

    it('says why when there is none', async () => {
      const none = machine({ installs: [] });
      const noVswhere = machine();
      noVswhere.files.delete(VSWHERE);
      const broken = machine();
      broken.vswhere.stdout = 'Error 0x57';
      const failed = machine();
      failed.vswhere.code = 87;
      for (const pc of [none, noVswhere, broken, failed]) {
        await assert.rejects(
          pc.studio.visualStudioEnv('msvc'),
          (error) =>
            error instanceof VisualStudioError &&
            /No Visual Studio with the C\+\+ tools was found/.test(error.message) &&
            error.message.includes('forge.visualStudioPath'),
        );
        assert.deepEqual(pc.scripts(), []);
      }
    });

    it('says why when the setting names a wrong folder', async () => {
      const wrong = machine({ setting: 'D:\\empty' });
      await assert.rejects(
        wrong.studio.visualStudioEnv('msvc'),
        (error) =>
          error instanceof VisualStudioError &&
          error.message.includes('vcvarsall.bat') &&
          error.message.includes('"D:\\empty"') &&
          error.message.includes('forge.visualStudioPath'),
      );
      const relative = machine({ setting: 'VS\\18' });
      relative.addInstall('VS\\18');
      await assert.rejects(relative.studio.visualStudioEnv('msvc'), /absolute/);
      assert.deepEqual([wrong.calls, relative.calls], [[], []]);
    });

    it('refuses a folder of whose name Microsoft’s scripts would run a part', async () => {
      for (const name of ['a & calc', 'x^y', '100%']) {
        const pc = machine({ setting: `D:\\${name}` });
        pc.addInstall(`D:\\${name}`);
        await assert.rejects(
          pc.studio.visualStudioEnv('msvc'),
          (error) => error instanceof VisualStudioError && error.message.includes(name),
        );
        assert.deepEqual(pc.calls, []);
      }
    });
  });

  describe('loading it', () => {
    it('gives the environment the script leaves, with one PATH and nothing of its own', async () => {
      const pc = machine();
      const env = await pc.studio.visualStudioEnv('msvc');
      const folder = COMMUNITY.installationPath;
      assert.equal(env?.PATH, `${folder}\\bin;C:\\Windows\\System32`);
      assert.deepEqual(
        Object.keys(env).filter((name) => name.toLowerCase() === 'path'),
        ['PATH'],
      );
      assert.equal(env.Odd, 'héllo=日本=a & b');
      assert.equal(env.EMPTY, '');
      assert.equal(env.SystemRoot, 'C:\\Windows');
      for (const name of ['BANNER', 'FORGE_VCVARS', 'FORGE_CMD', 'VSCMD_SKIP_SENDTELEMETRY']) {
        assert.ok(!(name in env), name);
      }
      // The command line is the same whatever the folder is called.
      const [script] = pc.scripts();
      assert.deepEqual(script.args, [
        '/d',
        '/s',
        '/v:off',
        '/c',
        '""%FORGE_VCVARS%" x64 1>&2 && "%FORGE_CMD%" /d /u /c set"',
      ]);
      assert.equal(script.env.FORGE_VCVARS, scriptOf(folder));
      assert.equal(script.env.FORGE_CMD, CMD);
      assert.match(pc.logged.join('\n'), /vcvarsall\.bat[\s\S]*Developer Command Prompt/);
      // The environment of this process is not touched.
      assert.equal(pc.env.Path, 'C:\\Windows\\System32');
    });

    it('says why when the script fails, or leaves no cl', async () => {
      const fails = machine();
      fails.script.code = 1;
      await assert.rejects(
        fails.studio.visualStudioEnv('msvc'),
        (error) =>
          error instanceof VisualStudioError &&
          /vcvarsall\.bat.*exit code 1.*Forge output/.test(error.message),
      );
      assert.match(fails.logged.join('\n'), /Developer Command Prompt/);
      const empty = machine();
      empty.script.output = 'Path=C:\\Windows\r\n';
      await assert.rejects(empty.studio.visualStudioEnv('msvc'), /cl\.exe/);
    });

    it('does it once, and again when the setting changes', async () => {
      const pc = machine();
      const first = await pc.studio.visualStudioEnv('msvc');
      assert.equal(await pc.studio.visualStudioEnv('msvc'), first);
      assert.equal(await pc.studio.visualStudioEnv('clang_cl'), first);
      assert.equal(pc.scripts().length, 1);
      pc.addInstall('D:\\other');
      pc.setting = 'D:\\other';
      assert.equal(includeOf(await pc.studio.visualStudioEnv('msvc')), 'D:\\other\\include');
      pc.setting = '';
      assert.equal(
        includeOf(await pc.studio.visualStudioEnv('msvc')),
        `${COMMUNITY.installationPath}\\include`,
      );
      assert.equal(pc.scripts().length, 3);
    });

    it('does not keep a load that failed', async () => {
      const pc = machine();
      pc.script.code = 1;
      await assert.rejects(pc.studio.visualStudioEnv('msvc'), VisualStudioError);
      pc.script.code = 0;
      assert.ok(await pc.studio.visualStudioEnv('msvc'));
      assert.equal(pc.scripts().length, 2);
    });
  });

  describe('choosing', () => {
    const two = { installs: [COMMUNITY, BUILD_TOOLS] };

    it('asks nothing and saves nothing with one install', async () => {
      const pc = machine();
      await pc.studio.visualStudioEnv('msvc');
      assert.deepEqual([pc.asked, pc.saved], [[], []]);
    });

    it('asks once with several, the newest first, and saves the choice', async () => {
      const old = listed('Old', '17.9.0.0');
      const older = listed('Older', '17.14.0.0');
      const preview = listed('Preview', '19.0.0.0', true);
      const pc = machine({ installs: [old, COMMUNITY, preview, BUILD_TOOLS, older] });
      pc.picks.push(COMMUNITY.installationPath);
      assert.equal(
        includeOf(await pc.studio.visualStudioEnv('msvc')),
        `${COMMUNITY.installationPath}\\include`,
      );
      assert.deepEqual(pc.asked[0][0], {
        name: 'Visual Studio BuildTools',
        version: '18.13',
        folder: BUILD_TOOLS.installationPath,
      });
      assert.deepEqual(
        pc.asked[0].map(({ name }) => name.replace('Visual Studio ', '')),
        ['BuildTools', 'Community', 'Older', 'Old'],
      );
      assert.deepEqual(pc.saved, [COMMUNITY.installationPath]);
      await pc.studio.visualStudioEnv('msvc');
      assert.deepEqual([pc.asked.length, pc.scripts().length], [1, 1]);
      // Cleared, it asks again.
      pc.setting = '';
      pc.picks.push(BUILD_TOOLS.installationPath);
      assert.equal(
        includeOf(await pc.studio.visualStudioEnv('msvc')),
        `${BUILD_TOOLS.installationPath}\\include`,
      );
    });

    it('takes a prerelease only if there is nothing else', async () => {
      const pc = machine({ installs: [listed('Preview', '19.0.0.0', true)] });
      assert.equal(includeOf(await pc.studio.visualStudioEnv('msvc')), 'C:\\VS\\Preview\\include');
    });

    it('cancels when the picker is closed, saving nothing', async () => {
      const pc = machine(two);
      pc.picks.push(undefined, COMMUNITY.installationPath);
      await assert.rejects(pc.studio.visualStudioEnv('msvc'), Cancelled);
      assert.deepEqual([pc.saved, pc.scripts()], [[], []]);
      assert.ok(await pc.studio.visualStudioEnv('msvc'));
      assert.equal(pc.asked.length, 2);
    });

    it('shows one picker for requests at the same time, and loads once', async () => {
      const pc = machine(two);
      const answer = deferred<string>();
      pc.picks.push(answer.promise);
      const both = Promise.all([
        pc.studio.visualStudioEnv('msvc'),
        pc.studio.visualStudioEnv('msvc'),
      ]);
      answer.resolve(COMMUNITY.installationPath);
      const [first, second] = await both;
      assert.equal(first, second);
      assert.deepEqual([pc.asked.length, pc.scripts().length], [1, 1]);
    });

    it('still loads a choice that cannot be saved, and does not ask again', async () => {
      const pc = machine(two);
      pc.host.save = () => Promise.reject(new Error('settings are read-only'));
      pc.picks.push(COMMUNITY.installationPath);
      assert.ok(await pc.studio.visualStudioEnv('msvc'));
      assert.ok(await pc.studio.visualStudioEnv('msvc'));
      assert.equal(pc.asked.length, 1);
      assert.match(pc.logged.join('\n'), /read-only/);
    });

    it('asks again on request, also with one install, and loads anew', async () => {
      const pc = machine(two);
      pc.picks.push(COMMUNITY.installationPath, undefined, COMMUNITY.installationPath);
      await pc.studio.visualStudioEnv('msvc');
      await pc.studio.select();
      assert.deepEqual(pc.saved, [COMMUNITY.installationPath]);
      await pc.studio.visualStudioEnv('msvc');
      assert.equal(pc.scripts().length, 1);
      await pc.studio.select();
      await pc.studio.visualStudioEnv('msvc');
      assert.deepEqual([pc.asked.length, pc.scripts().length], [3, 2]);

      const one = machine();
      await one.studio.select();
      assert.equal(one.asked[0].length, 1);
      await assert.rejects(machine({ installs: [] }).studio.select(), VisualStudioError);
    });
  });

  it('tells what an environment changes, whatever the case of the names', () => {
    assert.deepEqual(
      changedEnv(
        { PATH: 'b', INCLUDE: 'i', Same: 's', Gone: undefined },
        { Path: 'a', SAME: 's', ELECTRON_RUN_AS_NODE: '1' },
      ),
      { PATH: 'b', INCLUDE: 'i' },
    );
  });

  describe('running a tool', () => {
    const node = (script: string) => ['-e', script];
    const options = { env: process.env, cwd: process.cwd(), ms: 120_000 };

    it('gives the code and both streams, with stdin closed', async () => {
      const { code, stdout, stderr } = await runTool(
        process.execPath,
        node(`process.stdin.on('end', () => {
          process.stdout.write('out'); process.stderr.write('err'); process.exitCode = 3;
        }).resume()`),
        options,
      );
      assert.deepEqual([code, String(stdout), String(stderr)], [3, 'out', 'err']);
    });

    it('gives up after its time, and ends the tool', async () => {
      const limits: number[] = [];
      await assert.rejects(
        runTool(process.execPath, node('setTimeout(() => {}, 60_000)'), {
          ...options,
          schedule: (expire, ms) => {
            limits.push(ms);
            queueMicrotask(expire);
            return () => {};
          },
        }),
        (error) => error instanceof VisualStudioError && /more than 120 s/.test(error.message),
      );
      // The second timer, if any, is the one that stops waiting for the pipes.
      assert.equal(limits[0], 120_000);
    });
  });

  describe('with cmd.exe', function () {
    this.timeout(30_000);
    let dir: string;

    before(function () {
      if (process.platform !== 'win32') {
        this.skip();
      }
    });
    beforeEach(() => {
      dir = tempDir();
    });
    afterEach(() => remove(dir));

    /** A folder with this script where Visual Studio has vcvarsall.bat, and a cl. */
    function install(name: string, script: string): string {
      const folder = path.join(dir, name);
      fs.mkdirSync(path.join(folder, 'VC', 'Auxiliary', 'Build'), { recursive: true });
      fs.mkdirSync(path.join(folder, 'bin'));
      fs.writeFileSync(path.join(folder, 'bin', 'cl.exe'), '');
      fs.writeFileSync(scriptOf(folder), script.replaceAll('\n', '\r\n'));
      return folder;
    }

    /** A VisualStudio of this machine, with `folder` set and no cl on the PATH. */
    function studio(folder: string) {
      const logged: string[] = [];
      const env = Object.fromEntries(
        Object.entries(process.env).filter(([name]) => name.toLowerCase() !== 'path'),
      );
      const made = new VisualStudio({
        env: { ...env, PATH: path.join(env.SystemRoot ?? 'C:\\Windows', 'System32') },
        setting: () => folder,
        save: () => Promise.resolve(),
        pick: () => Promise.resolve(undefined),
        log: (text) => logged.push(text),
      });
      return { made, logged };
    }

    // chcp: cmd reads the lines of a script in the code page of its console.
    const SCRIPT = `@echo off
chcp 65001 >nul
echo BANNER=%~1
set "FX=héllo ünï 日本=a=b & c"
set "PATH=%~dp0..\\..\\..\\bin;%PATH%"
`;

    it('runs the script in a folder with spaces, parentheses and ! in its name', async () => {
      const folder = install('Visual Studio (x86) ü 日本!', SCRIPT);
      const { made, logged } = studio(folder);
      const env = await made.visualStudioEnv('msvc');
      assert.equal(env?.FX, 'héllo ünï 日本=a=b & c');
      assert.ok(env.PATH?.includes(folder), env.PATH);
      assert.ok(!('BANNER' in env));
      assert.match(logged.join('\n'), /BANNER=(x64|x86|arm64)/);
    });

    it('says that a script failed', async () => {
      const folder = install('VS', '@echo off\necho no such SDK\nexit /b 1\n');
      const { made, logged } = studio(folder);
      await assert.rejects(made.visualStudioEnv('msvc'), /exit code 1/);
      assert.match(logged.join('\n'), /no such SDK/);
    });

    it('refuses a folder with & and spaces, and runs nothing of it', async () => {
      const marker = path.join(dir, 'ran');
      const folder = install('a & b', `@echo off\necho x> "${marker}"\n`);
      const { made } = studio(folder);
      await assert.rejects(made.visualStudioEnv('msvc'), /&/);
      assert.equal(fs.existsSync(marker), false);
    });
  });
});
