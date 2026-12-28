//! A manifest as it is being typed: what is at the cursor, and which tables
//! and keys are written. Mistakes are not reported here; `config::check` does.

use toml_parser::lexer::{Token, TokenKind};
use toml_parser::parser::{Event, EventKind, RecursionGuard, parse_document};
use toml_parser::{Source, Span};

use super::text::{Lines, Position, Range, boundary};
use crate::config::flat::{DEPTH, decode_segment};

/// Read once, then asked. It takes any text.
pub struct Document {
    text: String,
    lines: Lines,
    events: Vec<Event>,
    /// One after another, over the whole text.
    statements: Vec<Statement>,
    symbols: Vec<Symbol>,
}

/// A line of the manifest, or the lines of a value in brackets.
struct Statement {
    /// Where it ends, with its newline; past the text if it goes on to the end,
    /// as what is typed there still belongs to it.
    end: usize,
    events: std::ops::Range<usize>,
    /// The table it is in or starts, as an index into `symbols`.
    table: Option<usize>,
    /// Its key as forge reads it and where the value is, if it has a `=`.
    entry: Option<(String, std::ops::Range<usize>)>,
}

/// A table header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub path: Vec<String>,
    /// The bytes of `[...]`.
    pub header: std::ops::Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Within `[...]`: the segments before the one at the cursor, and that one.
    Header { before: Vec<String>, word: Word },
    /// Where a key of a table goes; `before` are the segments of a dotted key.
    Key {
        table: Vec<String>,
        before: Vec<String>,
        word: Word,
    },
    /// `inside`: keys of the inline tables around the cursor, such as `os`.
    Value {
        table: Vec<String>,
        key: String,
        inside: Vec<String>,
        in_array: bool,
        word: Word,
    },
    /// In an inline table where a key goes. `inside`: the keys that lead to the
    /// table, and the segments before this one. `written`: the keys that the
    /// table has before this one.
    InlineKey {
        table: Vec<String>,
        key: String,
        inside: Vec<String>,
        written: Vec<String>,
        word: Word,
    },
    /// Comments, multi-line strings, between things.
    Nothing,
}

/// What is at the cursor: its text up to there, all of it, and whether in quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub typed: String,
    pub text: String,
    /// Where `text` is, without its quotes: what a completion replaces.
    pub bytes: std::ops::Range<usize>,
    pub quoted: bool,
}

