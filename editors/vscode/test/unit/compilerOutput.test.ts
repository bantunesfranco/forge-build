import * as assert from 'node:assert/strict';
import { CompilerOutputParser, type Problem } from '../../src/compilerOutput';

const WINDOWS = 'C:/work space/repo/app';
const POSIX = '/home/me/work space/app';

/** Everything that is found in `text`, fed in chunks of `size` bytes. */
function parse(text: string | Buffer, root = POSIX, size?: number): Problem[] {
  const bytes = Buffer.from(text);
  const parser = new CompilerOutputParser(root);
  const found: Problem[] = [];
  for (let at = 0; at < bytes.length; at += size ?? bytes.length) {
    found.push(...parser.push(bytes.subarray(at, at + (size ?? bytes.length))));
  }
  return [...found, ...parser.end()];
}

/** A problem on one line: place, severity, code and message. */
const line = ({ file, line, column, severity, code, message }: Problem): string =>
  `${file}:${line}:${column ?? '-'} ${severity}${code ? ` ${code}` : ''}: ${message}`;

const lines = (problems: Problem[]) => problems.map(line);

const related = (problem: Problem) =>
  problem.related.map((note) => `${note.file}:${note.line}:${note.column ?? '-'} ${note.message}`);

const GCC = `In file included from src/err.cpp:1:
inc/h.h: In function 'int helper()':
inc/h.h:2:31: warning: unused variable 'unused' [-Wunused-variable]
    2 | static int helper(void) { int unused; return 0; }
      |                               ^~~~~~
src/err.cpp: In function 'int main()':
src/err.cpp:7:10: error: call of overloaded 'f(double)' is ambiguous
    7 |         f(1.0);
      |         ~^~~~~
  • there are 2 candidates
    • candidate 1: 'void f(int)'
      src/err.cpp:2:6:
          2 | void f(int);
src/err.cpp: In instantiation of 'void g(T) [with T = int]':
src/err.cpp:8:3:   required from here
src/err.cpp:4:36: error: request for member 'nope' in 't', which is of non-class type 'int'
src/main.cpp:2:10: fatal error: missing.h: No such file or directory
compilation terminated.
`;

const CLANG = `In file included from src/err.cpp:1:
./inc/h.h:2:31: warning: unused variable 'unused' [-Wunused-variable]
src/err.cpp:7:2: error: call to 'f' is ambiguous
    7 |         f(1.0);
      |         ^
src/err.cpp:2:6: note: candidate function
    2 | void f(int);
      |      ^
src/err.cpp:3:6: note: candidate function
src/err.cpp:9:20: error: use of undeclared identifier 'y'
1 warning and 2 errors generated.
`;

const MSVC = `err.cpp\r
inc\\h.h(2): warning C4101: 'unused': unreferenced local variable\r
src\\err.cpp(7): error C2668: 'f': ambiguous call to overloaded function\r
src\\err.cpp(3): note: could be 'void f(char)'\r
src\\err.cpp(2): note: or       'void f(int)'\r
src\\err.cpp(7): note: while trying to match the argument list '(double)'\r
src\\err.cpp(9,20): error C2065: 'y': undeclared identifier\r
        with\r
        [\r
            T=int\r
        ]\r
src\\main.cpp(2): fatal error C1083: Cannot open include file: 'x.h': No such file or directory\r
C:\\Program Files (x86)\\Kits (2)\\10\\um\\a b.h(12,3): warning C4005: 'X': macro redefinition\r
`;

