//! What can be written at the cursor: what forge takes there, and the names
//! that the manifest declares.

use std::collections::BTreeSet;

use super::document::{Document, Place, Word};
use super::schema::{self, NameKind, TableKind, Values};
use super::text::{Position, Range};
use super::texts;
use crate::config::key::{Visibility, parse_key};
use crate::config::schema::{
    EXPOSE_KEYS, OPTION_TYPES, OptionType, REQUIRES_KEYS, Rules, TABLE_VALUED, TOP_LEVEL,
    source_allows,
};
use crate::config::types::DepKind;
use crate::config::vocab::{Arch, Axis, Compiler, CompilerCond, Os};
use crate::configure::BUILTIN_NAMES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// A table header, or the start of one.
    Table,
    Key,
    /// A visibility or a condition of a key.
    Suffix,
    Value,
    /// A name that the manifest declares.
    Name,
}

/// `insert` goes where `replace` is; the editor filters by `label`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub kind: ItemKind,
    pub detail: String,
    pub replace: Range,
    pub insert: String,
}

/// Everything that fits the place of `at`, whatever is typed there.
pub fn complete(doc: &Document, at: Position) -> Vec<Item> {
    let place = doc.at(doc.offset(at));
    let (Place::Header { word, .. }
    | Place::Key { word, .. }
    | Place::Value { word, .. }
    | Place::InlineKey { word, .. }) = &place
    else {
        return Vec::new();
    };
    // LSP also ends a line at a `\r` alone, and replaces on one line only.
    if word.text.contains('\r') {
        return Vec::new();
    }
    let cursor = Cursor { doc, word };
    let offers = match &place {
        Place::Header { before, .. } => cursor.header(before),
        Place::Key { table, before, .. } => cursor.keys(table, before),
        Place::Value {
            table,
            key,
            inside,
            in_array,
            ..
        } => {
            let mut offers = cursor.value(table, key, inside, *in_array);
            if *in_array {
                let listed: BTreeSet<String> = doc.listed(word).into_iter().collect();
                offers.retain(|offer| !listed.contains(&offer.label));
            }
            offers
        }
        Place::InlineKey {
            table,
            key,
            inside,
            written,
            ..
        } => cursor.inline_keys(table, key, inside, &written.iter().cloned().collect()),
        Place::Nothing => Vec::new(),
    };
    let mut replace = doc.range(word.bytes.clone());
    // A byte order mark puts the word after a cursor that is before it.
    if replace.start.line == at.line {
        replace.start.character = replace.start.character.min(at.character);
    }
    offers
        .into_iter()
        .map(|offer| Item {
            label: offer.label,
            kind: offer.kind,
            detail: texts::summary(offer.detail),
            replace,
            insert: offer.insert,
        })
        .collect()
}

/// An item, before it has its place.
struct Offer {
    label: String,
    kind: ItemKind,
    /// A text, of which the first sentence is shown.
    detail: &'static str,
    insert: String,
}

impl Offer {
    /// One that inserts its label.
    fn new(label: impl Into<String>, kind: ItemKind, detail: &'static str) -> Offer {
        let label = label.into();
        Offer {
            insert: label.clone(),
            label,
            kind,
            detail,
        }
    }
}

/// The word at the cursor, and the manifest around it.
struct Cursor<'a> {
    doc: &'a Document,
    word: &'a Word,
}