impl Document {
    pub fn new(text: String) -> Document {
        let tokens = lex(&text);
        let mut events: Vec<Event> = Vec::new();
        let mut statements = Vec::new();
        let mut symbols: Vec<Symbol> = Vec::new();
        let mut table = None;
        for (range, ended) in split(&tokens) {
            let first = events.len();
            let end = match ended {
                true => tokens[range.end - 1].span().end(),
                false => text.len() + 1,
            };
            let mut receiver = |event: Event| events.push(event);
            let mut guard = RecursionGuard::new(&mut receiver, DEPTH);
            parse_document(&tokens[range], &mut guard, &mut ());
            let mut entry = None;
            match header(&text, &events[first..]) {
                // A bracket with no name in it starts no table.
                Some(symbol) if !symbol.path.is_empty() => {
                    table = Some(symbols.len());
                    symbols.push(symbol);
                }
                Some(_) => {}
                None => entry = written(&text, &events[first..]),
            }
            statements.push(Statement {
                end,
                events: first..events.len(),
                table,
                entry,
            });
        }
        Document {
            lines: Lines::new(&text),
            text,
            events,
            statements,
            symbols,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The byte offset of a position; past the end is the end.
    pub fn offset(&self, at: Position) -> usize {
        self.lines.offset(&self.text, at)
    }

    pub fn range(&self, bytes: std::ops::Range<usize>) -> Range {
        Range {
            start: self.lines.position(&self.text, bytes.start),
            end: self.lines.position(&self.text, bytes.end),
        }
    }

    /// What is at the byte `offset`.
    pub fn at(&self, offset: usize) -> Place {
        let bom = if self.text.starts_with('\u{feff}') {
            3
        } else {
            0
        };
        let offset = boundary(&self.text, offset).max(bom);
        let index = self.statements.partition_point(|s| s.end <= offset);
        let (events, table) = match self.statements.get(index) {
            Some(s) => (&self.events[s.events.clone()], s.table),
            // A new line at the end.
            None => (&[][..], self.statements.last().and_then(|s| s.table)),
        };
        Reader::new(&self.text, self.path(table)).read(events, offset)
    }

    /// The text of `word` as forge reads it, without the escapes of a string.
    pub fn decoded(&self, word: &Word) -> String {
        let escaped =
            word.quoted && word.text.contains('\\') && self.text[..word.bytes.start].ends_with('"');
        let read = escaped.then(|| format!("\"{}\"", word.text).parse::<toml::Value>());
        match read {
            Some(Ok(toml::Value::String(text))) => text,
            _ => word.text.clone(),
        }
    }

    /// Whether a table declares the option `name`, or one below it does.
    pub fn declares_option(&self, name: &str) -> bool {
        (self.symbols.iter()).any(
            |s| matches!(&s.path[..], [section, found, ..] if section == "option" && found == name),
        )
    }

    /// Every table header, in order, also one that is not finished.
    pub fn tables(&self) -> &[Symbol] {
        &self.symbols
    }

    /// The keys written in `table`, flat as forge reads them, in order.
    pub fn keys(&self, table: &[String]) -> Vec<String> {
        self.entries(table).map(|(key, _)| key.clone()).collect()
    }

    /// The keys of `table` but that of the line at `offset`, which is being
    /// written.
    pub fn other_keys(&self, table: &[String], offset: usize) -> Vec<String> {
        let at = self.statements.partition_point(|s| s.end <= offset);
        self.statements
            .iter()
            .enumerate()
            .filter(|&(i, s)| i != at && self.path(s.table) == table)
            .filter_map(|(_, s)| Some(s.entry.as_ref()?.0.clone()))
            .collect()
    }

    /// The other strings of the list that `word` is an entry of, also of one
    /// that is not finished.
    pub fn listed(&self, word: &Word) -> Vec<String> {
        let index = self
            .statements
            .partition_point(|s| s.end <= word.bytes.start);
        let start = index.checked_sub(1).map_or(0, |i| self.statements[i].end);
        let end = self
            .statements
            .get(index)
            .map_or(self.text.len(), |s| s.end.min(self.text.len()));
        let from = word.bytes.start - usize::from(word.quoted);
        let mut to = word.bytes.end;
        // Its closing quote goes with it.
        to += usize::from(match self.text[to..].chars().next() {
            Some(quote @ ('"' | '\'')) if word.quoted => self.text[from..].starts_with(quote),
            Some('"' | '\'') => !word.text.is_empty(),
            _ => false,
        });
        // The entry as a string of its own, so that a quote that is not
        // closed takes nothing with it.
        let text = [
            &self.text[start..from],
            " \"\" ",
            &self.text[to..end.max(to)],
        ]
        .concat();
        strings_beside(&text, from - start + 1)
    }

    /// The value of `key` in `table`, if it is written and can be read alone.
    pub fn value(&self, table: &[String], key: &str) -> Option<toml::Value> {
        let (_, value) = self.entries(table).find(|(found, _)| found == key)?;
        self.text[value.clone()].parse().ok()
    }

    fn entries<'a>(
        &'a self,
        table: &'a [String],
    ) -> impl Iterator<Item = &'a (String, std::ops::Range<usize>)> {
        self.statements
            .iter()
            .filter(move |s| self.path(s.table) == table)
            .filter_map(|s| s.entry.as_ref())
    }

    fn path(&self, table: Option<usize>) -> &[String] {
        table.map_or(&[], |i| &self.symbols[i].path)
    }
}

/// The strings of the array of `text` that has the one at `entry`, but for that
/// one; `text` is a statement, which may not be finished.
fn strings_beside(text: &str, entry: usize) -> Vec<String> {
    use EventKind::*;
    let tokens = Source::new(text).lex().into_vec();
    let mut events: Vec<Event> = Vec::new();
    let mut receiver = |event: Event| events.push(event);
    let mut guard = RecursionGuard::new(&mut receiver, DEPTH);
    parse_document(&tokens, &mut guard, &mut ());
    // Of each array and inline table that is open, the innermost last.
    let mut open: Vec<Vec<String>> = Vec::new();
    let mut found = None;
    for event in events {
        match event.kind() {
            ArrayOpen | InlineTableOpen => open.push(Vec::new()),
            ArrayClose | InlineTableClose => {
                let closed = open.pop();
                if found == Some(open.len()) {
                    return closed.unwrap_or_default();
                }
            }
            Scalar if event.span().start() == entry => found = open.len().checked_sub(1),
            Scalar => {
                let value = text[range(event.span())].parse::<toml::Value>();
                if let (Some(strings), Ok(toml::Value::String(string))) = (open.last_mut(), value) {
                    strings.push(string);
                }
            }
            _ => {}
        }
    }
    // It goes on to the end.
    found
        .and_then(|depth| open.into_iter().nth(depth))
        .unwrap_or_default()
}

