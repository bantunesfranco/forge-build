//! What is at the cursor, in Markdown: the key or name in bold with what it is,
//! what it means, and what it takes.

use super::completion::{axis_names, inline_table, segment, within};
use super::definition::{Name, declaration, lookup_at, name_at};
use super::document::{Document, Place, Word};
use super::schema::{self, NameKind, TableKind, Values};
use super::text::{Position, Range};
use super::texts;
use crate::config::key::parse_key;
use crate::config::schema::TABLE_VALUED;
use crate::config::types::LibKind;

/// The hover and the bytes that it is for.
type Hover = std::option::Option<(String, std::ops::Range<usize>)>;

pub fn hover(doc: &Document, at: Position) -> std::option::Option<(String, Range)> {
    let offset = doc.offset(at);
    let (markdown, bytes) = find(doc, offset)?;
    Some((markdown, doc.range(bytes)))
}

fn find(doc: &Document, offset: usize) -> Hover {
    let place = doc.at(offset);
    let (markdown, word) = match &place {
        Place::Header { before, word } => (header(doc, before.len(), word)?, word),
        Place::Key {
            table,
            before,
            word,
        } => match inline_table(doc, table) {
            Some((base, key, rest)) => {
                let kind = TableKind::of(base)?;
                let below = [rest, before].concat();
                (inner_key(kind, key, &below, &doc.decoded(word))?, word)
            }
            None => {
                let kind = TableKind::of(table)?;
                (key(kind, before, &doc.decoded(word))?, word)
            }
        },
        Place::InlineKey {
            table,
            key,
            inside,
            word,
            ..
        } => {
            let (table, key, below) = in_value(doc, table, key, inside);
            (
                inner_key(TableKind::of(table)?, key, &below, &doc.decoded(word))?,
                word,
            )
        }
        Place::Value {
            table,
            key,
            inside,
            word,
            ..
        } => {
            if let Some((name, bytes)) = lookup_at(word, offset) {
                return Some((lookup(doc, name)?, bytes));
            }
            match name_at(doc, &place) {
                Some(name) => (declared(doc, &name)?, word),
                None => (value(doc, table, key, inside, &doc.decoded(word))?, word),
            }
        }
        Place::Nothing => return None,
    };
    (!word.text.is_empty()).then(|| (markdown, word.bytes.clone()))
}

/// The table of the key that the place is below, that key, and what leads on
/// from it: a table written for a key is part of it.
fn in_value<'a>(
    doc: &Document,
    table: &'a [String],
    key: &'a str,
    inside: &[String],
) -> (&'a [String], &'a str, Vec<String>) {
    match inline_table(doc, table) {
        Some((base, outer, rest)) => (base, outer, within(rest, key, inside)),
        None => (table, key, inside.to_vec()),
    }
}

/// `name` in bold, what it is, and then `parts`.
fn lay(name: &str, of: &str, parts: &[String]) -> String {
    let mut markdown = format!("**{}** · {of}", code(name));
    for part in parts.iter().filter(|part| !part.is_empty()) {
        markdown.push_str("\n\n");
        markdown.push_str(part);
    }
    markdown
}

/// Short lines under each other.
fn lines(lines: impl IntoIterator<Item = String>) -> String {
    lines.into_iter().collect::<Vec<_>>().join("  \n")
}

/// `text` as code, which nothing in it can end.
fn code(text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    // More of them in a row than the text has.
    let (mut run, mut longest) = (0, 0);
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    // A space on both sides is not shown.
    let pad = text.is_empty() || text.starts_with('`') || text.ends_with('`');
    let space = if pad { " " } else { "" };
    format!("{fence}{space}{text}{space}{fence}")
}

/// `text` of the manifest, as Markdown that shows it and does nothing else.
fn escape(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let escaped = text.trim().split('\n').map(|line| {
        let mut escaped = String::new();
        // Indented, a line would be code.
        for c in line.trim().chars() {
            if c.is_ascii_punctuation() {
                escaped.push('\\');
            }
            escaped.push(if c.is_control() { ' ' } else { c });
        }
        escaped
    });
    lines(escaped)
}

fn codes<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let names: Vec<String> = names.into_iter().map(code).collect();
    names.join(", ")
}

/// What a table of `kind` is called.
fn noun(kind: TableKind) -> &'static str {
    match kind {
        TableKind::Workspace => "workspace",
        TableKind::Option => "option",
        TableKind::Feature => "feature",
        TableKind::Profile => "profile",
        TableKind::Dependency => "dependency",
        TableKind::Lib => "library",
        TableKind::Bin => "program",
        TableKind::Test => "test",
    }
}

