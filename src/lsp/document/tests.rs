use std::path::Path;

use super::*;
use crate::config::flat::parse_located;
use crate::lsp::completion::complete;
use crate::lsp::definition::definition;
use crate::lsp::hover::hover;

/// The place at the `|` of `marked`, in a short form: the kind, the table, what
/// is around the word, and the word with its cursor. What every word must hold
/// is checked on the way.
fn at(marked: &str) -> String {
    let cursor = marked.find('|').expect("a cursor");
    let text = marked.replacen('|', "", 1);
    let place = Document::new(text.clone()).at(cursor);
    holds(&text, cursor, &place);
    show(&place)
}

fn holds(text: &str, cursor: usize, place: &Place) {
    let (Place::Header { word, .. }
    | Place::Key { word, .. }
    | Place::Value { word, .. }
    | Place::InlineKey { word, .. }) = place
    else {
        return;
    };
    // A cursor inside the byte order mark is moved behind it.
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let cursor = cursor.max(bom);
    assert!(
        word.bytes.start <= cursor && cursor <= word.bytes.end,
        "{cursor} is not in {word:?} of {text:?}"
    );
    assert_eq!(word.text, &text[word.bytes.clone()], "{text:?}");
    assert_eq!(word.typed, &text[word.bytes.start..cursor], "{text:?}");
    assert!(!word.text.contains('\n'), "{word:?}");
}