/// The tokens of `text`, without the end of file. A multi-line string that is
/// not closed would take the rest of the file: it ends before the next line
/// that starts a table or a key.
fn lex(text: &str) -> Vec<Token> {
    let mut tokens = Source::new(text).lex().into_vec();
    let mut blanked = text.as_bytes().to_vec();
    // Only a few times, to stay linear on a text that opens string after string.
    for _ in 0..4 {
        tokens.pop_if(|t| t.kind() == TokenKind::Eof);
        let Some(last) = tokens.last() else { break };
        let multi_line = matches!(
            last.kind(),
            TokenKind::MlBasicString | TokenKind::MlLiteralString
        );
        let start = last.span().start();
        if !multi_line || is_closed(text, start..last.span().end()) {
            break;
        }
        let Some(cut) = next_entry(text, start) else {
            break;
        };
        // One quote and blanks is a string that ends with its line, and every
        // byte stays where it is.
        blanked[start + 1..cut].fill(b' ');
        let Ok(copy) = std::str::from_utf8(&blanked) else {
            break;
        };
        tokens = Source::new(copy).lex().into_vec();
    }
    tokens.pop_if(|t| t.kind() == TokenKind::Eof);
    tokens
}

/// The end of the line before the first one after `from` that starts a table
/// or a key.
fn next_entry(text: &str, from: usize) -> Option<usize> {
    let mut at = from;
    loop {
        let newline = at + text[at..].find('\n')?;
        at = newline + 1;
        let line = text[at..].split_inclusive('\n').next()?;
        if starts_entry(&Source::new(line).lex().into_vec()) {
            let before = &text[..newline];
            return Some(before.strip_suffix('\r').unwrap_or(before).len());
        }
    }
}

/// Whether the line that `tokens` begin with starts a table or is a `key =`.
fn starts_entry(tokens: &[Token]) -> bool {
    use TokenKind::*;
    let mut kinds = tokens
        .iter()
        .map(Token::kind)
        .filter(|&kind| kind != Whitespace)
        .peekable();
    let table = kinds.next_if_eq(&LeftSquareBracket).is_some();
    if table {
        kinds.next_if_eq(&LeftSquareBracket);
        // A string alone in brackets is rather an entry of an array.
        let mut ahead = kinds.clone();
        if ahead.next() != Some(Atom) && ahead.next() != Some(Dot) {
            return false;
        }
    }
    loop {
        if !matches!(kinds.next(), Some(Atom | BasicString | LiteralString)) {
            return false;
        }
        if kinds.next_if_eq(&Dot).is_none() {
            break;
        }
    }
    if !table {
        return kinds.next() == Some(Equals);
    }
    if kinds.next() != Some(RightSquareBracket) {
        return false;
    }
    kinds.next_if_eq(&RightSquareBracket);
    matches!(kinds.next(), None | Some(Comment | Newline | Eof))
}

#[derive(Clone, Copy)]
enum Bracket {
    No,
    /// One that has its other one.
    Opens,
    Closes,
    /// One that is never closed.
    Open,
}

/// Which bracket of a value each token is. Those of headers are left out.
fn brackets(tokens: &[Token]) -> Vec<Bracket> {
    use TokenKind::*;
    let mut marks = vec![Bracket::No; tokens.len()];
    let mut open: Vec<usize> = Vec::new();
    let (mut first, mut header) = (true, false);
    for (i, token) in tokens.iter().enumerate() {
        let kind = token.kind();
        match kind {
            Newline => (first, header) = (true, false),
            Whitespace => {}
            _ => {
                header |= first && open.is_empty() && kind == LeftSquareBracket;
                first = false;
            }
        }
        if header {
            continue;
        }
        match kind {
            LeftSquareBracket | LeftCurlyBracket => {
                marks[i] = Bracket::Open;
                open.push(i);
            }
            RightSquareBracket | RightCurlyBracket => {
                let other = if kind == RightSquareBracket {
                    LeftSquareBracket
                } else {
                    LeftCurlyBracket
                };
                if let Some(o) = open.pop_if(|&mut o| tokens[o].kind() == other) {
                    marks[o] = Bracket::Opens;
                    marks[i] = Bracket::Closes;
                }
            }
            _ => {}
        }
    }
    marks
}

