//! The `forge-lsp` program, started and spoken to as an editor does it.

use std::io::{BufReader, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use forge_build::lsp::protocol;
use serde_json::{Value, json};

const SERVER: &str = env!("CARGO_BIN_EXE_forge-lsp");
/// How long a test waits for the program before it fails.
const LIMIT: Duration = Duration::from_secs(30);

const URI: &str = "file:///work/project.toml";

/// A started program. It does not outlive the test.
struct Program {
    child: Child,
    /// What is written to it, by a thread: a program that does not read cannot
    /// hold the test. Dropping this closes its input.
    input: Option<Sender<Vec<u8>>>,
    messages: Receiver<Value>,
    errors: Receiver<String>,
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Program {
    fn start(args: &[&str]) -> Program {
        let mut child = Command::new(SERVER)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (input, written) = channel::<Vec<u8>>();
        std::thread::spawn(move || {
            for bytes in written {
                if stdin
                    .write_all(&bytes)
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (read, messages) = channel();
        std::thread::spawn(move || {
            while let Ok(Some(message)) = protocol::read(&mut stdout) {
                let message = serde_json::from_slice(&message).unwrap();
                if read.send(message).is_err() {
                    break;
                }
            }
        });
        let mut stderr = child.stderr.take().unwrap();
        let (read, errors) = channel();
        std::thread::spawn(move || {
            let mut said = String::new();
            let _ = stderr.read_to_string(&mut said);
            let _ = read.send(said);
        });
        Program {
            child,
            input: Some(input),
            messages,
            errors,
        }
    }

    fn send(&self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        let mut bytes = Vec::new();
        protocol::write(&mut bytes, &message).unwrap();
        let _ = self.input.as_ref().unwrap().send(bytes);
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(json!({"method": method, "params": params}));
    }

    fn receive(&mut self) -> Value {
        self.messages.recv_timeout(LIMIT).expect("no message")
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"id": 1, "method": method, "params": params}));
        let mut answer = self.receive();
        assert_eq!(answer.get("error"), None, "{method}: {answer}");
        answer["result"].take()
    }

    fn initialize(&mut self) -> Value {
        let result = self.ask("initialize", json!({"capabilities": {}}));
        self.notify("initialized", json!({}));
        result
    }

    fn open(&self, version: i64, text: &str) {
        let document = json!({"uri": URI, "languageId": "toml", "version": version, "text": text});
        self.notify("textDocument/didOpen", json!({"textDocument": document}));
    }

    /// The diagnostics of the next message.
    fn diagnostics(&mut self) -> Vec<Value> {
        let mut message = self.receive();
        assert_eq!(
            message["method"], "textDocument/publishDiagnostics",
            "{message}"
        );
        match message["params"]["diagnostics"].take() {
            Value::Array(found) => found,
            other => panic!("{other}"),
        }
    }

    /// The code it ends with, and what it wrote to stderr.
    fn ended(&mut self) -> (Option<i32>, String) {
        let deadline = Instant::now() + LIMIT;
        let status: ExitStatus = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "forge-lsp does not end");
            std::thread::sleep(Duration::from_millis(10));
        };
        let errors = self.errors.recv_timeout(LIMIT).unwrap();
        (status.code(), errors)
    }

    fn shut_down(&mut self) {
        assert_eq!(self.ask("shutdown", Value::Null), Value::Null);
        self.notify("exit", Value::Null);
        assert_eq!(self.ended(), (Some(0), String::new()));
    }
}

/// Runs the program to its end with an empty input: the code, stdout, stderr.
fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let mut program = Program::start(args);
    program.input = None;
    let (code, errors) = program.ended();
    let mut said = String::new();
    while let Ok(message) = program.messages.recv_timeout(LIMIT) {
        said.push_str(&message.to_string());
    }
    (code, said, errors)
}

