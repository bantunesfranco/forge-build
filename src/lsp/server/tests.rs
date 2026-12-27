use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::serve_after;
use crate::config::{ConfigError, check};
use crate::lsp::protocol;

/// How long a test waits for the server before it fails.
const LIMIT: Duration = Duration::from_secs(20);

const URI: &str = "file:///work/project.toml";

/// A manifest without a mistake.
const GOOD: &str = "[workspace]\nname = \"a\"\nversion = \"1\"\n\
    [lib.core]\nsources = [\"a.c\"]\n[bin.a]\nsources = [\"m.c\"]\ndeps = [\"core\"]\n";

/// An input that gives what is sent, piece by piece, and ends with the sender.
struct Pieces {
    pieces: Receiver<Vec<u8>>,
    left: Vec<u8>,
}

impl Read for Pieces {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.left.is_empty() {
            self.left = self.pieces.recv().unwrap_or_default();
        }
        let count = self.left.len().min(buffer.len());
        buffer[..count].copy_from_slice(&self.left[..count]);
        self.left.drain(..count);
        Ok(count)
    }
}

/// An output that sends on what is written.
struct Written(Sender<Vec<u8>>);

impl Write for Written {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let _ = self.0.send(buffer.to_vec());
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A server in a thread of its own, and the editor's end of it.
struct Client {
    input: Option<Sender<Vec<u8>>>,
    output: Receiver<Vec<u8>>,
    read: Vec<u8>,
    ended: Receiver<io::Result<i32>>,
}

fn frame(message: &str) -> Vec<u8> {
    format!("Content-Length: {}\r\n\r\n{message}", message.len()).into_bytes()
}

fn request(id: u32, method: &str, params: Value) -> Vec<u8> {
    let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    frame(&message.to_string())
}

fn notification(method: &str, params: Value) -> Vec<u8> {
    let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
    frame(&message.to_string())
}

fn did_open(uri: &str, version: i64, text: &str) -> Vec<u8> {
    let document = json!({"uri": uri, "languageId": "toml", "version": version, "text": text});
    notification("textDocument/didOpen", json!({"textDocument": document}))
}

fn did_change(uri: &str, version: i64, text: &str) -> Vec<u8> {
    notification(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": uri, "version": version},
            "contentChanges": [{"text": text}],
        }),
    )
}

fn did_close(uri: &str) -> Vec<u8> {
    notification(
        "textDocument/didClose",
        json!({"textDocument": {"uri": uri}}),
    )
}

fn position(uri: &str, line: u32, character: u32) -> Value {
    json!({"textDocument": {"uri": uri}, "position": {"line": line, "character": character}})
}

fn span(start: (u32, u32), end: (u32, u32)) -> Value {
    json!({
        "start": {"line": start.0, "character": start.1},
        "end": {"line": end.0, "character": end.1},
    })
}

impl Client {
    fn new(delay: Duration) -> Client {
        let (input, pieces) = channel();
        let (written, output) = channel();
        let (end, ended) = channel();
        std::thread::spawn(move || {
            let left = Vec::new();
            let _ = end.send(serve_after(
                Pieces { pieces, left },
                Written(written),
                delay,
            ));
        });
        Client {
            input: Some(input),
            output,
            read: Vec::new(),
            ended,
        }
    }

    /// A server that has been initialized, and checks at once.
    fn started() -> Client {
        Client::after(Duration::ZERO, json!({}))
    }

    fn after(delay: Duration, capabilities: Value) -> Client {
        let mut client = Client::new(delay);
        client.ask(0, "initialize", json!({"capabilities": capabilities}));
        client.send(notification("initialized", json!({})));
        client
    }

    fn send(&self, bytes: Vec<u8>) {
        let _ = self.input.as_ref().unwrap().send(bytes);
    }

