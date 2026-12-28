//! The names that a manifest uses, and the tables that declare them.

use super::document::{Document, Place, Symbol, Word};
use super::schema::{self, NameKind, TableKind, Values};
use super::text::{Position, Range};
use crate::config::key::parse_key;

/// A name that a table can declare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Name {
    /// In `deps`: a library or a dependency.
    Dependency(String),
    /// In `features`.
    Feature(String),
    /// In `[feature.X]` or `${option.X}`.
    Option(String),
}

/// The header of the table that declares the name at the position.
pub fn definition(doc: &Document, at: Position) -> std::option::Option<Range> {
    let offset = doc.offset(at);
    let place = doc.at(offset);
    let lookup = match &place {
        Place::Value { word, .. } => lookup_at(word, offset),
        _ => None,
    };
    let name = match lookup {
        Some((lookup, _)) => Name::Option(lookup.strip_prefix("option.")?.to_owned()),
        None => name_at(doc, &place)?,
    };
    Some(doc.range(declaration(doc, &name)?.header.clone()))
}

/// The name that a list entry or a feature header at `place` is.
pub(super) fn name_at(doc: &Document, place: &Place) -> std::option::Option<Name> {
    match place {
        Place::Header { before, word } if before.len() == 1 && before[0] == "feature" => {
            Some(Name::Option(doc.decoded(word)))
        }
        Place::Value {
            table,
            key,
            inside,
            word,
            ..
        } if inside.is_empty() && !word.text.is_empty() => {
            let kind = TableKind::of(table)?;
            let rules = kind.rules();
            let parsed = parse_key(key, |name| rules.rule(name)).ok()?;
            match schema::values(kind, &parsed.name) {
                Values::Names(NameKind::Dependencies) => Some(Name::Dependency(doc.decoded(word))),
                Values::Names(NameKind::Features) => Some(Name::Feature(doc.decoded(word))),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The first table that declares `name`: rather its own header than one of a
/// table below it.
pub(super) fn declaration<'a>(doc: &'a Document, name: &Name) -> std::option::Option<&'a Symbol> {
    let (sections, name): (&[&str], &String) = match name {
        Name::Dependency(name) => (&["lib", "dependency"], name),
        Name::Feature(name) => (&["feature"], name),
        Name::Option(name) => (&["option"], name),
    };
    (doc.tables().iter())
        .filter(|s| {
            matches!(&s.path[..], [section, found, ..]
                if sections.contains(&section.as_str()) && found == name)
        })
        // The first of the equal ones.
        .min_by_key(|s| s.path.len() > 2)
}

/// The `${...}` of the string `word` that the byte `offset` is in: its name and
/// its bytes.
pub(super) fn lookup_at(
    word: &Word,
    offset: usize,
) -> std::option::Option<(&str, std::ops::Range<usize>)> {
    // Without quotes it is not a string.
    if !word.quoted {
        return None;
    }
    let cursor = offset.checked_sub(word.bytes.start)?;
    let mut from = 0;
    loop {
        let start = from + word.text[from..].find("${")?;
        let end = start + word.text[start..].find('}')? + 1;
        if (start..end).contains(&cursor) {
            let bytes = word.bytes.start + start..word.bytes.start + end;
            return Some((&word.text[start + 2..end - 1], bytes));
        }
        from = end;
    }
}

#[cfg(test)]
mod tests;