/// The tokens of each statement: a line, or the lines that a value in brackets
/// goes over. A bracket that is never closed goes on to the line before a table
/// or a key, so that it does not take what is below. With each, whether it
/// ended before the text did.
fn split(tokens: &[Token]) -> Vec<(std::ops::Range<usize>, bool)> {
    let marks = brackets(tokens);
    let mut statements = Vec::new();
    let mut start = 0;
    let (mut closed, mut open) = (0usize, 0usize);
    let mut header = None;
    for (i, token) in tokens.iter().enumerate() {
        match token.kind() {
            TokenKind::Whitespace => {}
            TokenKind::Newline => {
                let goes_on = header == Some(false)
                    && (closed > 0 || (open > 0 && !starts_entry(&tokens[i + 1..])));
                if !goes_on {
                    statements.push((start..i + 1, true));
                    (start, closed, open, header) = (i + 1, 0, 0, None);
                }
            }
            kind => {
                if !*header.get_or_insert(kind == TokenKind::LeftSquareBracket) {
                    match marks[i] {
                        Bracket::Opens => closed += 1,
                        Bracket::Closes => closed = closed.saturating_sub(1),
                        Bracket::Open => open += 1,
                        Bracket::No => {}
                    }
                }
            }
        }
    }
    if start < tokens.len() {
        statements.push((start..tokens.len(), false));
    }
    statements
}

/// The header that the events of a statement are, if they are one.
fn header(text: &str, events: &[Event]) -> Option<Symbol> {
    use EventKind::*;
    let mut events = events
        .iter()
        .filter(|e| !e.span().is_empty() && e.kind() != Whitespace);
    let open = events.next()?;
    if !matches!(open.kind(), StdTableOpen | ArrayTableOpen) {
        return None;
    }
    let mut path = Vec::new();
    let mut end = open.span().end();
    for event in events {
        match event.kind() {
            SimpleKey => path.push(segment(text, event)),
            KeySep | StdTableClose | ArrayTableClose => {}
            _ => break,
        }
        end = event.span().end();
        if matches!(event.kind(), StdTableClose | ArrayTableClose) {
            break;
        }
    }
    Some(Symbol {
        path,
        header: open.span().start()..end,
    })
}

/// The flat key that the events of a statement give a value to, and where that
/// value is.
fn written(text: &str, events: &[Event]) -> Option<(String, std::ops::Range<usize>)> {
    use EventKind::*;
    let equals = events.iter().position(|e| e.kind() == KeyValSep)?;
    let segments: Vec<String> = events[..equals]
        .iter()
        .filter(|e| e.kind() == SimpleKey && !e.span().is_empty())
        .map(|e| segment(text, e))
        .collect();
    let value = events[equals + 1..]
        .iter()
        .filter(|e| !matches!(e.kind(), Whitespace | Newline | Comment | Error))
        .filter(|e| !e.span().is_empty())
        .map(|e| range(e.span()))
        .reduce(|whole, part| whole.start..part.end);
    let end = events[equals].span().end();
    (!segments.is_empty()).then(|| (segments.join("."), value.unwrap_or(end..end)))
}

fn segment(text: &str, event: &Event) -> String {
    let span = event.span();
    decode_segment(&text[range(span)], span, event.encoding()).0
}

fn range(span: Span) -> std::ops::Range<usize> {
    span.start()..span.end()
}

/// Whether the quoted string at `span` ends with its quote.
fn is_closed(text: &str, span: std::ops::Range<usize>) -> bool {
    let string = &text[span.clone()];
    let quote = match string.get(..3) {
        Some(three @ ("\"\"\"" | "'''")) => three,
        _ => &string[..1],
    };
    let Some(inside) = string[quote.len()..].strip_suffix(quote) else {
        return false;
    };
    let backslashes = inside.len() - inside.trim_end_matches('\\').len();
    // In a basic string, a quote after an odd number of them is part of it.
    quote.starts_with('\'') || backslashes % 2 == 0
}

