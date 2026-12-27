//! What the server answers, and when it says what is wrong.

use std::collections::BTreeMap;
use std::io::{self, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::completion::{ItemKind, complete};
use super::definition::definition;
use super::document::Document;
use super::hover::hover;
use super::protocol;
use super::text::{Position, Range};
use crate::config;

/// How long after the last change of a document it is checked.
const DELAY: Duration = Duration::from_millis(250);

// The error codes of JSON-RPC and LSP.
const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const INTERNAL_ERROR: i32 = -32603;
const NOT_INITIALIZED: i32 = -32002;

/// Answers the messages of `input` until `exit` or its end, and says with
/// which code to end.
pub fn serve(input: impl Read + Send + 'static, output: impl Write) -> io::Result<i32> {
    serve_after(input, output, DELAY)
}

/// [`serve`], checking a document `delay` after its last change.
fn serve_after(
    input: impl Read + Send + 'static,
    output: impl Write,
    delay: Duration,
) -> io::Result<i32> {
    let messages = read_apart(input);
    let mut server = Server {
        output,
        delay,
        stage: Stage::New,
        insert_replace: false,
        documents: BTreeMap::new(),
    };
    loop {
        // A message that is there goes first, as a check can take a while.
        let due = server.documents.values().filter_map(|open| open.due).min();
        let message = match due {
            Some(due) => messages.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match message {
            Ok(message) => {
                if let Some(code) = server.handle(&message?)? {
                    return Ok(code);
                }
            }
            Err(RecvTimeoutError::Timeout) => server.check_due()?,
            Err(RecvTimeoutError::Disconnected) => return Ok(server.code()),
        }
    }
}

/// The messages of `input`, read by a thread of their own, so that a check can
/// wait for its time while they come in.
fn read_apart(input: impl Read + Send + 'static) -> Receiver<io::Result<Vec<u8>>> {
    let (sender, messages) = mpsc::channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(input);
        while let Some(message) = protocol::read(&mut input).transpose() {
            let broken = message.is_err();
            if sender.send(message).is_err() || broken {
                break;
            }
        }
    });
    messages
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Before `initialize`.
    New,
    Running,
    /// After `shutdown`.
    ShutDown,
}

/// A document that the editor has open.
struct Open {
    document: Document,
    version: i64,
    /// When to check it, if it has changed since the last check.
    due: Option<Instant>,
}

struct Server<W> {
    output: W,
    delay: Duration,
    stage: Stage,
    /// Whether the editor takes completions that insert or replace.
    insert_replace: bool,
    documents: BTreeMap<String, Open>,
}