impl<'a> Cursor<'a> {
    /// What follows the word on its line, past the quote that closes it.
    fn after(&self) -> &'a str {
        let rest = &self.doc.text()[self.word.bytes.end..];
        let rest = rest.split(['\r', '\n']).next().unwrap_or_default();
        let rest = match self.word.quoted {
            true => rest.strip_prefix(['"', '\'']).unwrap_or(rest),
            false => rest,
        };
        rest.trim_start()
    }

    /// The segments that follow the word in its header or key, as far as they are
    /// written.
    fn following(&self) -> Vec<&'a str> {
        let rest = self.after();
        let rest = rest.split(['=', ']', '#']).next().unwrap_or_default();
        (rest.split('.').skip(1))
            .map(|segment| segment.trim().trim_matches(['"', '\'']))
            .take_while(|segment| !segment.is_empty())
            .collect()
    }

    /// The tables, but for the one whose header the cursor is in.
    fn others(&self) -> impl Iterator<Item = &'a [String]> {
        let doc = self.doc;
        let line = doc.range(self.word.bytes.clone()).start.line;
        doc.tables()
            .iter()
            .filter(move |s| doc.range(s.header.start..s.header.start).start.line != line)
            .map(|s| s.path.as_slice())
    }

    /// The names that the tables of `section` declare, each once, in order.
    fn declared(&self, section: &str) -> Vec<&'a str> {
        let mut seen = BTreeSet::new();
        self.others()
            .filter_map(|table| match table {
                [found, name, ..] if found == section => Some(name.as_str()),
                _ => None,
            })
            .filter(|name| !name.chars().any(char::is_control) && seen.insert(*name))
            .collect()
    }

    fn option_type(&self, option: &str) -> Option<OptionType> {
        let table = ["option".to_owned(), option.to_owned()];
        let value = self.doc.value(&table, "type")?;
        let name = value.as_str()?;
        OPTION_TYPES
            .iter()
            .find(|(found, _)| *found == name)
            .map(|&(_, ty)| ty)
    }

    /// What the option can be, where that is a list: it is what a feature of
    /// its name has tables for.
    fn option_values(&self, option: &str) -> Vec<String> {
        match self.option_type(option) {
            Some(OptionType::Bool) => vec!["true".to_owned(), "false".to_owned()],
            Some(OptionType::Enum) => {
                let table = ["option".to_owned(), option.to_owned()];
                let values = self.doc.value(&table, "values");
                values
                    .as_ref()
                    .and_then(toml::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(toml::Value::as_str)
                    .filter(|value| !value.chars().any(char::is_control))
                    .map(str::to_owned)
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// The kind of `table`, if keys go in it.
    fn kind(&self, table: &[String]) -> Option<TableKind> {
        // A feature that is an option's takes one table per value, and no keys.
        if let [section, name] = table
            && section == "feature"
            && self.doc.declares_option(name)
        {
            return None;
        }
        TableKind::of(table)
    }

    /// The keys that `table` has besides the one at the cursor.
    fn written(&self, table: &[String]) -> BTreeSet<String> {
        let keys = self.doc.other_keys(table, self.word.bytes.start);
        let mut keys: BTreeSet<String> = keys.into_iter().collect();
        // A table of its own writes its key too.
        keys.extend(
            (self.doc.tables().iter()).filter_map(|s| s.path.strip_prefix(table)?.first().cloned()),
        );
        keys
    }

    /// The headers, or what is left of one after the segments `before`.
    fn header(&self, before: &[String]) -> Vec<Offer> {
        let declared = |path: &[&str]| self.others().any(|table| table == path);
        let values = match before {
            [feature, option] if feature == "feature" => self.option_values(option),
            _ => Vec::new(),
        };
        // The segments of each, and whether a name has to follow them.
        let found: Vec<(Vec<&str>, bool)> = match before {
            [] => {
                let sections = TOP_LEVEL.iter().filter_map(|name| {
                    let named = TableKind::of(&[(*name).to_owned()]).is_none();
                    (named || !declared(&[name])).then(|| (vec![*name], named))
                });
                let tests = self.declared("lib");
                let tests = tests
                    .into_iter()
                    .map(|lib| (vec!["lib", lib, "test"], true));
                sections.chain(tests).collect()
            }
            [lib] if lib == "lib" => (self.declared("lib").into_iter())
                .map(|lib| (vec![lib, "test"], true))
                .collect(),
            [lib, _] if lib == "lib" => vec![(vec!["test"], true)],
            [feature] if feature == "feature" => (self.declared("option").into_iter())
                .filter(|option| {
                    let values = self.option_values(option);
                    (values.iter()).any(|value| !declared(&["feature", option, value]))
                })
                .map(|option| (vec![option], true))
                .collect(),
            [feature, option] if feature == "feature" => (values.iter())
                .filter(|value| !declared(&["feature", option, value]))
                .map(|value| (vec![value.as_str()], false))
                .collect(),
            [profile] if profile == "profile" => (BUILTIN_NAMES.iter())
                .filter(|name| !declared(&["profile", name]))
                .map(|name| (vec![*name], false))
                .collect(),
            _ => Vec::new(),
        };
        let more = self.after().starts_with('.');
        let following = self.following();
        found
            .into_iter()
            .filter_map(|(names, open)| {
                let dot = if open { "." } else { "" };
                let label = format!("{}{dot}", names.join("."));
                let written: Vec<String> = names.iter().map(|name| segment(name)).collect();
                let insert = if self.word.quoted {
                    // Within quotes there is one segment, written as it is.
                    let [name] = names[..] else { return None };
                    self.string(name)?
                } else if more {
                    // What follows has its dot, and needs a name before it. What
                    // of the names is there already is not written again.
                    let there = (1..names.len())
                        .find(|&at| following.starts_with(&names[at..]))
                        .unwrap_or(names.len());
                    if names.len() > 1 && there == names.len() && !following.is_empty() {
                        let whole: Vec<String> = (before.iter().map(String::as_str))
                            .chain(names.iter().chain(&following).copied())
                            .map(str::to_owned)
                            .collect();
                        schema::of_header(&whole)?;
                    }
                    open.then(|| written[..there].join("."))?
                } else {
                    format!("{}{dot}", written.join("."))
                };
                let path: Vec<String> = (before.iter().map(String::as_str))
                    .chain(names.iter().copied())
                    .map(str::to_owned)
                    .collect();
                let detail = schema::of_header(&path).map_or("table", texts::table);
                Some(Offer {
                    insert,
                    ..Offer::new(label, ItemKind::Table, detail)
                })
            })
            .collect()
    }

    /// Above the first table no key can go, so the headers are offered there,
    /// with their bracket.
    fn headers_above(&self) -> Vec<Offer> {
        let after = self.after();
        if self.word.quoted || !(after.is_empty() || after.starts_with('#')) {
            return Vec::new();
        }
        let mut offers = self.header(&[]);
        for offer in &mut offers {
            let close = if offer.insert.ends_with('.') { "" } else { "]" };
            offer.insert = format!("[{}{close}", offer.insert);
            // What is typed without a bracket has to begin the label.
            if self.word.text.is_empty() {
                offer.label.clone_from(&offer.insert);
            }
        }
        offers
    }

    /// A key or a segment of one, with its `=` unless there is one, or more of
    /// the key, or no room for it within quotes.
    fn key(&self, name: &str, kind: ItemKind, detail: &'static str) -> Offer {
        let mut offer = Offer::new(name, kind, detail);
        if !self.word.quoted && !self.after().starts_with(['=', '.']) {
            offer.insert.push_str(" = ");
        }
        offer
    }

    /// Where a key of `table` goes, after the segments `before` of it.
    fn keys(&self, table: &[String], before: &[String]) -> Vec<Offer> {
        if table.is_empty() {
            return match before {
                [] => self.headers_above(),
                _ => Vec::new(),
            };
        }
        if let Some((base, key, rest)) = inline_table(self.doc, table) {
            let inside = [rest, before].concat();
            return self.inline_keys(base, key, &inside, &self.written(table));
        }
        let Some(kind) = self.kind(table) else {
            return Vec::new();
        };
        let rules = kind.rules();
        let parses = |key: &str| parse_key(key, |name| rules.rule(name)).is_ok();
        let written = self.written(table);
        let candidates = if before.is_empty() || before == ["remove"] {
            (rules.names())
                .map(|name| (name, ItemKind::Key, key_detail(kind, name)))
                .collect()
        } else {
            suffixes()
        };
        let prefix: String = before.iter().map(|s| format!("{s}.")).collect();
        // The rest of the key stays, and has to fit what goes before it, unless
        // it fits nothing.
        let following: String = (self.following().iter()).map(|s| format!(".{s}")).collect();
        let fits = |segment: &str| parses(&format!("{prefix}{segment}{following}"));
        let any_fits = candidates.iter().any(|(segment, ..)| fits(segment));
        let mut offers: Vec<Offer> = candidates
            .into_iter()
            .filter_map(|(segment, item, detail)| {
                let key = format!("{prefix}{segment}");
                if !parses(&key)
                    || (any_fits && !fits(segment))
                    || self.ruled_out(table, kind, &key, &written)
                {
                    None
                } else if !written.contains(&key) {
                    Some(self.key(segment, item, detail))
                } else {
                    // Within quotes the key ends with them.
                    (!self.word.quoted && leads_on(rules, &key, &written))
                        .then(|| self.dotted(segment, item, detail))
                }
            })
            .collect();
        let removes = rules.names().any(|name| parses(&format!("remove.{name}")));
        if before.is_empty() && removes && (following.is_empty() || !any_fits || fits("remove")) {
            offers.push(self.dotted("remove", ItemKind::Key, texts::REMOVE));
        }
        offers
    }

    /// `name.`, which more of the key follows.
    fn dotted(&self, name: &str, kind: ItemKind, detail: &'static str) -> Offer {
        let dot = if self.after().starts_with('.') {
            ""
        } else {
            "."
        };
        Offer {
            insert: format!("{name}{dot}"),
            ..Offer::new(format!("{name}."), kind, detail)
        }
    }

    /// Whether forge would refuse the key `name` beside those that are written.
    fn ruled_out(
        &self,
        table: &[String],
        kind: TableKind,
        name: &str,
        written: &BTreeSet<String>,
    ) -> bool {
        match (kind, name) {
            (TableKind::Dependency, "git" | "rev" | "path") => {
                let kind = self.doc.value(table, "kind");
                let kind = kind.as_ref().and_then(toml::Value::as_str);
                let kind = kind.and_then(|kind| kind.parse().ok());
                let has = |key: &str| key == name || written.contains(key);
                !source_allows(
                    kind.unwrap_or(DepKind::Sources),
                    has("git"),
                    has("rev"),
                    has("path"),
                )
            }
            (TableKind::Option, "values") => self
                .option_type(&table[1])
                .is_some_and(|ty| ty != OptionType::Enum),
            _ => false,
        }
    }

    /// `value` as a string at the cursor: within the quotes it is in, or in its
    /// own. `None` if those cannot hold it.
    fn string(&self, value: &str) -> Option<String> {
        let text = self.doc.text();
        let holds = |quote| match quote {
            '\'' => !value.contains('\''),
            _ => !value.contains(['"', '\\']),
        };
        if self.word.quoted {
            let single = text[..self.word.bytes.start].ends_with('\'');
            return holds(if single { '\'' } else { '"' }).then(|| value.to_owned());
        }
        match text[self.word.bytes.end..].chars().next() {
            // A quote closes what has none to open it.
            Some(quote @ ('"' | '\'')) => holds(quote).then(|| format!("{quote}{value}")),
            _ => Some(toml::Value::from(value).to_string()),
        }
    }

    /// The strings `values`, each with its detail; `list` puts the brackets of
    /// a list around one.
    fn strings<'v>(
        &self,
        values: impl IntoIterator<Item = (&'v str, &'static str)>,
        kind: ItemKind,
        list: bool,
    ) -> Vec<Offer> {
        values
            .into_iter()
            .filter_map(|(value, detail)| {
                let mut insert = self.string(value)?;
                if list {
                    insert = format!("[{insert}]");
                }
                Some(Offer {
                    insert,
                    ..Offer::new(value, kind, detail)
                })
            })
            .collect()
    }

    /// `true` and `false`, as the values of the key `name`.
    fn bools(&self, name: &str) -> Vec<Offer> {
        if self.word.quoted {
            return Vec::new();
        }
        ["true", "false"]
            .map(|value| Offer::new(value, ItemKind::Value, value_detail(name, value)))
            .into()
    }

    /// Where the value of `key` goes, or an entry of it.
    fn value(&self, table: &[String], key: &str, inside: &[String], in_array: bool) -> Vec<Offer> {
        if let Some((base, outer, rest)) = inline_table(self.doc, table) {
            return self.value(base, outer, &within(rest, key, inside), in_array);
        }
        let Some(kind) = self.kind(table) else {
            return Vec::new();
        };
        let rules = kind.rules();
        let Ok(parsed) = parse_key(key, |name| rules.rule(name)) else {
            return Vec::new();
        };
        let name = parsed.name.as_str();
        if !inside.is_empty() || TABLE_VALUED.contains(&name) {
            return match inside {
                [axis] if name == "when" && !in_array => {
                    let names = axis_names(axis, true).into_iter();
                    let names = names.map(|name| (name, suffix_detail(name)));
                    self.strings(names, ItemKind::Value, false)
                }
                _ => Vec::new(),
            };
        }
        let list = rules.rule(name).is_some_and(|rule| rule.list);
        // forge refuses an array where no list goes, and a string where one does.
        if (in_array && !list) || (list && !in_array && self.word.quoted) {
            return Vec::new();
        }
        let list = list && !in_array;
        if kind == TableKind::Option && name == "default" {
            return match self.option_type(&table[1]) {
                Some(OptionType::Bool) => self.bools(name),
                _ => {
                    let values = self.option_values(&table[1]);
                    let values = values.iter().map(|value| (value.as_str(), "value"));
                    self.strings(values, ItemKind::Value, list)
                }
            };
        }
        // A name in `system.<condition>` is a library of that system.
        if name == "system" && parsed.condition.is_some() && !parsed.remove {
            return Vec::new();
        }
        match schema::values(kind, name) {
            Values::Bool => self.bools(name),
            Values::Fixed(values) => {
                let written = self.written(table);
                let has = |key: &str| written.contains(key);
                let values = values.into_iter().filter(|&value| match (kind, name) {
                    (TableKind::Dependency, "kind") if value == DepKind::System.as_str() => {
                        source_allows(DepKind::System, has("git"), has("rev"), has("path"))
                    }
                    // Only an enum takes the `values` that are written.
                    (TableKind::Option, "type") if has("values") => {
                        OPTION_TYPES.contains(&(value, OptionType::Enum))
                    }
                    _ => true,
                });
                let values = values.map(|value| (value, value_detail(name, value)));
                self.strings(values, ItemKind::Value, list)
            }
            Values::Names(names) => self.names(names, table, list),
            Values::Free => Vec::new(),
        }
    }

    fn names(&self, names: NameKind, table: &[String], list: bool) -> Vec<Offer> {
        let found: Vec<(&str, &'static str)> = match names {
            NameKind::Features => (self.declared("feature").into_iter())
                .map(|name| (name, "feature"))
                .collect(),
            NameKind::Dependencies => {
                // Not the target itself; a test of a library has that one already.
                let own = match table {
                    [section, name, ..] if section == "lib" || section == "dependency" => {
                        Some(name.as_str())
                    }
                    _ => None,
                };
                let bins: BTreeSet<&str> = self.declared("bin").into_iter().collect();
                let mut seen = BTreeSet::new();
                self.others()
                    .filter_map(|table| match table {
                        [section, name, ..] if section == "lib" => Some((name, "library")),
                        [section, name, ..] if section == "dependency" => {
                            Some((name, "dependency"))
                        }
                        _ => None,
                    })
                    .map(|(name, detail)| (name.as_str(), detail))
                    .filter(|&(name, _)| {
                        Some(name) != own
                            && !bins.contains(name)
                            && !name.chars().any(char::is_control)
                            && seen.insert(name)
                    })
                    .collect()
            }
        };
        self.strings(found, ItemKind::Name, list)
    }

    /// Where a key of the inline table of `key` goes; `inside` leads to it from
    /// there.
    fn inline_keys(
        &self,
        table: &[String],
        key: &str,
        inside: &[String],
        written: &BTreeSet<String>,
    ) -> Vec<Offer> {
        if let Some((base, outer, rest)) = inline_table(self.doc, table) {
            return self.inline_keys(base, outer, &within(rest, key, inside), written);
        }
        let Some(kind) = self.kind(table) else {
            return Vec::new();
        };
        let Ok(parsed) = parse_key(key, |name| kind.rules().rule(name)) else {
            return Vec::new();
        };
        let names: Vec<&str> = match (parsed.name.as_str(), inside) {
            ("when" | "alias", []) => Axis::ALL.iter().map(|axis| axis.as_str()).collect(),
            ("alias", [axis]) => axis_names(axis, false),
            ("requires", []) => REQUIRES_KEYS.to_vec(),
            ("expose", []) => EXPOSE_KEYS.to_vec(),
            _ => Vec::new(),
        };
        // Written already, by itself or as the start of a dotted key.
        let taken = |name: &str| {
            let dotted = inside.last().map(|last| format!("{last}.{name}"));
            [Some(name), dotted.as_deref()]
                .into_iter()
                .flatten()
                .any(|name| {
                    written.iter().any(|key| {
                        key.strip_prefix(name)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                    })
                })
        };
        // The names that an alias renames are those of conditions.
        let detail = |name: &str| match (parsed.name.as_str(), inside) {
            ("alias", [_]) => suffix_detail(name),
            _ => texts::inner(&parsed.name, name).unwrap_or("key"),
        };
        names
            .into_iter()
            .filter(|name| !taken(name))
            .map(|name| self.key(name, ItemKind::Key, detail(name)))
            .collect()
    }
}

/// `[dependency.d.alias]` writes the table that is the value of `alias` as one
/// of its own: the table of the key, the key, and what is within.
pub(super) fn inline_table<'a>(
    doc: &Document,
    table: &'a [String],
) -> Option<(&'a [String], &'a str, &'a [String])> {
    // Below a feature that is an option's are the values of the option, whatever
    // they are called.
    let variants = matches!(table, [section, name, ..]
        if section == "feature" && doc.declares_option(name));
    (1..table.len().min(5)).find_map(|at| {
        if variants && at == 2 {
            return None;
        }
        let kind = TableKind::of(&table[..at])?;
        let key = table[at].as_str();
        (TABLE_VALUED.contains(&key) && kind.rules().rule(key).is_some()).then(|| {
            let (base, within) = table.split_at(at);
            (base, key, &within[1..])
        })
    })
}

/// What leads from a key to a place in its value: the tables `above`, the key
/// written there, and what is within.
pub(super) fn within(above: &[String], key: &str, inside: &[String]) -> Vec<String> {
    let key = key.split('.').map(str::to_owned);
    (above.iter().cloned())
        .chain(key)
        .chain(inside.iter().cloned())
        .collect()
}

/// Whether forge takes a key that begins with `key` and is not written.
fn leads_on(rules: &Rules, key: &str, written: &BTreeSet<String>) -> bool {
    suffixes().iter().any(|(suffix, ..)| {
        let key = format!("{key}.{suffix}");
        parse_key(&key, |name| rules.rule(name)).is_ok()
            && (!written.contains(&key) || leads_on(rules, &key, written))
    })
}

/// What goes after a key: its visibility, then its condition.
fn suffixes() -> Vec<(&'static str, ItemKind, &'static str)> {
    let visibility = [Visibility::Public, Visibility::Private].map(Visibility::as_str);
    let conditions = (Os::ALL.iter().map(|c| c.as_str()))
        .chain(CompilerCond::ALL.iter().map(|c| c.as_str()))
        .chain(Arch::ALL.iter().map(|c| c.as_str()));
    (visibility.into_iter().chain(conditions))
        .map(|name| (name, ItemKind::Suffix, suffix_detail(name)))
        .collect()
}

fn key_detail(kind: TableKind, name: &str) -> &'static str {
    texts::key(kind, name).map_or("key", |text| text.what)
}

fn suffix_detail(name: &str) -> &'static str {
    (texts::visibility(name).or_else(|| texts::condition(name))).unwrap_or("suffix")
}

fn value_detail(key: &str, value: &str) -> &'static str {
    texts::value(key, value).unwrap_or("value")
}

/// The names on the axis `axis`; `groups` adds those of several compilers,
/// which a condition can be and an alias cannot.
pub(super) fn axis_names(axis: &str, groups: bool) -> Vec<&'static str> {
    match axis.parse() {
        Ok(Axis::Os) => Os::ALL.iter().map(|v| v.as_str()).collect(),
        Ok(Axis::Arch) => Arch::ALL.iter().map(|v| v.as_str()).collect(),
        Ok(Axis::Compiler) if groups => CompilerCond::ALL.iter().map(|v| v.as_str()).collect(),
        Ok(Axis::Compiler) => Compiler::ALL.iter().map(|v| v.as_str()).collect(),
        Err(_) => Vec::new(),
    }
}

/// `name` as a segment of a header.
pub(super) fn segment(name: &str) -> String {
    let bare = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    match bare {
        true => name.to_owned(),
        false => toml::Value::from(name).to_string(),
    }
}

#[cfg(test)]
mod tests;