/// The segment `word` of a key, after those `before` it.
fn key(kind: TableKind, before: &[String], word: &str) -> std::option::Option<String> {
    let rules = kind.rules();
    let mut segments: Vec<&str> = before.iter().map(String::as_str).collect();
    segments.push(word);
    if segments == ["remove"] {
        let lists = rules.names().any(|n| rules.rule(n).is_some_and(|r| r.list));
        return lists.then(|| lay(word, "removal", &[texts::REMOVE.to_owned()]));
    }
    // What is up to the cursor has to be a key; what follows may be wrong.
    let parsed = parse_key(&segments.join("."), |name| rules.rule(name)).ok()?;
    let name_at = usize::from(parsed.remove);
    if before.len() > name_at {
        return suffix(word);
    }
    let text = texts::key(kind, &parsed.name)?;
    let rule = rules.rule(&parsed.name)?;

    let takes = match schema::values(kind, &parsed.name) {
        Values::Bool => "`true` or `false`".to_owned(),
        Values::Fixed(values) if rule.list => format!("a list of {}", codes(values)),
        Values::Fixed(values) => codes(values),
        Values::Names(NameKind::Dependencies) => "a list of libraries and dependencies".to_owned(),
        Values::Names(NameKind::Features) => "a list of features".to_owned(),
        Values::Free if TABLE_VALUED.contains(&parsed.name.as_str()) => "a table".to_owned(),
        Values::Free if rule.list => "a list of strings".to_owned(),
        Values::Free if kind == TableKind::Option && parsed.name == "default" => {
            "a value of the option's type".to_owned()
        }
        Values::Free => "a string".to_owned(),
    };
    let condition = "a condition, such as `.windows`";
    let suffixes = match (rule.visibility, rule.condition) {
        (true, true) => Some(format!("`.public` or `.private`, then {condition}")),
        (true, false) => Some("`.public` or `.private`".to_owned()),
        (false, true) => Some(condition.to_owned()),
        (false, false) => None,
    };
    let short = [
        Some(format!("Takes: {takes}")),
        suffixes.map(|suffixes| format!("Suffixes: {suffixes}")),
        text.default.map(|default| format!("Default: {default}")),
    ];
    let parts = [text.what.to_owned(), lines(short.into_iter().flatten())];
    Some(lay(&parsed.name, noun(kind), &parts))
}

/// A visibility or a condition.
fn suffix(name: &str) -> std::option::Option<String> {
    match texts::visibility(name) {
        Some(text) => Some(lay(name, "visibility", &[text.to_owned()])),
        None => condition(name),
    }
}

fn condition(name: &str) -> std::option::Option<String> {
    let text = texts::condition(name)?;
    Some(lay(name, "condition", &[text.to_owned()]))
}

/// The key `word` of the table that the key `outer` takes, below the keys
/// `below` of it.
fn inner_key(
    kind: TableKind,
    outer: &str,
    below: &[String],
    word: &str,
) -> std::option::Option<String> {
    let rules = kind.rules();
    let outer = parse_key(outer, |name| rules.rule(name)).ok()?.name;
    let below: Vec<&str> = (below.iter())
        .map(String::as_str)
        .filter(|segment| !segment.is_empty())
        .collect();
    match below[..] {
        [] => {
            let text = texts::inner(&outer, word)?;
            Some(lay(word, &format!("in `{outer}`"), &[text.to_owned()]))
        }
        // A name that an alias renames.
        [axis] if outer == "alias" && axis_names(axis, false).contains(&word) => condition(word),
        _ => None,
    }
}

/// The value `word` of `key` in `table`, or an entry of its list.
fn value(
    doc: &Document,
    table: &[String],
    key: &str,
    inside: &[String],
    word: &str,
) -> std::option::Option<String> {
    let (table, key, below) = in_value(doc, table, key, inside);
    let kind = TableKind::of(table)?;
    let rules = kind.rules();
    let parsed = parse_key(key, |name| rules.rule(name)).ok()?;
    let name = parsed.name.as_str();
    if !below.is_empty() || TABLE_VALUED.contains(&name) {
        return match &below[..] {
            [axis] if name == "when" && axis_names(axis, true).contains(&word) => condition(word),
            _ => None,
        };
    }
    // A name in `system.<condition>` is a library of that system.
    if name == "system" && parsed.condition.is_some() {
        let text = "A library of the system, linked by this name.";
        return Some(lay(word, "system library", &[text.to_owned()]));
    }
    let fixed = match schema::values(kind, name) {
        Values::Fixed(values) => values.contains(&word),
        Values::Bool => true,
        Values::Names(_) | Values::Free => false,
    };
    let text = texts::value(name, word).filter(|_| fixed)?;
    let of = match name {
        "system" => "system library".to_owned(),
        _ => code(name),
    };
    Some(lay(word, &of, &[text.to_owned()]))
}