fn show(place: &Place) -> String {
    let word = |w: &Word| {
        let quote = if w.quoted { "\"" } else { "" };
        format!("{quote}{}|{}{quote}", w.typed, &w.text[w.typed.len()..])
    };
    match place {
        Place::Header { before, word: w } => {
            format!("header {} : {}", before.join("."), word(w))
        }
        Place::Key {
            table,
            before,
            word: w,
        } => format!(
            "key [{}] {} : {}",
            table.join("."),
            before.join("."),
            word(w)
        ),
        Place::Value {
            table,
            key,
            inside,
            in_array,
            word: w,
        } => format!(
            "value [{}] {key} {{{}}}{} : {}",
            table.join("."),
            inside.join("."),
            if *in_array { " array" } else { "" },
            word(w)
        ),
        Place::InlineKey {
            table,
            key,
            inside,
            written,
            word: w,
        } => format!(
            "inline [{}] {key} {{{}}} ({}) : {}",
            table.join("."),
            inside.join("."),
            written.join(" "),
            word(w)
        ),
        Place::Nothing => "nothing".to_owned(),
    }
}

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|&(marked, expected)| {
            let got = at(marked);
            (got != expected).then(|| format!("{marked:?}\n   got {got}\n  want {expected}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

fn path(dotted: &str) -> Vec<String> {
    dotted
        .split('.')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn tables(text: &str) -> Vec<String> {
    Document::new(text.to_owned())
        .tables()
        .iter()
        .map(|s| s.path.join("."))
        .collect()
}

fn keys(text: &str, table: &str) -> Vec<String> {
    Document::new(text.to_owned()).keys(&path(table))
}

#[test]
fn headers() {
    check(&[
        ("[|", "header  : |"),
        ("[|]", "header  : |"),
        ("[ | ]", "header  : |"),
        ("[li|", "header  : li|"),
        ("[li|]", "header  : li|"),
        ("[|lib]", "header  : |lib"),
        ("[li|b.a]", "header  : li|b"),
        ("[lib|.a]", "header  : lib|"),
        ("[lib.|]", "header lib : |"),
        ("[lib.|", "header lib : |"),
        ("[lib. |", "header lib : |"),
        ("[lib.|a]", "header lib : |a"),
        ("[lib.a|]", "header lib : a|"),
        ("[lib.a.test.|", "header lib.a.test : |"),
        ("[lib.a.test.un|it]\n", "header lib.a.test : un|it"),
        ("[\"lib\".\"a|b\"]", "header lib : \"a|b\""),
        ("[lib.\"a|]", "header lib : \"a|\""),
        ("[lib |]", "nothing"),
        ("[lib]|", "nothing"),
        ("[lib] |\n", "nothing"),
        ("|[lib]", "nothing"),
        ("  |[lib]", "nothing"),
        // Not a table that forge takes.
        ("[[|", "nothing"),
        ("[[bin|]]", "nothing"),
    ]);
}

#[test]
fn keys_at_the_cursor() {
    check(&[
        ("|", "key []  : |"),
        ("|\n[lib.a]\n", "key []  : |"),
        ("# top\n|\n[lib.a]\n", "key []  : |"),
        ("[lib.a]\n|", "key [lib.a]  : |"),
        ("[lib.a]\n  |\n", "key [lib.a]  : |"),
        ("[lib.a]\ndef|", "key [lib.a]  : def|"),
        ("[lib.a]\ndef|\n[lib.b]\n", "key [lib.a]  : def|"),
        ("[lib.a]\n|sources = []", "key [lib.a]  : |sources"),
        ("[lib.a]\nsour|ces = []", "key [lib.a]  : sour|ces"),
        ("[lib.a]\ndefines.pub|", "key [lib.a] defines : pub|"),
        ("[lib.a]\ndefines.|", "key [lib.a] defines : |"),
        (
            "[lib.a]\ndefines.|public = []",
            "key [lib.a] defines : |public",
        ),
        (
            "[lib.a]\ndefines.public.win| = []",
            "key [lib.a] defines.public : win|",
        ),
        ("[lib.a]\nremove.|", "key [lib.a] remove : |"),
        ("[lib.a]\n\"def|\" = []", "key [lib.a]  : \"def|\""),
        ("[lib.a]\nsources |", "nothing"),
        ("[lib.a]\nsources = [] |", "nothing"),
        ("[lib.a]\ndef x|", "nothing"),
    ]);
}

#[test]
fn values() {
    check(&[
        ("[lib.a]\nopt = |", "value [lib.a] opt {} : |"),
        ("[lib.a]\nopt =|\n[lib.b]", "value [lib.a] opt {} : |"),
        ("[lib.a]\nopt = sp|", "value [lib.a] opt {} : sp|"),
        ("[lib.a]\nopt = \"sp|", "value [lib.a] opt {} : \"sp|\""),
        ("[lib.a]\nopt = \"sp|\"", "value [lib.a] opt {} : \"sp|\""),
        (
            "[lib.a]\nopt = 'sp|ed'\n",
            "value [lib.a] opt {} : \"sp|ed\"",
        ),
        ("[lib.a]\nopt = \"|\"\n", "value [lib.a] opt {} : \"|\""),
        (
            "[lib.a]\nopt = \"|\n[lib.b]\n",
            "value [lib.a] opt {} : \"|\"",
        ),
        (
            "[lib.a]\nopt = \"sp|\r\nx = 1",
            "value [lib.a] opt {} : \"sp|\"",
        ),
        (
            "[lib.a]\nflags.public = [\"-O|2\"]",
            "value [lib.a] flags.public {} array : \"-O|2\"",
        ),
        ("[lib.a]\nopt = \"x\"|", "nothing"),
        ("[lib.a]\nopt = \"x\" |", "nothing"),
        ("[lib.a]\nopt = |\"x\"", "nothing"),
        ("= |", "nothing"),
    ]);
}

#[test]
fn values_in_arrays() {
    check(&[
        ("deps = [|", "value [] deps {} array : |"),
        ("deps = [|]", "value [] deps {} array : |"),
        ("deps = [\"a\", \"|", "value [] deps {} array : \"|\""),
        ("deps = [\"a\", \"|\"]", "value [] deps {} array : \"|\""),
        ("deps = [\"a\", |", "value [] deps {} array : |"),
        ("deps = [\"a\",|]", "value [] deps {} array : |"),
        ("deps = [\"a\", li|b]", "value [] deps {} array : li|b"),
        ("deps = [\"a\" |]", "nothing"),
        ("deps = []|", "nothing"),
        (
            "[lib.a]\ndeps = [\n  \"a\",\n  |\n]\n[lib.b]\n",
            "value [lib.a] deps {} array : |",
        ),
        (
            "[lib.a]\ndeps = [\n  \"a\",\n  \"b|\",\n]\n",
            "value [lib.a] deps {} array : \"b|\"",
        ),
        (
            "[lib.a]\ndeps = [\n  \"a\",\n  |\n\n[lib.b]\nsources = []\n",
            "value [lib.a] deps {} array : |",
        ),
        (
            "[lib.a]\nremove.flags = [\n  [\"-isystem\", \"d|\"],\n]\n",
            "value [lib.a] remove.flags {} array : \"d|\"",
        ),
    ]);
}

#[test]
fn inline_tables() {
    check(&[
        ("when = { |", "inline [] when {} () : |"),
        ("when = {|}", "inline [] when {} () : |"),
        ("when = { o| }", "inline [] when {} () : o|"),
        ("when = { o|s = \"x\" }", "inline [] when {} () : o|s"),
        ("when = { os |", "nothing"),
        ("when = { os = |", "value [] when {os} : |"),
        ("when = { os = \"|\" }", "value [] when {os} : \"|\""),
        ("when = { os = \"|", "value [] when {os} : \"|\""),
        ("when = { os = \"x\" |", "nothing"),
        ("when = { os = \"x\", |", "inline [] when {} (os) : |"),
        (
            "when = { os = \"x\", arch = \"y\", co| }",
            "inline [] when {} (os arch) : co|",
        ),
        ("when = {}|", "nothing"),
        ("alias = { arch = { |", "inline [] alias {arch} () : |"),
        (
            "alias = { arch = { x86_64 = \"|\" } }",
            "value [] alias {arch.x86_64} : \"|\"",
        ),
        ("alias = { arch.x8| }", "inline [] alias {arch} () : x8|"),
        (
            "alias = { arch.x86_64 = \"|\" }",
            "value [] alias {arch.x86_64} : \"|\"",
        ),
        (
            "when = { os = [\"linux\", \"|\"] }",
            "value [] when {os} array : \"|\"",
        ),
        (
            "[feature.x]\noptions = { A = false,\n  B = | }\n",
            "value [feature.x] options {B} : |",
        ),
        (
            "[feature.x]\noptions = {\n  A = false,\n  |\n}\n",
            "inline [feature.x] options {} (A) : |",
        ),
    ]);
}

/// The new last line of a value that is not closed is still in it.
#[test]
fn the_end_of_the_text() {
    check(&[
        ("deps = [\n|", "value [] deps {} array : |"),
        ("deps = [\n  \"a\",\n|", "value [] deps {} array : |"),
        ("when = {\n|", "inline [] when {} () : |"),
        ("doc = \"\"\"\n|", "nothing"),
        ("doc = \"\"\"text\n|", "nothing"),
        ("deps = []\n|", "key []  : |"),
        ("[lib.a]\nopt =\n|", "key [lib.a]  : |"),
    ]);
}

#[test]
fn junk_at_the_start_of_a_line() {
    check(&[
        (",|", "nothing"),
        ("{|", "nothing"),
        ("]|", "nothing"),
        ("}| ", "nothing"),
        ("\"a\" \"b|\"", "nothing"),
    ]);
}

/// `written` also has what is after the cursor.
#[test]
fn the_other_keys_of_an_inline_table() {
    check(&[
        ("when = { |, arch = \"y\" }", "inline [] when {} (arch) : |"),
        (
            "when = { os = \"x\", |, arch = \"y\" }",
            "inline [] when {} (os arch) : |",
        ),
        (
            "when = { o|s = \"x\", arch = \"y\" }",
            "inline [] when {} (arch) : o|s",
        ),
        ("when = { | arch = \"y\" }", "inline [] when {} (arch) : |"),
        (
            "alias = { ar|ch.x86 = \"y\", os.linux = { a = \"b\" } }",
            "inline [] alias {} (os.linux) : ar|ch",
        ),
    ]);
}

#[test]
fn comments_and_multi_line_strings() {
    check(&[
        ("# [lib|", "nothing"),
        ("[lib.a] # de|\n", "nothing"),
        ("[lib.a]\ndeps = [\n  # \"a|\n]\n", "nothing"),
        ("[lib.a]\nopt = |# x\n", "value [lib.a] opt {} : |"),
        ("[lib.a # c|", "nothing"),
        ("[# c|\n", "nothing"),
        ("opt = # c|", "nothing"),
        ("when = { # c|\n}", "nothing"),
        ("doc = \"\"\"|\"\"\"", "nothing"),
        ("doc = \"\"\"\n[li|]\n\"\"\"\n", "nothing"),
        ("doc = '''\nkey = |\n'''\n", "nothing"),
        ("doc = \"\"\"\nte|", "nothing"),
        ("doc = \"\"\"te|\n[lib.b]\n", "nothing"),
        ("doc = \"\"\"\ntext\n\"\"\"\n|", "key []  : |"),
        (
            "doc = \"\"\"\n[lib.b]\nsources = [|]\n",
            "value [lib.b] sources {} array : |",
        ),
    ]);
}

#[test]
fn byte_order_marks_and_line_ends() {
    check(&[
        ("\u{feff}|", "key []  : |"),
        ("|\u{feff}", "key []  : |"),
        ("\u{feff}[li|", "header  : li|"),
        ("\u{feff}[lib.a]\ndef|", "key [lib.a]  : def|"),
        ("[lib.a]\r\ndef|\r\n[lib.b]\r\n", "key [lib.a]  : def|"),
        ("[lib.a]\r\n|\r\n", "key [lib.a]  : |"),
        (
            "[lib.a]\r\ndeps = [\r\n|\r\n[lib.b]\r\n",
            "value [lib.a] deps {} array : |",
        ),
    ]);
}

#[test]
fn past_the_end_and_inside_a_character() {
    let doc = Document::new("a = \"é\"".to_owned());
    assert_eq!(show(&doc.at(100)), "nothing");
    // The second byte of `é` is taken as its first.
    assert_eq!(show(&doc.at(6)), "value [] a {} : \"|é\"");
}

#[test]
fn a_quote_that_is_not_closed_ends_with_its_entry() {
    check(&[
        ("deps = [\"|a]", "value [] deps {} array : \"|a\""),
        ("deps = [\"a|, x]", "value [] deps {} array : \"a|\""),
        ("when = { os = \"li| }", "value [] when {os} : \"li| \""),
        // The quote that closes is the one of the next entry.
        ("deps = [\"|, \"b\"]", "value [] deps {} array : \"|\""),
        (
            "deps = [\"x|, \"-Wall\"]",
            "value [] deps {} array : \"x|\"",
        ),
        ("deps = [\", \"|b\"]", "value [] deps {} array : |b"),
        ("deps = [\"a|\"b]", "value [] deps {} array : \"a|\""),
        ("deps = [\"a\"|\"b\"]", "nothing"),
    ]);
}

#[test]
fn tables_and_keys() {
    let text = "top = 1\n[workspace]\nname = \"a\"\n[lib.a]\nsources = [\n  \"a.c\",\n]\n\
                defines.public = []\nwhen = { os = \"x\" }\nhalf\n[lib.a.test.unit]\n\
                args = []\n[[bin]]\n";
    assert_eq!(
        tables(text),
        ["workspace", "lib.a", "lib.a.test.unit", "bin"]
    );
    assert_eq!(keys(text, ""), ["top"]);
    assert_eq!(keys(text, "lib.a"), ["sources", "defines.public", "when"]);
    assert_eq!(keys(text, "lib.a.test.unit"), ["args"]);
    assert_eq!(keys(text, "lib.b"), [""; 0]);

    let doc = Document::new(text.to_owned());
    assert_eq!(&text[doc.tables()[1].header.clone()], "[lib.a]");
    let doc = Document::new("[ lib . \"a\" ] # x\n[lib.b\n".to_owned());
    assert_eq!(doc.tables()[0].path, ["lib", "a"]);
    assert_eq!(doc.tables()[0].header, 0..13);
    assert_eq!(doc.tables()[1].header, 18..24);
}

/// What is typed on the line after `[lib.a]`, above the rest of a finished file.
const UNFINISHED: &[&str] = &[
    "def",
    "defines.",
    "opt =",
    "opt = sp",
    "opt = \"sp",
    "opt = 'sp",
    "deps = [",
    "deps = [\"",
    "deps = [\"a\",",
    "deps = [\"a]",
    "deps = [\n  \"a\",\n",
    "deps = [\n\n# and\n",
    "deps = [[",
    "when = {",
    "when = { os",
    "when = { os = \"",
    "alias = { arch = { x",
    "x = [ { a = [",
    "doc = \"\"\"",
    "doc = '''",
    "doc = \"\"\"\nsome text [\n",
    "doc = \"\"\"\nx = '''",
    "\"",
    "=",
    "]",
    "}",
    ",",
];

const BELOW: &str = "kind = \"static\"\nsources = [\n  \"a.c\",\n]\n\n[lib.b]\ndeps = [\"a\"]\n\
                     [bin.c]\nsources = []\n";

#[test]
fn an_unfinished_line_does_not_take_what_is_below() {
    for typed in UNFINISHED {
        let above = format!("[lib.a]\n{typed}\n");
        let text = format!("{above}{BELOW}");
        assert_eq!(tables(&text), ["lib.a", "lib.b", "bin.c"], "{typed:?}");
        let written = keys(&text, "lib.a");
        assert!(
            written.ends_with(&path("sources")),
            "{typed:?}: {written:?}"
        );
        assert!(
            written.contains(&"kind".to_owned()),
            "{typed:?}: {written:?}"
        );
        assert_eq!(keys(&text, "lib.b"), ["deps"], "{typed:?}");

        let doc = Document::new(text.clone());
        let cursor = text.find("deps = [\"a\"]\n[bin").unwrap() + "deps = [\"".len();
        assert_eq!(
            show(&doc.at(cursor)),
            "value [lib.b] deps {} array : \"|a\"",
            "{typed:?}"
        );

        // And above a table rather than above more keys.
        let text = format!("{above}[lib.b]\ndeps = []\n");
        assert_eq!(tables(&text), ["lib.a", "lib.b"], "{typed:?}");
        assert_eq!(keys(&text, "lib.b"), ["deps"], "{typed:?}");
    }
}

#[test]
fn an_open_string_ends_before_a_header_with_a_quoted_section() {
    let text = "[option.o]\ndoc = \"\"\"\n[\"lib\".b]\nsources = [\"b.c\"]\n";
    assert_eq!(keys(text, "option.o"), ["doc"]);
    assert_eq!(keys(text, "lib.b"), ["sources"]);
}

#[test]
fn an_unfinished_header_does_not_take_what_is_below() {
    for typed in ["[", "[li", "[lib.", "[lib.x", "[[", "[lib.x]]", "[\"x"] {
        let text = format!("[lib.a]\n{typed}\nkind = \"static\"\n[lib.b]\ndeps = []\n");
        let found = tables(&text);
        assert_eq!(found.last().unwrap(), "lib.b", "{typed:?}: {found:?}");
        assert_eq!(keys(&text, "lib.b"), ["deps"], "{typed:?}");
    }
    // A bracket alone names no table: what follows stays where it was.
    assert_eq!(keys("[lib.a]\n[\nkind = 1\n", "lib.a"), ["kind"]);
}

fn examples() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    let found: Vec<_> = walkdir::WalkDir::new(root)
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.file_name() == "project.toml")
        .map(|e| {
            let text = std::fs::read_to_string(e.path()).unwrap();
            (e.path().display().to_string(), text)
        })
        .collect();
    assert!(found.len() >= 7, "{}", found.len());
    found
}

/// Every question there is, at `offset` of `text`.
fn ask(text: &str, offset: usize) {
    let doc = Document::new(text.to_owned());
    holds(text, offset, &doc.at(offset));
    let at = doc.range(offset..offset).start;
    for item in complete(&doc, at) {
        let Range { start, end } = item.replace;
        assert_eq!((start.line, end.line), (at.line, at.line), "{item:?}");
        // There is no position between a `\r` and its `\n`.
        assert!(start.character <= at.character, "{item:?} {at:?}");
        assert!(at.character <= end.character, "{item:?} {at:?}");
    }
    point(&doc, offset);
    for table in doc.tables() {
        assert!(table.header.end <= text.len());
        for key in doc.keys(&table.path) {
            doc.value(&table.path, &key);
        }
        doc.range(table.header.clone());
    }
}

/// The hover and the definition at `offset`: in the text, and the hover around
/// the offset.
fn point(doc: &Document, offset: usize) {
    let at = doc.range(offset..offset).start;
    let within = |range: Range| {
        let (start, end) = (doc.offset(range.start), doc.offset(range.end));
        assert!(start <= end && end <= doc.text().len(), "{range:?}");
        (start, end)
    };
    if let Some((markdown, range)) = hover(doc, at) {
        let (start, end) = within(range);
        // There is no position between a `\r` and its `\n`.
        let asked = doc.offset(at);
        assert!(start <= asked && asked <= end, "{range:?} {offset}");
        assert!(!markdown.is_empty());
    }
    if let Some(range) = definition(doc, at) {
        within(range);
    }
}

#[test]
fn every_example_cut_anywhere_has_an_answer() {
    for (_, text) in examples() {
        let whole = Document::new(text.clone());
        for (end, _) in text.char_indices().chain([(text.len(), ' ')]) {
            ask(&text[..end], end);
            holds(&text, end, &whole.at(end));
            point(&whole, end);
        }
    }
}

/// Strings of the pieces of a manifest, in an order that nothing checks.
#[test]
fn any_text_has_an_answer() {
    const PIECES: &[&str] = &[
        "[", "]", "{", "}", "\"", "'", "\"\"\"", "'''", ",", ".", "=", "#", " ", " ", "\n", "\n",
        "\r\n", "\r", "\\", "lib", "a", "1", "é", "😀", "\u{feff}", "\t", "\0",
    ];
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for _ in 0..4000 {
        let text: String = (0..random(24))
            .map(|_| PIECES[random(PIECES.len())])
            .collect();
        let doc = Document::new(text.clone());
        for offset in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            holds(&text, offset, &doc.at(offset));
            point(&doc, offset);
        }
        ask(&text, text.len());
    }
}

#[test]
fn hostile_input_is_read_in_time_and_without_deep_recursion() {
    let many = 100_000;
    for piece in [
        "[",
        "{",
        "]",
        "[\n",
        "a = [\n",
        "a = {\n",
        "x = [",
        "{a=",
        "a.",
        "[a.",
        "\"",
        "\"\n",
        "\"\"\"\n",
        "'''\n",
        "a = \"\"\"\n",
        "x = \\\"\"\"\n",
        "x = [\"\"\"\n",
        ",",
        "\n",
        "# ",
    ] {
        for start in ["", "x = [", "x = {", "[", "a = \"\"\"\n"] {
            let text = format!("{start}{}", piece.repeat(many));
            let started = std::time::Instant::now();
            let doc = Document::new(text.clone());
            doc.at(text.len());
            doc.at(text.len() / 2);
            doc.keys(&[]);
            doc.value(&[], "a");
            doc.value(&[], "x");
            let end = doc.range(text.len()..text.len()).start;
            complete(&doc, end);
            for at in [text.len() / 2, text.len()] {
                let at = doc.range(at..at).start;
                hover(&doc, at);
                definition(&doc, at);
            }
            assert!(
                started.elapsed().as_secs() < 5,
                "{start:?} {piece:?}: {:?}",
                started.elapsed()
            );
        }
    }
}

/// On a finished file the reader finds the tables and keys that forge finds.
#[test]
fn finished_files_are_read_as_forge_reads_them() {
    let spread = "[feature.x]\noptions = { A = false,\n  B = true,\n}\nalias = { arch = {\n  \
                  x86_64 = \"x64\" } }\nflags = [\n  [1]\n]\nlist = [\n  [\n    \"a\"\n  ]\n]\n\
                  doc = \"\"\"\n[lib.no]\nno = 1\n\"\"\"\n\"quoted\" . 'key' = 1\n[lib.a]\n\
                  defines.public.windows = [\"X\"]\n";
    let fixture = include_str!("../../../tests/fixtures/spec_example.toml").to_owned();
    let more = [("spread", spread.to_owned()), ("spec", fixture)];
    for (name, text) in examples()
        .into_iter()
        .chain(more.map(|(n, t)| (n.to_owned(), t)))
    {
        let (read, lines) = parse_located(&text).unwrap();
        let doc = Document::new(text.clone());
        let mut tables: Vec<Vec<String>> = doc.tables().iter().map(|s| s.path.clone()).collect();
        tables.push(Vec::new());
        for table in &tables {
            let mut found = &read;
            for segment in table {
                found = found[segment].as_table().unwrap();
            }
            let written = doc.keys(table);
            for key in &written {
                assert!(
                    lines.key(&table.join("."), key).is_some(),
                    "{name}: {key} of {table:?}"
                );
            }
            for key in &written {
                // What is read alone is what forge reads.
                assert_eq!(
                    doc.value(table, key).as_ref(),
                    found.get(key),
                    "{name}: {key}"
                );
            }
            for (key, value) in found {
                // A table is one of the keys or a table of its own.
                let header = [&table[..], std::slice::from_ref(key)].concat();
                assert!(
                    written.contains(key)
                        || (value.is_table() && tables.iter().any(|t| t.starts_with(&header))),
                    "{name}: {key} of {table:?} is missing"
                );
            }
        }
        for table in doc.tables() {
            let line = doc.range(table.header.clone()).start.line as usize + 1;
            assert_eq!(lines.table(&table.path.join(".")), Some(line), "{name}");
        }
    }
}

#[test]
fn values_of_written_keys() {
    let doc = Document::new(
        "[option.simd]\nvalues = [\n  \"sse\", # old\n  \"avx\",\n]\ndoc = \"Vector units\" # why\n\
         half =\ntorn = [\"a\",\n[li\n"
            .to_owned(),
    );
    let of = |key| doc.value(&path("option.simd"), key);
    assert_eq!(of("doc").unwrap().as_str(), Some("Vector units"));
    let values = of("values").unwrap();
    assert_eq!(values.as_array().unwrap().len(), 2);
    // Not finished, or not there.
    assert_eq!(of("half"), None);
    assert_eq!(of("torn"), None);
    assert_eq!(of("missing"), None);
    assert_eq!(doc.value(&[], "doc"), None);
}