/// The result of a request, or its error.
type Answer = Result<Value, (i32, &'static str)>;

impl<W: Write> Server<W> {
    /// Answers one message; the code to end with, if it was `exit`.
    fn handle(&mut self, message: &[u8]) -> io::Result<Option<i32>> {
        let Ok(mut message) = serde_json::from_slice::<Value>(message) else {
            self.refuse(Value::Null, PARSE_ERROR, "the message is not JSON")?;
            return Ok(None);
        };
        let id = message.get("id").cloned();
        let params = message.get_mut("params").map_or(Value::Null, Value::take);
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // An answer to a request, which this server never makes, is ignored.
            if message.get("result").is_none() && message.get("error").is_none() {
                let id = id.unwrap_or_default();
                self.refuse(id, INVALID_REQUEST, "the message is not a request")?;
            }
            return Ok(None);
        };
        // A panic is printed to stderr, and the next message is answered.
        match id {
            Some(id) => {
                let answer = catch_unwind(AssertUnwindSafe(|| self.request(method, &params)));
                let failed = "forge-lsp failed on this request; its error output says how";
                match answer.unwrap_or(Err((INTERNAL_ERROR, failed))) {
                    Ok(result) => {
                        let answer = json!({"jsonrpc": "2.0", "id": id, "result": result});
                        protocol::write(&mut self.output, &answer)?;
                    }
                    Err((code, message)) => self.refuse(id, code, message)?,
                }
            }
            None if method == "exit" => return Ok(Some(self.code())),
            None if self.stage == Stage::Running => {
                let said = catch_unwind(AssertUnwindSafe(|| self.notified(method, &params)));
                if let Ok(Some(said)) = said {
                    protocol::write(&mut self.output, &said)?;
                }
            }
            None => {}
        }
        Ok(None)
    }

    fn refuse(&mut self, id: Value, code: i32, message: &str) -> io::Result<()> {
        let error = json!({"code": code, "message": message});
        let answer = json!({"jsonrpc": "2.0", "id": id, "error": error});
        protocol::write(&mut self.output, &answer)
    }

    /// The code to end with now.
    fn code(&self) -> i32 {
        i32::from(self.stage != Stage::ShutDown)
    }

    fn request(&mut self, method: &str, params: &Value) -> Answer {
        match (self.stage, method) {
            (Stage::New, "initialize") => Ok(self.initialize(params)),
            (Stage::New, _) => Err((NOT_INITIALIZED, "initialize has to come first")),
            (Stage::ShutDown, _) => Err((INVALID_REQUEST, "the server is shut down")),
            (_, "initialize") => Err((INVALID_REQUEST, "the server is initialized already")),
            (_, "shutdown") => {
                self.stage = Stage::ShutDown;
                Ok(Value::Null)
            }
            (_, "textDocument/completion") => self.at(params, |document, _, at| {
                completion(document, at, self.insert_replace)
            }),
            (_, "textDocument/hover") => self.at(params, |document, _, at| hovered(document, at)),
            (_, "textDocument/definition") => self.at(params, defined),
            #[cfg(test)]
            (_, "test/panic") => panic!("asked for"),
            _ => Err((METHOD_NOT_FOUND, "forge-lsp does not have this request")),
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        self.stage = Stage::Running;
        let completion = &params["capabilities"]["textDocument"]["completion"];
        let support = &completion["completionItem"]["insertReplaceSupport"];
        self.insert_replace = support.as_bool() == Some(true);
        json!({
            "capabilities": {
                "positionEncoding": "utf-16",
                // The whole text with each change.
                "textDocumentSync": {"openClose": true, "change": 1},
                "completionProvider": {"triggerCharacters": ["[", ".", "\"", "=", " "]},
                "hoverProvider": true,
                "definitionProvider": true,
            },
            "serverInfo": {"name": "forge-lsp", "version": env!("CARGO_PKG_VERSION")},
        })
    }

    /// What `answer` says about the position of `params`, or nothing if its
    /// document is not open.
    fn at(
        &self,
        params: &Value,
        answer: impl FnOnce(&Document, &str, Position) -> Value,
    ) -> Answer {
        let uri = params["textDocument"]["uri"].as_str();
        let number = |name: &str| {
            let number = params["position"][name].as_u64()?;
            u32::try_from(number).ok()
        };
        let (Some(uri), Some(line), Some(character)) = (uri, number("line"), number("character"))
        else {
            return Err((INVALID_PARAMS, "textDocument.uri and position are needed"));
        };
        let at = Position { line, character };
        let open = self.documents.get(uri);
        Ok(open.map_or(Value::Null, |open| answer(&open.document, uri, at)))
    }

    /// Takes in a notification; what to say at once, if anything.
    fn notified(&mut self, method: &str, params: &Value) -> Option<Value> {
        let document = &params["textDocument"];
        let uri = document["uri"].as_str()?;
        match method {
            "textDocument/didOpen" => {
                let text = document["text"].as_str()?;
                self.take(uri, document["version"].as_i64()?, text);
            }
            "textDocument/didChange" if self.documents.contains_key(uri) => {
                // Each change is the whole text: the last one counts.
                let text = params["contentChanges"].as_array()?.last()?["text"].as_str()?;
                self.take(uri, document["version"].as_i64()?, text);
            }
            "textDocument/didClose" => {
                self.documents.remove(uri)?;
                return Some(publish(uri, None, Vec::new()));
            }
            _ => {}
        }
        None
    }

    /// The new text of a document.
    fn take(&mut self, uri: &str, version: i64, text: &str) {
        // If the new text cannot be read, nothing is answered from the old one.
        self.documents.remove(uri);
        let open = Open {
            document: Document::new(text.to_owned()),
            version,
            due: Some(Instant::now() + self.delay),
        };
        self.documents.insert(uri.to_owned(), open);
    }

    /// Checks the document whose time has come.
    fn check_due(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let due = (self.documents.iter_mut())
            .filter(|(_, open)| open.due.is_some_and(|due| due <= now))
            .min_by_key(|(_, open)| open.due);
        let Some((uri, open)) = due else {
            return Ok(());
        };
        open.due = None;
        // After a panic, what was said before stays.
        if let Ok(found) = catch_unwind(|| diagnostics(&open.document, uri)) {
            let said = publish(uri, Some(open.version), found);
            protocol::write(&mut self.output, &said)?;
        }
        Ok(())
    }
}

fn publish(uri: &str, version: Option<i64>, diagnostics: Vec<Value>) -> Value {
    let mut params = json!({"uri": uri, "diagnostics": diagnostics});
    if let Some(version) = version {
        params["version"] = version.into();
    }
    json!({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params})
}

/// What forge finds wrong with a document, each mistake over its line.
fn diagnostics(document: &Document, uri: &str) -> Vec<Value> {
    let lines = trimmed_lines(document.text());
    config::check(document.text(), Path::new(file_name(uri)))
        .errors
        .iter()
        .map(|error| {
            // The words and the line of `forge metadata`: the extension matches
            // its diagnostics with these by both.
            let (message, at) = error.split();
            let line = at.map_or(1, |at| at.line);
            let bytes = &lines[line.clamp(1, lines.len()) - 1];
            json!({
                "range": range(document.range(bytes.clone())),
                "severity": 1,
                "source": "forge",
                "message": message.trim_end(),
            })
        })
        .collect()
}

/// The bytes of each line, without the space around it.
fn trimmed_lines(text: &str) -> Vec<std::ops::Range<usize>> {
    let space = |c: char| c.is_whitespace() || c == '\u{feff}';
    let mut start = 0;
    text.split('\n')
        .map(|line| {
            let from = start + (line.len() - line.trim_start_matches(space).len());
            start += line.len() + 1;
            from..from + line.trim_matches(space).len()
        })
        .collect()
}

/// The name of the file at `uri`, for a message that has to name it.
fn file_name(uri: &str) -> &str {
    uri.strip_prefix("file:")
        .and_then(|path| path.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .unwrap_or("project.toml")
}

fn range(range: Range) -> Value {
    let position = |at: Position| json!({"line": at.line, "character": at.character});
    json!({"start": position(range.start), "end": position(range.end)})
}

fn completion(document: &Document, at: Position, insert_replace: bool) -> Value {
    let items = complete(document, at).into_iter().enumerate();
    let items = items.map(|(index, item)| {
        let replace = item.replace;
        let edit = if insert_replace {
            // Inserting keeps what is after the cursor; both are on one line.
            let cursor = at
                .character
                .clamp(replace.start.character, replace.end.character);
            let insert = Range {
                start: replace.start,
                end: Position {
                    character: cursor,
                    ..replace.start
                },
            };
            json!({"newText": item.insert, "insert": range(insert), "replace": range(replace)})
        } else {
            json!({"newText": item.insert, "range": range(replace)})
        };
        // LSP's `CompletionItemKind`.
        let kind = match item.kind {
            ItemKind::Table => 9,   // module
            ItemKind::Key => 10,    // property
            ItemKind::Suffix => 14, // keyword
            ItemKind::Value => 12,  // value
            ItemKind::Name => 18,   // reference
        };
        json!({
            "label": item.label,
            "kind": kind,
            "detail": item.detail,
            // Editors would sort by the label.
            "sortText": format!("{index:05}"),
            "textEdit": edit,
        })
    });
    Value::Array(items.collect())
}

fn hovered(document: &Document, at: Position) -> Value {
    hover(document, at).map_or(Value::Null, |(markdown, found)| {
        let contents = json!({"kind": "markdown", "value": markdown});
        json!({"contents": contents, "range": range(found)})
    })
}

fn defined(document: &Document, uri: &str, at: Position) -> Value {
    definition(document, at).map_or(
        Value::Null,
        |found| json!({"uri": uri, "range": range(found)}),
    )
}

#[cfg(test)]
mod tests;