    /// The next message of the server.
    fn receive(&mut self) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            let mut rest = self.read.as_slice();
            if let Some(message) = protocol::read(&mut rest).unwrap() {
                self.read = rest.to_vec();
                return serde_json::from_slice(&message).unwrap();
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            let more = self.output.recv_timeout(wait).expect("no message");
            self.read.extend(more);
        }
    }

    fn ask(&mut self, id: u32, method: &str, params: Value) -> Value {
        self.send(request(id, method, params));
        let answer = self.receive();
        assert_eq!(answer["jsonrpc"], "2.0", "{answer}");
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    fn result(&mut self, method: &str, params: Value) -> Value {
        let mut answer = self.ask(7, method, params);
        assert_eq!(answer.get("error"), None, "{method}: {answer}");
        answer["result"].take()
    }

    /// The `params` of the next message, which gives diagnostics.
    fn diagnostics(&mut self) -> Value {
        let mut message = self.receive();
        assert_eq!(
            message["method"], "textDocument/publishDiagnostics",
            "{message}"
        );
        message["params"].take()
    }

    /// Closes the input, and what the server then ends with.
    fn end(&mut self) -> io::Result<i32> {
        self.input = None;
        self.ended()
    }

    fn ended(&mut self) -> io::Result<i32> {
        self.ended.recv_timeout(LIMIT).expect("the server goes on")
    }

    /// Whether everything that the server wrote has been received.
    fn nothing_more(&mut self) {
        while let Ok(more) = self.output.try_recv() {
            self.read.extend(more);
        }
        assert_eq!(String::from_utf8_lossy(&self.read), "");
    }
}

fn session() -> Vec<u8> {
    [
        request(1, "initialize", json!({"capabilities": {}})),
        notification("initialized", json!({})),
        request(2, "shutdown", Value::Null),
        notification("exit", Value::Null),
    ]
    .concat()
}

fn answers_a_session(client: &mut Client) {
    assert_eq!(client.receive()["id"], 1);
    assert_eq!(
        client.receive(),
        json!({"jsonrpc": "2.0", "id": 2, "result": null})
    );
    assert_eq!(client.ended().unwrap(), 0);
    client.nothing_more();
}

#[test]
fn a_message_can_come_split_anywhere() {
    let mut client = Client::new(Duration::ZERO);
    for byte in session() {
        client.send(vec![byte]);
    }
    answers_a_session(&mut client);
}

#[test]
fn several_messages_can_come_at_once() {
    let mut client = Client::new(Duration::ZERO);
    client.send(session());
    answers_a_session(&mut client);
}

#[test]
fn a_header_is_read_in_any_case_and_with_others() {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}).to_string();
    for header in ["content-length", "CONTENT-LENGTH", "Content-Length"] {
        let mut client = Client::new(Duration::ZERO);
        let message = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n\
             {header}:{}  \r\n\r\n{body}",
            body.len()
        );
        client.send(message.into_bytes());
        assert_eq!(client.receive()["id"], 1, "{header}");
    }
}

#[test]
fn what_cannot_be_framed_ends_the_server_with_an_error() {
    for header in [
        format!("Content-Length: {}\r\n\r\n", 64 * 1024 * 1024 + 1),
        "Content-Length: 99999999999999999999999\r\n\r\n".to_owned(),
        "Content-Length: two\r\n\r\n".to_owned(),
        "Content-Type: text\r\n\r\n{}".to_owned(),
        "x".repeat(100_000),
        "X: y\r\n".repeat(100_000),
    ] {
        let mut client = Client::new(Duration::ZERO);
        client.send(header.clone().into_bytes());
        let shown = &header[..header.len().min(60)];
        assert!(client.ended().is_err(), "{shown}");
        client.nothing_more();
    }
}

#[test]
fn the_end_of_the_input_ends_it() {
    // Also in the middle of a message.
    for sent in ["", "Content-Len", "Content-Length: 10\r\n\r\n{"] {
        let mut client = Client::new(Duration::ZERO);
        client.send(sent.as_bytes().to_vec());
        assert_eq!(client.end().unwrap(), 1, "{sent:?}");
        client.nothing_more();
    }
    let mut client = Client::started();
    client.result("shutdown", Value::Null);
    assert_eq!(client.end().unwrap(), 0);
}

#[test]
fn exit_without_shutdown_ends_with_1() {
    for started in [false, true] {
        let mut client = match started {
            true => Client::started(),
            false => Client::new(Duration::ZERO),
        };
        client.send(notification("exit", Value::Null));
        assert_eq!(client.ended().unwrap(), 1, "{started}");
    }
}

#[test]
fn nothing_is_answered_before_initialize() {
    let mut client = Client::new(Duration::ZERO);
    for method in ["shutdown", "textDocument/hover", "no/such"] {
        let answer = client.ask(3, method, position(URI, 0, 0));
        assert_eq!(answer["error"]["code"], -32002, "{method}");
    }
    // A notification is dropped: this would be answered with diagnostics.
    client.send(did_open(URI, 1, "nonsense"));
    let answer = client.ask(4, "initialize", json!({}));
    assert_eq!(
        answer["result"]["serverInfo"],
        json!({"name": "forge-lsp", "version": env!("CARGO_PKG_VERSION")})
    );
    client.end().unwrap();
    client.nothing_more();
}