describe('compiler output', () => {
  it('reads gcc errors, warnings and fatal errors', () => {
    assert.deepEqual(lines(parse(GCC)), [
      `${POSIX}/inc/h.h:2:31 warning: unused variable 'unused' [-Wunused-variable]`,
      `${POSIX}/src/err.cpp:7:10 error: call of overloaded 'f(double)' is ambiguous`,
      `${POSIX}/src/err.cpp:4:36 error: request for member 'nope' in 't', which is of non-class type 'int'`,
      `${POSIX}/src/main.cpp:2:10 error: missing.h: No such file or directory`,
    ]);
  });

  it('reads clang, with its notes attached to the problem before them', () => {
    const found = parse(CLANG);
    assert.deepEqual(lines(found), [
      `${POSIX}/inc/h.h:2:31 warning: unused variable 'unused' [-Wunused-variable]`,
      `${POSIX}/src/err.cpp:7:2 error: call to 'f' is ambiguous`,
      `${POSIX}/src/err.cpp:9:20 error: use of undeclared identifier 'y'`,
    ]);
    assert.deepEqual(related(found[1]), [
      `${POSIX}/src/err.cpp:2:6 candidate function`,
      `${POSIX}/src/err.cpp:3:6 candidate function`,
    ]);
    assert.deepEqual(found[0].related, []);
  });

  it('reads MSVC, with codes and with or without a column', () => {
    const found = parse(MSVC, WINDOWS);
    const app = 'C:\\work space\\repo\\app';
    assert.deepEqual(lines(found), [
      `${app}\\inc\\h.h:2:- warning C4101: 'unused': unreferenced local variable`,
      `${app}\\src\\err.cpp:7:- error C2668: 'f': ambiguous call to overloaded function`,
      `${app}\\src\\err.cpp:9:20 error C2065: 'y': undeclared identifier`,
      `${app}\\src\\main.cpp:2:- error C1083: Cannot open include file: 'x.h': No such file or directory`,
      `C:\\Program Files (x86)\\Kits (2)\\10\\um\\a b.h:12:3 warning C4005: 'X': macro redefinition`,
    ]);
    assert.deepEqual(related(found[1]), [
      `${app}\\src\\err.cpp:3:- could be 'void f(char)'`,
      `${app}\\src\\err.cpp:2:- or       'void f(int)'`,
      `${app}\\src\\err.cpp:7:- while trying to match the argument list '(double)'`,
    ]);
  });

  it('keeps absolute paths, and resolves relative ones against the project', () => {
    const places = (problems: Problem[]) => problems.map(({ file, line }) => `${file}:${line}`);
    assert.deepEqual(
      places(
        parse(
          'C:\\a b\\main.c:3:5: error: one\nD:/x/y.c:4: error: two\n..\\lib\\z.c:1:1: error: three\n',
          WINDOWS,
        ),
      ),
      ['C:\\a b\\main.c:3', 'D:\\x\\y.c:4', 'C:\\work space\\repo\\lib\\z.c:1'],
    );
    assert.deepEqual(places(parse('/usr/include/a b.h:3:5: warning: w\n../z.c:1: error: e\n')), [
      '/usr/include/a b.h:3',
      '/home/me/work space/z.c:1',
    ]);
  });

  it('ignores linker lines and forge’s own, which name no line of a file', () => {
    const noise = [
      'Compiling src/main.c',
      'error: `build/debug/bin/app` failed (exit 1)',
      'error: 1 task(s) failed',
      'note: full output in C:\\p\\build\\debug\\logs\\x\\build.log',
      'warning: project.toml:3: something of the manifest',
      'main.obj : error LNK2019: unresolved external symbol f referenced in function main',
      'LINK : fatal error LNK1168: cannot open build\\debug\\bin\\app.exe for writing',
      '/usr/bin/ld: /tmp/cc.o: in function `main\':',
      'main.c:(.text+0x5): undefined reference to `f\'',
      'collect2: error: ld returned 1 exit status',
      'clang: error: linker command failed with exit code 1',
      'cl : Command line warning D9002 : ignoring unknown option',
      '    3 | puts("x.c:5: error: quoted by the compiler");',
      '      |      x.c:5:1: error: and under a caret',
    ];
    assert.deepEqual(parse(noise.join('\n')), []);
  });

  it('strips colours and links, for reading only', () => {
    const coloured =
      '\x1b[01m\x1b[Ksrc/a.c:2:31:\x1b[m\x1b[K \x1b[01;35m\x1b[Kwarning: \x1b[m\x1b[K' +
      'unused \x1b]8;;https://gcc.gnu.org/x\x07-Wx\x1b]8;;\x1b\\ here\n';
    assert.deepEqual(lines(parse(coloured)), [`${POSIX}/src/a.c:2:31 warning: unused -Wx here`]);
  });

  it('reads output that is cut anywhere, also inside a character', () => {
    const text = 'src/é ü/日本.c:3:5: error: ‘x’ undeclared\r\nsrc/é ü/日本.c:4:1: note: déjà vu';
    const whole = parse(text);
    assert.equal(line(whole[0]), `${POSIX}/src/é ü/日本.c:3:5 error: ‘x’ undeclared`);
    assert.equal(whole[0].related[0].message, 'déjà vu');
    for (const size of [1, 2, 3, 7]) {
      assert.deepEqual(parse(text, POSIX, size), whole, `in chunks of ${size}`);
    }
    for (const size of [1, 5, 64]) {
      assert.deepEqual(parse(MSVC, WINDOWS, size), parse(MSVC, WINDOWS), `in chunks of ${size}`);
    }
  });

  it('gives a problem as soon as its line is complete', () => {
    const parser = new CompilerOutputParser(POSIX);
    assert.deepEqual(parser.push(Buffer.from('a.c:1:2: err')), []);
    const [found] = parser.push(Buffer.from('or: boom\na.c:2: no'));
    assert.equal(found.message, 'boom');
    assert.deepEqual(parser.push(Buffer.from('te: why\n')), []);
    assert.equal(found.related[0].message, 'why');
    assert.deepEqual(parser.end(), []);
  });

  it('goes on after bytes that are not UTF-8', () => {
    const bytes = Buffer.concat([
      Buffer.from('a.c:1:1: error: bad '),
      Buffer.from([0xff, 0xfe, 0xc3]),
      Buffer.from('\nb.c:2:2: warning: fine\n'),
      Buffer.from([0xe2, 0x80]),
    ]);
    const found = parse(bytes, POSIX, 1);
    assert.deepEqual(
      found.map(({ file }) => file),
      [`${POSIX}/a.c`, `${POSIX}/b.c`],
    );
    assert.match(found[0].message, /^bad \uFFFD/);
    assert.equal(found[1].message, 'fine');
  });

  it('says once what many sources say about a header', () => {
    const from = (source: string) =>
      `In file included from ${source}:1:\ninc/h.h:2:3: warning: odd\n${source}:1:1: note: here\n`;
    const found = parse(from('a.c') + from('b.c') + 'inc\\h.h:2:4: warning: odd\n');
    assert.deepEqual(lines(found), [
      `${POSIX}/inc/h.h:2:3 warning: odd`,
      `${POSIX}/inc\\h.h:2:4 warning: odd`,
    ]);
    // The notes of a repeat are not those of the first, nor of what was before.
    assert.deepEqual(related(found[0]), [`${POSIX}/a.c:1:1 here`]);
    assert.deepEqual(
      parse('C:/p/h.h:2:3: warning: odd\nC:\\p\\h.h:2:3: warning: odd\n', WINDOWS).length,
      1,
    );
  });
});