/// An array or an inline table around the cursor.
struct Frame {
    inline: bool,
    /// The segments of the key being read.
    segments: Vec<String>,
    /// The key that the value being read is of.
    key: Vec<String>,
    written: Vec<String>,
}

/// What goes where the reading is.
#[derive(Clone, Copy)]
enum Next {
    Key,
    Value,
    Nothing,
}

/// The events of a statement, read up to the cursor.
struct Reader<'a> {
    text: &'a str,
    table: &'a [String],
    /// Within the brackets of a header.
    header: bool,
    /// Within `[[...]]`, which forge does not take.
    array_table: bool,
    next: Next,
    /// The segments of a header or of the key of the statement.
    segments: Vec<String>,
    /// That key, once its `=` is read.
    key: String,
    frames: Vec<Frame>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str, table: &'a [String]) -> Reader<'a> {
        Reader {
            text,
            table,
            header: false,
            array_table: false,
            next: Next::Key,
            segments: Vec::new(),
            key: String::new(),
            frames: Vec::new(),
        }
    }

    fn read(mut self, events: &[Event], offset: usize) -> Place {
        use EventKind::*;
        let mut read = false;
        let mut rest: &[Event] = &[];
        for (i, event) in events.iter().enumerate() {
            let (kind, span) = (event.kind(), event.span());
            match kind {
                Whitespace | Newline => continue,
                Comment if span.start() < offset && offset <= span.end() => return Place::Nothing,
                Comment => continue,
                // An empty one stands for something that is missing.
                _ if span.is_empty() => continue,
                _ => {}
            }
            let is_word = matches!(kind, SimpleKey | Scalar);
            if is_word && span.start() <= offset && offset <= span.end() {
                match self.word(range(span), offset) {
                    Some(Some(word)) => {
                        return self.place(kind == SimpleKey, word, &events[i + 1..]);
                    }
                    Some(None) => return Place::Nothing,
                    None => {}
                }
            }
            if span.start() >= offset {
                // Nothing goes before a header, a word or a nested value.
                let here = span.start() == offset;
                if !read || (here && (is_word || matches!(kind, ArrayOpen | InlineTableOpen))) {
                    return Place::Nothing;
                }
                rest = &events[i..];
                break;
            }
            read = true;
            self.apply(event);
        }
        let empty = Word {
            typed: String::new(),
            text: String::new(),
            bytes: offset..offset,
            quoted: false,
        };
        match self.next {
            Next::Key => self.place(true, empty, rest),
            Next::Value => self.place(false, empty, rest),
            Next::Nothing => Place::Nothing,
        }
    }

    /// The word of the key or value at `span`, which the cursor is in or at an
    /// end of: `None` if it is past it, `Some(None)` where there is no word.
    fn word(&self, span: std::ops::Range<usize>, offset: usize) -> Option<Option<Word>> {
        let string = &self.text[span.clone()];
        if !string.starts_with(['"', '\'']) {
            // A quote after a bare word closes one that was taken from it.
            let end = self.text[offset..span.end]
                .find(['"', '\''])
                .map_or(span.end, |i| offset + i);
            return Some(Some(self.cut(span.start, offset, end, false)));
        }
        let closed = is_closed(self.text, span.clone());
        // In `["|, "b"]` the quote that seems to close is the one that opens
        // `b`: nothing but a separator or a space follows one that does.
        let stuck = self.text[span.end..]
            .starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'));
        if closed && offset == span.end {
            return None;
        }
        // Multi-line strings are free text.
        let multi_line = string.starts_with("\"\"\"") || string.starts_with("'''");
        if multi_line || offset == span.start {
            return Some(None);
        }
        let start = span.start + 1;
        let inner = if closed { span.end - 1 } else { span.end };
        let end = if closed && !stuck {
            inner
        } else {
            // As far as the entry can be seen to go.
            self.text[offset..inner]
                .find([',', ']', '}', '\r', '\n'])
                .map_or(inner, |i| offset + i)
        };
        Some(Some(self.cut(start, offset, end, true)))
    }

    fn cut(&self, start: usize, offset: usize, end: usize, quoted: bool) -> Word {
        Word {
            typed: self.text[start..offset].to_owned(),
            text: self.text[start..end].to_owned(),
            bytes: start..end,
            quoted,
        }
    }

    fn apply(&mut self, event: &Event) {
        use EventKind::*;
        let kind = event.kind();
        match kind {
            StdTableOpen => (self.header, self.next) = (true, Next::Key),
            ArrayTableOpen => (self.array_table, self.next) = (true, Next::Nothing),
            StdTableClose | ArrayTableClose | Scalar => self.next = Next::Nothing,
            SimpleKey => {
                let name = segment(self.text, event);
                match self.frames.last_mut() {
                    Some(frame) => frame.segments.push(name),
                    None => self.segments.push(name),
                }
                self.next = Next::Nothing;
            }
            KeySep => self.next = Next::Key,
            KeyValSep => {
                match self.frames.last_mut() {
                    Some(frame) => {
                        frame.key = std::mem::take(&mut frame.segments);
                        frame.written.push(frame.key.join("."));
                    }
                    None => self.key = std::mem::take(&mut self.segments).join("."),
                }
                self.next = Next::Value;
            }
            ArrayOpen | InlineTableOpen => {
                let inline = kind == InlineTableOpen;
                self.frames.push(Frame {
                    inline,
                    segments: Vec::new(),
                    key: Vec::new(),
                    written: Vec::new(),
                });
                self.next = if inline { Next::Key } else { Next::Value };
            }
            ArrayClose | InlineTableClose => {
                let inline = kind == InlineTableClose;
                self.frames.pop_if(|frame| frame.inline == inline);
                self.next = Next::Nothing;
            }
            ValueSep => {
                if let Some(frame) = self.frames.last_mut() {
                    frame.segments.clear();
                    self.next = if frame.inline { Next::Key } else { Next::Value };
                }
            }
            // What starts a line and is no key or header.
            EventKind::Error
                if !self.header
                    && self.frames.is_empty()
                    && self.key.is_empty()
                    && self.segments.is_empty() =>
            {
                self.next = Next::Nothing;
            }
            _ => {}
        }
    }

    /// Where `word` is, as a key or as a value; `rest` are the events after it.
    fn place(mut self, is_key: bool, word: Word, rest: &[Event]) -> Place {
        if self.array_table {
            return Place::Nothing;
        }
        let table = self.table.to_vec();
        if is_key && self.header {
            return Place::Header {
                before: self.segments,
                word,
            };
        }
        if is_key && self.frames.is_empty() && self.key.is_empty() {
            return Place::Key {
                table,
                before: self.segments,
                word,
            };
        }
        let in_array = self.frames.last().is_some_and(|f| !f.inline);
        // A value needs its key, and a key after one its inline table.
        if self.key.is_empty() || (is_key && (in_array || self.frames.is_empty())) {
            return Place::Nothing;
        }
        let innermost = if is_key { self.frames.pop() } else { None };
        let mut inside: Vec<String> = self
            .frames
            .into_iter()
            .filter(|f| f.inline)
            .flat_map(|f| f.key)
            .collect();
        match innermost {
            Some(frame) => {
                inside.extend(frame.segments);
                let mut written = frame.written;
                written.extend(keys_after(self.text, rest));
                Place::InlineKey {
                    table,
                    key: self.key,
                    inside,
                    written,
                    word,
                }
            }
            None => Place::Value {
                table,
                key: self.key,
                inside,
                in_array,
                word,
            },
        }
    }
}

/// The keys that an inline table has after the cursor, from the events there.
fn keys_after(text: &str, events: &[Event]) -> Vec<String> {
    use EventKind::*;
    let events = events
        .iter()
        .filter(|e| !e.span().is_empty() && e.kind() != Whitespace);
    // Whether what comes up to the next `=` is the rest of the key at the cursor.
    let mut own = matches!(
        events.clone().next().map(Event::kind),
        Some(KeySep | KeyValSep)
    );
    let mut keys = Vec::new();
    let mut segments = Vec::new();
    let mut depth = 0usize;
    for event in events {
        match event.kind() {
            ArrayOpen | InlineTableOpen => depth += 1,
            ArrayClose | InlineTableClose if depth == 0 => break,
            ArrayClose | InlineTableClose => depth -= 1,
            SimpleKey if depth == 0 => segments.push(segment(text, event)),
            KeyValSep | ValueSep if depth == 0 => {
                if event.kind() == KeyValSep && !own && !segments.is_empty() {
                    keys.push(segments.join("."));
                }
                own = false;
                segments.clear();
            }
            _ => {}
        }
    }
    keys
}

#[cfg(test)]
mod tests;