/// Like [`run`], for what is not a message.
fn print(args: &[&str]) -> (Option<i32>, String, String) {
    let mut child = Command::new(SERVER)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + LIMIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("forge-lsp {args:?} does not end");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn a_session_from_initialize_to_exit() {
    let broken = "[workspace]\nname = \"a\"\nversion = \"1\"\n\n\
        [lib.core]\nsources = [\"a.c\"]\nwarnings = \"loud\"\n\n\
        [bin.app]\nsources = [\"main.c\"]\ndeps = [\"core\"]\nbogus = 1\n";
    let fixed = broken
        .replace("warnings = \"loud\"", "warnings = \"high\"")
        .replace("bogus = 1\n", "");
    let mut server = Program::start(&["--stdio"]);
    let result = server.initialize();
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));

    server.open(1, broken);
    let found: Vec<(u64, String)> = server
        .diagnostics()
        .iter()
        .map(|d| {
            let line = d["range"]["start"]["line"].as_u64().unwrap() + 1;
            (line, d["message"].as_str().unwrap().to_owned())
        })
        .collect();
    assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [7, 12]);
    // The words of forge itself.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("project.toml"), broken).unwrap();
    let forge = Command::new(env!("CARGO_BIN_EXE_forge"))
        .args(["metadata", "-m"])
        .arg(dir.path())
        .output()
        .unwrap();
    let forge: Value = serde_json::from_slice(&forge.stdout).unwrap();
    let expected: Vec<(u64, String)> = forge["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            let line = d["line"].as_u64().unwrap();
            (line, d["message"].as_str().unwrap().to_owned())
        })
        .collect();
    assert_eq!(found, expected);

    let changed = Instant::now();
    server.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": URI, "version": 2},
            "contentChanges": [{"text": fixed}],
        }),
    );
    assert_eq!(server.diagnostics(), Vec::<Value>::new());
    assert!(changed.elapsed() >= Duration::from_millis(250));

    let at = |line: u32, character: u32| json!({"textDocument": {"uri": URI}, "position": {"line": line, "character": character}});
    // In the quotes of `deps = ["core"]`.
    let items = server.ask("textDocument/completion", at(10, 9));
    assert_eq!(items[0]["label"], "core", "{items}");
    let hover = server.ask("textDocument/hover", at(5, 2));
    let text = hover["contents"]["value"].as_str().unwrap();
    assert!(text.contains("sources"), "{text}");
    let definition = server.ask("textDocument/definition", at(10, 10));
    assert_eq!(definition["uri"], URI);
    assert_eq!(definition["range"]["start"]["line"], 4);
    server.shut_down();
}

/// The program's main thread has the smallest stack that forge checks a
/// manifest on.
#[test]
fn a_deeply_nested_manifest_does_not_take_it_down() {
    let mut server = Program::start(&[]);
    server.initialize();
    let texts = [
        format!("x = {}", "[".repeat(100_000)),
        format!("x = {}", "{a=".repeat(100_000)),
        format!("x = {}{}\n", "[".repeat(79), "]".repeat(79)),
        format!("x = {}1{}\n", "{a=".repeat(79), "}".repeat(79)),
    ];
    for (version, text) in texts.iter().enumerate() {
        server.open(version as i64, text);
        assert!(!server.diagnostics().is_empty(), "{version}");
    }
    server.shut_down();
}

#[test]
fn closing_stdin_ends_it() {
    let (code, said, errors) = run(&[]);
    assert_eq!((code, said.as_str(), errors.as_str()), (Some(1), "", ""));
}

#[test]
fn it_says_its_version() {
    let expected = format!("forge-lsp {}\n", env!("CARGO_PKG_VERSION"));
    for args in [&["--version"][..], &["-V"], &["--stdio", "--version"]] {
        assert_eq!(print(args), (Some(0), expected.clone(), String::new()));
    }
    // As forge says its own.
    let forge = Command::new(env!("CARGO_BIN_EXE_forge"))
        .arg("--version")
        .output()
        .unwrap();
    let forge = String::from_utf8(forge.stdout).unwrap();
    assert_eq!(forge, expected.replace("forge-lsp", "forge"));
}

#[test]
fn it_explains_itself() {
    for args in [&["--help"][..], &["-h"]] {
        let (code, said, errors) = print(args);
        assert_eq!((code, errors.as_str()), (Some(0), ""), "{args:?}");
        for word in ["forge-lsp", "project.toml", "--stdio", "--version"] {
            assert!(said.contains(word), "{word}: {said}");
        }
    }
}

#[test]
fn an_argument_it_does_not_know_is_refused() {
    for args in [&["--tcp"][..], &["--stdio", "serve"], &["--version", "-x"]] {
        let (code, said, errors) = print(args);
        assert_eq!((code, said.as_str()), (Some(2), ""), "{args:?}");
        let unknown = args.last().unwrap();
        assert!(errors.contains(&format!("`{unknown}`")), "{errors}");
    }
}