#[test]
fn initialize_says_what_the_server_does() {
    let mut client = Client::new(Duration::ZERO);
    let result = client.result("initialize", json!({"capabilities": {}}));
    assert_eq!(
        result["capabilities"],
        json!({
            "positionEncoding": "utf-16",
            "textDocumentSync": {"openClose": true, "change": 1},
            "completionProvider": {"triggerCharacters": ["[", ".", "\"", "=", " "]},
            "hoverProvider": true,
            "definitionProvider": true,
        })
    );
}

#[test]
fn what_it_does_not_know_is_refused_or_ignored() {
    let mut client = Client::started();
    for method in ["textDocument/formatting", "$/no", "initialized"] {
        let answer = client.ask(1, method, json!({}));
        assert_eq!(answer["error"]["code"], -32601, "{method}");
    }
    client.send(notification("$/setTrace", json!({"value": "off"})));
    client.send(notification("no/such", Value::Null));
    client.send(did_open(URI, 1, GOOD));
    assert_eq!(client.diagnostics()["diagnostics"], json!([]));
    // An answer to a request, which the server never makes.
    client.send(frame(r#"{"jsonrpc":"2.0","id":1,"result":null}"#));
    client.result("shutdown", Value::Null);
    let answer = client.ask(2, "textDocument/hover", position(URI, 0, 0));
    assert_eq!(answer["error"]["code"], -32600);
    client.send(did_change(URI, 2, "nonsense"));
    client.send(notification("exit", Value::Null));
    assert_eq!(client.ended().unwrap(), 0);
    client.nothing_more();
}

#[test]
fn broken_messages_are_answered_with_an_error() {
    let mut client = Client::started();
    for (sent, code) in [
        ("{", -32700),
        ("", -32700),
        ("\u{1}", -32700),
        ("[]", -32600),
        ("7", -32600),
        (r#"{"id": 1}"#, -32600),
    ] {
        client.send(frame(sent));
        let answer = client.receive();
        assert_eq!(answer["error"]["code"], code, "{sent}: {answer}");
        assert!(answer["error"]["message"].is_string(), "{answer}");
    }
    client.result("shutdown", Value::Null);
}

#[test]
fn a_request_without_what_it_needs_is_refused() {
    let mut client = Client::started();
    client.send(did_open(URI, 1, GOOD));
    client.diagnostics();
    for params in [
        Value::Null,
        json!({"textDocument": {"uri": URI}}),
        json!({"textDocument": {"uri": URI}, "position": {"line": -1, "character": 0}}),
        json!({"position": {"line": 0, "character": 0}}),
    ] {
        for method in ["completion", "hover", "definition"] {
            let answer = client.ask(1, &format!("textDocument/{method}"), params.clone());
            assert_eq!(answer["error"]["code"], -32602, "{method} {params}");
        }
    }
    // Neither does a notification stop it.
    client.send(notification("textDocument/didOpen", Value::Null));
    client.send(notification(
        "textDocument/didChange",
        json!({"textDocument": {"uri": URI}}),
    ));
    client.send(notification("textDocument/didClose", json!([])));
    client.result("shutdown", Value::Null);
    client.nothing_more();
}

#[test]
fn a_panic_costs_one_request() {
    let mut client = Client::started();
    client.send(did_open(URI, 1, GOOD));
    client.diagnostics();
    let answer = client.ask(1, "test/panic", Value::Null);
    assert_eq!(answer["error"]["code"], -32603, "{answer}");
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(!message.contains("asked for"), "{message}");
    let hover = client.result("textDocument/hover", position(URI, 1, 1));
    assert!(hover["contents"]["value"].is_string(), "{hover}");
}

#[test]
fn diagnostics_mark_the_lines_of_the_mistakes() {
    let mut client = Client::started();
    let text = "\u{feff}[workspace]\r\nname = \"a\"\r\nversion = \"1\"\r\n\
                [lib.a]\r\n\t bogus = \"é😀\" # é  \r\nsources = [\"a.c\"]\r\nwarnings = \"no\"\r\n";
    client.send(did_open(URI, 4, text));
    let published = client.diagnostics();
    assert_eq!(published["uri"], URI);
    assert_eq!(published["version"], 4);
    let found = published["diagnostics"].as_array().unwrap();
    assert_eq!(found.len(), 2, "{published}");
    assert_eq!(
        found[0],
        json!({
            "range": span((4, 2), (4, 19)),
            "severity": 1,
            "source": "forge",
            "message": "lib.a: unknown key `bogus`",
        })
    );
    assert_eq!(found[1]["range"], span((6, 0), (6, 15)));

    client.send(did_change(URI, 5, GOOD));
    let published = client.diagnostics();
    assert_eq!(
        published,
        json!({"uri": URI, "version": 5, "diagnostics": []})
    );

    client.send(did_close(URI));
    assert_eq!(client.diagnostics(), json!({"uri": URI, "diagnostics": []}));
}

#[test]
fn a_mark_is_on_a_line_that_the_text_has() {
    let mut client = Client::started();
    // Nothing to mark, the byte order mark alone, and an error at the very end.
    for (version, text) in ["", "\u{feff}", "[workspace]\nname = [\n", "\n\n"]
        .into_iter()
        .enumerate()
    {
        let lines = text.split('\n').count();
        client.send(did_open(URI, version as i64, text));
        let published = client.diagnostics();
        for found in published["diagnostics"].as_array().unwrap() {
            let range = &found["range"];
            assert!(
                (range["start"]["line"].as_u64().unwrap() as usize) < lines,
                "{text:?}: {found}"
            );
            assert_eq!(range["start"]["line"], range["end"]["line"], "{text:?}");
        }
    }
}

#[test]
fn a_document_is_checked_once_after_its_last_change() {
    let delay = Duration::from_millis(400);
    let mut client = Client::after(delay, json!({}));
    let other = "file:///other/project.toml";
    let sent = Instant::now();
    client.send(
        [
            did_open(URI, 1, "a"),
            did_change(URI, 2, "b = 1"),
            did_open(other, 9, GOOD),
            did_change(URI, 3, GOOD),
        ]
        .concat(),
    );
    let mut published = [client.diagnostics(), client.diagnostics()];
    assert!(sent.elapsed() >= delay, "{:?}", sent.elapsed());
    published.sort_by_key(|p| p["version"].as_i64());
    assert_eq!(
        published[0],
        json!({"uri": URI, "version": 3, "diagnostics": []})
    );
    assert_eq!(
        published[1],
        json!({"uri": other, "version": 9, "diagnostics": []})
    );
    std::thread::sleep(delay * 2);
    client.nothing_more();
}

#[test]
fn a_request_does_not_wait_for_the_check() {
    let mut client = Client::after(LIMIT * 10, json!({}));
    client.send(did_open(URI, 1, GOOD));
    let hover = client.result("textDocument/hover", position(URI, 1, 1));
    assert!(hover["contents"]["value"].is_string(), "{hover}");
    // Closed before it was checked: there is only the empty list.
    client.send(did_close(URI));
    assert_eq!(client.diagnostics(), json!({"uri": URI, "diagnostics": []}));
    client.result("shutdown", Value::Null);
    client.nothing_more();
}

#[test]
fn a_document_that_is_not_open_has_no_answers() {
    let mut client = Client::started();
    client.send(did_change(URI, 2, "nonsense"));
    for method in ["completion", "hover", "definition"] {
        let result = client.result(&format!("textDocument/{method}"), position(URI, 0, 0));
        assert_eq!(result, Value::Null, "{method}");
    }
    // It need not be a file.
    let untitled = "untitled:Untitled-1";
    client.send(did_open(untitled, 1, "nonsense"));
    let published = client.diagnostics();
    assert_eq!(published["uri"], untitled);
    assert_eq!(published["diagnostics"].as_array().unwrap().len(), 1);
    client.send(did_close(untitled));
    client.diagnostics();
    let result = client.result("textDocument/completion", position(untitled, 0, 0));
    assert_eq!(result, Value::Null);
}

#[test]
fn completion_gives_the_items_in_their_order() {
    let text = "[lib.a]\nkind = \"st\"\n";
    for (insert_replace, capabilities) in [
        (false, json!({})),
        (
            true,
            json!({"textDocument": {"completion": {"completionItem": {"insertReplaceSupport": true}}}}),
        ),
    ] {
        let mut client = Client::after(Duration::ZERO, capabilities);
        client.send(did_open(URI, 1, text));
        client.diagnostics();
        // Between the `s` and the `t`.
        let items = client.result("textDocument/completion", position(URI, 1, 9));
        let items = items.as_array().unwrap();
        let labels: Vec<&str> = items.iter().map(|i| i["label"].as_str().unwrap()).collect();
        assert_eq!(labels, ["static", "shared"]);
        let edit = match insert_replace {
            true => json!({
                "newText": "static",
                "insert": span((1, 8), (1, 9)),
                "replace": span((1, 8), (1, 10)),
            }),
            false => json!({"newText": "static", "range": span((1, 8), (1, 10))}),
        };
        assert_eq!(items[0]["textEdit"], edit);
        assert_eq!(items[0]["kind"], 12);
        assert!(items[0]["detail"].is_string());
        assert!(items[0]["sortText"].as_str() < items[1]["sortText"].as_str());
        // Nothing is run after an item.
        assert_eq!(items[0].get("command"), None);
    }
}

#[test]
fn an_item_of_each_kind_is_shown_as_one() {
    let mut client = Client::started();
    let text = format!("{GOOD}[\n[lib.b]\n\ndefines.\ndeps = [\n");
    client.send(did_open(URI, 1, &text));
    client.diagnostics();
    for (line, character, label, kind) in [
        (8, 1, "workspace", None),
        (8, 1, "lib.", Some(9)),
        (10, 0, "sources", Some(10)),
        (11, 8, "public", Some(14)),
        (12, 8, "core", Some(18)),
    ] {
        let items = client.result("textDocument/completion", position(URI, line, character));
        let item = items
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["label"] == label);
        assert_eq!(item.map(|i| i["kind"].as_u64().unwrap()), kind, "{label}");
    }
}

#[test]
fn hover_and_definition_point_into_the_document() {
    let mut client = Client::started();
    client.send(did_open(URI, 1, GOOD));
    client.diagnostics();
    // On `core` in `deps`.
    let hover = client.result("textDocument/hover", position(URI, 7, 10));
    assert_eq!(hover["contents"]["kind"], "markdown");
    assert!(
        hover["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("core"),
        "{hover}"
    );
    assert_eq!(hover["range"], span((7, 9), (7, 13)));
    let definition = client.result("textDocument/definition", position(URI, 7, 10));
    assert_eq!(
        definition,
        json!({"uri": URI, "range": span((3, 0), (3, 10))})
    );
    for method in ["hover", "definition"] {
        let result = client.result(&format!("textDocument/{method}"), position(URI, 99, 0));
        assert_eq!(result, Value::Null, "{method}");
    }
}

/// Every example, whole and cut off, and every manifest that the tests of the
/// checks refuse.
fn manifests() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let examples = walkdir::WalkDir::new(root.join("examples"))
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_name() == "project.toml")
        .map(|e| std::fs::read_to_string(e.path()).unwrap());
    let mut found: Vec<String> = Vec::new();
    for text in examples {
        found.extend(
            text.char_indices()
                .step_by(17)
                .map(|(at, _)| text[..at].to_owned()),
        );
        let windows = text.replace("\r\n", "\n").replace('\n', "\r\n");
        found.push(format!("\u{feff}{windows}"));
        found.push(text);
    }
    assert!(found.len() > 50, "{}", found.len());
    let fixture: toml::Table =
        toml::from_str(include_str!("../../../tests/fixtures/one_mistake.toml")).unwrap();
    let cases = fixture["case"].as_array().unwrap();
    assert!(cases.len() > 100);
    found.extend(
        cases
            .iter()
            .map(|c| c["manifest"].as_str().unwrap().to_owned()),
    );
    found.push("a = [\nb = 1\n[lib.x\n= 2\n".to_owned());
    found.push("[lib.a]\nbogus = 1\nwarnings = 2\n[bin.b]\ndeps = [\"nope\"]\n".to_owned());
    found
}

#[test]
fn the_server_says_what_forge_says() {
    let mut client = Client::started();
    let mut mistakes = 0;
    for (version, text) in manifests().iter().enumerate() {
        client.send(did_open(URI, version as i64, text));
        let published = client.diagnostics();
        let found: Vec<(u64, &str)> = published["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                let line = d["range"]["start"]["line"].as_u64().unwrap() + 1;
                (line, d["message"].as_str().unwrap())
            })
            .collect();
        // What `forge metadata` says.
        let errors = check(text, Path::new("project.toml")).errors;
        let metadata =
            crate::metadata::failure(Path::new("project.toml"), &ConfigError::Several(errors));
        let metadata = serde_json::to_value(metadata).unwrap();
        let expected: Vec<(u64, &str)> = metadata["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["line"].as_u64().unwrap_or(1),
                    d["message"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(found, expected, "{text:?}");
        mistakes += found.len();
    }
    assert!(mistakes > 100, "{mistakes}");
}