/// `${name}`.
fn lookup(doc: &Document, name: &str) -> std::option::Option<String> {
    if let Some(option) = name.strip_prefix("option.") {
        return declared(doc, &Name::Option(option.to_owned()));
    }
    let text = texts::lookup(name)?;
    Some(lay(&format!("${{{name}}}"), "lookup", &[text.to_owned()]))
}

/// What `name` is, if a table declares it.
fn declared(doc: &Document, name: &Name) -> std::option::Option<String> {
    let symbol = declaration(doc, name)?;
    // What it declares, without what a table below it adds.
    let table = &symbol.path[..2];
    let header = format!("Declared in {}.", code(&format!("[{}]", dotted(table))));
    Some(match name {
        Name::Option(name) => lay(name, "option", &option(doc, table)),
        Name::Feature(name) => {
            let option_table = ["option".to_owned(), name.clone()];
            let parts = match declaration(doc, &Name::Option(name.clone())) {
                Some(_) => {
                    let chosen = format!("The option {} picks which table applies.", code(name));
                    let mut parts = vec![header, chosen];
                    parts.extend(option(doc, &option_table));
                    parts
                }
                None => vec![header],
            };
            lay(name, "feature", &parts)
        }
        Name::Dependency(name) => {
            let is_lib = table[0] == "lib";
            // A library that says nothing is static.
            let text = match doc.value(table, "kind") {
                None if is_lib => texts::value("kind", LibKind::Static.as_str()),
                kind => kind
                    .as_ref()
                    .and_then(toml::Value::as_str)
                    .and_then(|kind| texts::value("kind", kind)),
            };
            let of = if is_lib { "library" } else { "dependency" };
            lay(name, of, &[header, text.unwrap_or_default().to_owned()])
        }
    })
}

/// The `doc`, type, values and defaults of the option of `table`.
fn option(doc: &Document, table: &[String]) -> Vec<String> {
    let value = |key: &str| doc.value(table, key);
    let doc_text = value("doc");
    let doc_text = doc_text.as_ref().and_then(toml::Value::as_str);
    let kind = value("type");
    let kind = kind.as_ref().and_then(toml::Value::as_str);
    let values = value("values");
    let values: Vec<String> = (values.as_ref())
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .map(code)
        .collect();
    // `default`, then those for some builds only.
    let mut keys = doc.keys(table);
    keys.sort_by_key(|key| key != "default");
    let defaults: Vec<String> = keys
        .iter()
        .filter_map(|key| {
            let condition = match key.strip_prefix("default") {
                Some("") => None,
                Some(rest) => Some(rest.strip_prefix('.')?),
                None => return None,
            };
            let value = match doc.value(table, key)? {
                toml::Value::String(string) => string,
                other => other.to_string(),
            };
            Some(match condition {
                Some(condition) => format!("{} for {}", code(&value), code(condition)),
                None => code(&value),
            })
        })
        .collect();
    let short = [
        kind.map(|kind| format!("Type: {}", code(kind))),
        (!values.is_empty()).then(|| format!("Values: {}", values.join(", "))),
        (!defaults.is_empty()).then(|| format!("Default: {}", defaults.join(", "))),
    ];
    vec![
        doc_text.map(escape).unwrap_or_default(),
        lines(short.into_iter().flatten()),
    ]
}

/// The segment `at` of the header that `word` is in.
fn header(doc: &Document, at: usize, word: &Word) -> std::option::Option<String> {
    let symbol = (doc.tables().iter())
        .find(|s| s.header.start <= word.bytes.start && word.bytes.end <= s.header.end)?;
    let path = &symbol.path;
    let name = path.get(at)?;
    // `[dependency.d.alias]` is the key `alias` written as a table.
    let table = match inline_table(doc, path) {
        Some((base, outer, _)) if at >= base.len() => {
            let kind = TableKind::of(base)?;
            return match at - base.len() {
                0 => key(kind, &[], outer),
                _ => inner_key(kind, outer, &path[base.len() + 1..at], name),
            };
        }
        Some((base, ..)) => base,
        None => path,
    };
    if at == 1 && (path[0] == "feature" || path[0] == "option") {
        let option = Name::Option(name.clone());
        if declaration(doc, &option).is_some() {
            return declared(doc, &option);
        }
    }
    let kind = schema::of_header(table)?;
    let written = &doc.text()[symbol.header.clone()];
    Some(lay(written, noun(kind), &[texts::table(kind).to_owned()]))
}

/// `path` as a header writes it.
fn dotted(path: &[String]) -> String {
    let segments: Vec<String> = path.iter().map(|name| segment(name)).collect();
    segments.join(".")
}

#[cfg(test)]
mod tests;
