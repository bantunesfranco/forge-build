use super::*;

/// The hover at the `|` of `marked`, and the word that it is for.
fn hovered(marked: &str) -> std::option::Option<(String, String)> {
    let cursor = marked.find('|').expect("a cursor");
    let doc = Document::new(marked.replacen('|', "", 1));
    let (markdown, range) = hover(&doc, doc.range(cursor..cursor).start)?;
    let (start, end) = (doc.offset(range.start), doc.offset(range.end));
    assert!(start <= cursor && cursor <= end, "{marked:?}");
    Some((markdown, doc.text()[start..end].to_owned()))
}

/// Each case: a text with a cursor, the word, the first line of the hover, and
/// a piece of the rest.
#[track_caller]
fn check(cases: &[(&str, &str, &str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|&(marked, word, title, piece)| {
            let got = hovered(marked);
            let right = got.as_ref().is_some_and(|(markdown, found)| {
                found == word && markdown.lines().next() == Some(title) && markdown.contains(piece)
            });
            (!right).then(|| format!("{marked:?}\n   got {got:?}\n  want {word} {title} {piece}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[track_caller]
fn none(cases: &[&str]) {
    for marked in cases {
        assert_eq!(hovered(marked), None, "{marked:?}");
    }
}

#[test]
fn escapes_are_read_as_forge_reads_them() {
    check(&[
        (
            "[lib.a]\n\"warn\\u0069|ngs\" = \"high\"",
            "warn\\u0069ngs",
            "**`warnings`** · library",
            "",
        ),
        (
            "[lib.a]\nkind = \"sh\\u0061|red\"",
            "sh\\u0061red",
            "**`shared`** · `kind`",
            "",
        ),
    ]);
    // In single quotes there are none.
    none(&["[lib.a]\n'warn\\u0069|ngs' = \"high\""]);
}

#[test]
fn the_layout() {
    let (markdown, _) = hovered("[bin.a]\nwarn|ings = \"high\"").unwrap();
    assert_eq!(
        markdown,
        "**`warnings`** · program\n\n\
         How many warnings the compiler gives for this target's own code. Dependencies are not \
         affected.\n\n\
         Takes: `off`, `default`, `high`, `all`  \n\
         Suffixes: a condition, such as `.windows`  \n\
         Default: what the compiler does by itself"
    );
    let (markdown, _) = hovered("[lib.a]\nde|fines = []").unwrap();
    assert!(
        markdown.ends_with(
            "Takes: a list of strings  \n\
             Suffixes: `.public` or `.private`, then a condition, such as `.windows`"
        ),
        "{markdown}"
    );
    let (markdown, _) = hovered("[lib.a]\nro|ot = \"\"").unwrap();
    assert!(!markdown.contains("Suffixes"), "{markdown}");
}

#[test]
fn keys() {
    check(&[
        ("[lib.a]\n|opt = 1", "opt", "**`opt`** · library", "profile"),
        (
            "[lib.a]\nopt| = 1",
            "opt",
            "**`opt`** · library",
            "Takes: `none`",
        ),
        ("[profile.p]\nop|t", "opt", "**`opt`** · profile", "speed"),
        ("[lib.a]\nki|nd", "kind", "**`kind`** · library", "`shared`"),
        (
            "[dependency.d]\nki|nd",
            "kind",
            "**`kind`** · dependency",
            "`cmake`",
        ),
        (
            "[bin.a]\nro|ot",
            "root",
            "**`root`** · program",
            "`sources`",
        ),
        (
            "[dependency.d]\nro|ot",
            "root",
            "**`root`** · dependency",
            "`files`",
        ),
        (
            "[test.t]\npro|grams",
            "programs",
            "**`programs`** · test",
            "a list",
        ),
        (
            "[option.o]\ndef|ault",
            "default",
            "**`default`** · option",
            "`--opt",
        ),
        (
            "[feature.f]\nwh|en = {}",
            "when",
            "**`when`** · feature",
            "a table",
        ),
        (
            "[feature.simd.avx]\ndef|ines",
            "defines",
            "**`defines`** · feature",
            "`/D`",
        ),
        (
            "[lib.a.test.t]\nti|meout",
            "timeout",
            "**`timeout`** · test",
            "\"30s\"",
        ),
        // As forge reads a quoted key.
        (
            "[lib.a]\n\"def|ines\" = []",
            "defines",
            "**`defines`** · library",
            "`-D`",
        ),
        // Keys of an inline table, and of one written as a table.
        (
            "[feature.f]\nwhen = { o|s = \"linux\" }",
            "os",
            "**`os`** · in `when`",
            "system",
        ),
        (
            "[feature.f.when]\nar|ch = \"arm\"",
            "arch",
            "**`arch`** · in `when`",
            "processor",
        ),
        (
            "[dependency.d]\nalias = { o|s = {} }",
            "os",
            "**`os`** · in `alias`",
            "`${os}`",
        ),
        (
            "[dependency.d]\nalias = { os = { mac|os = \"osx\" } }",
            "macos",
            "**`macos`** · condition",
            "macOS",
        ),
        (
            "[dependency.d.alias]\nos = { mac|os = \"osx\" }",
            "macos",
            "**`macos`** · condition",
            "macOS",
        ),
        (
            "[dependency.d.alias.arch]\nx86|_64 = \"x64\"",
            "x86_64",
            "**`x86_64`** · condition",
            "64-bit",
        ),
        (
            "[dependency.d]\nexpose = { tar|get = \"x\" }",
            "target",
            "**`target`** · in `expose`",
            "CMake",
        ),
        (
            "[workspace]\nrequires = { to|ol = \">=0.1\" }",
            "tool",
            "**`tool`** · in `requires`",
            "forge",
        ),
    ]);
    none(&[
        "[lib.a]\nno|pe = 1",
        "[lib.a]\nprogr|ams = []",
        "[other.a]\ndef|ines = []",
        "na|me = \"x\"",
        "[lib.a]\nx.def|ines = []",
        "[dependency.d]\noptions = { BUILD|_X = true }",
        "[dependency.d.options]\nBUILD|_X = true",
        "[dependency.d]\nalias = { os = { wind|ows_11 = \"x\" } }",
        "[feature.f]\nwhen = { kern|el = \"nt\" }",
    ]);
}

#[test]
fn the_segments_of_a_dotted_key() {
    let key = "defines.public.windows = []";
    let at = |cursor: &str| {
        format!(
            "[lib.a]\n{}",
            key.replacen(cursor, &format!("{cursor}|"), 1)
        )
    };
    check(&[
        (&at("def"), "defines", "**`defines`** · library", "macros"),
        (
            &at("pub"),
            "public",
            "**`public`** · visibility",
            "depends on",
        ),
        (
            &at("win"),
            "windows",
            "**`windows`** · condition",
            "Windows",
        ),
        (
            "[lib.a]\ndefines.pri|vate = []",
            "private",
            "**`private`** · visibility",
            "default",
        ),
        (
            "[lib.a]\nflags.gcc_|like = []",
            "gcc_like",
            "**`gcc_like`** · condition",
            "Apple clang",
        ),
        (
            "[lib.a]\nrem|ove.defines = []",
            "remove",
            "**`remove`** · removal",
            "NOMINMAX",
        ),
        (
            "[lib.a]\nremove.def|ines = []",
            "defines",
            "**`defines`** · library",
            "macros",
        ),
        (
            "[lib.a]\nremove.flags.ms|vc = []",
            "msvc",
            "**`msvc`** · condition",
            "cl",
        ),
        (
            "[profile.p]\nrem|ove",
            "remove",
            "**`remove`** · removal",
            "list",
        ),
        // What goes wrong after the cursor is not about this segment.
        (
            "[lib.a]\ndef|ines.windoze = []",
            "defines",
            "**`defines`** · library",
            "macros",
        ),
    ]);
    none(&[
        "[lib.a]\ndefines.windo|ze = []",
        "[lib.a]\nsources.pub|lic = []",
        "[lib.a]\nkind.win|dows = \"static\"",
        "[lib.a]\ndefines.windows.pub|lic = []",
        "[lib.a]\nremove.op|t = []",
        "[option.o]\nrem|ove.default = 1",
    ]);
}

#[test]
fn values_from_a_fixed_set() {
    check(&[
        (
            "[lib.a]\nwarnings = \"hi|gh\"",
            "high",
            "**`high`** · `warnings`",
            "`/W4` with MSVC, `-Wall -Wextra`",
        ),
        (
            "[profile.p]\nopt = \"m|ax\"",
            "max",
            "**`max`** · `opt`",
            "`-O3`",
        ),
        (
            "[lib.a]\nkind = \"sha|red\"",
            "shared",
            "**`shared`** · `kind`",
            "`<NAME>_SHARED`",
        ),
        (
            "[dependency.d]\nkind = \"cm|ake\"",
            "cmake",
            "**`cmake`** · `kind`",
            "CMake",
        ),
        (
            "[option.o]\ntype = \"en|um\"",
            "enum",
            "**`enum`** · `type`",
            "`values`",
        ),
        (
            "[workspace]\ncxx = \"2|0\"",
            "20",
            "**`20`** · `cxx`",
            "`/std:c++20`",
        ),
        (
            "[profile.p]\nlto = tr|ue",
            "true",
            "**`true`** · `lto`",
            "`-flto`",
        ),
        (
            "[lib.a]\nsystem.public = [\"open|gl\"]",
            "opengl",
            "**`opengl`** · system library",
            "`opengl32`",
        ),
        (
            "[lib.a]\nsystem.windows = [\"open|gl\"]",
            "opengl",
            "**`opengl`** · system library",
            "by this name",
        ),
        (
            "[feature.f]\nwhen = { os = \"wind|ows\" }",
            "windows",
            "**`windows`** · condition",
            "Windows",
        ),
        (
            "[feature.f.when]\ncompiler = \"msvc_|like\"",
            "msvc_like",
            "**`msvc_like`** · condition",
            "clang-cl",
        ),
    ]);
    none(&[
        "[lib.a]\nopt = \"fa|st\"",
        "[lib.a]\nsources = [\"a|.c\"]",
        "[lib.a]\nsystem = [\"winm|m\"]",
        "[lib.a]\noutput = \"hi|gh\"",
        "[feature.f]\nwhen = { arch = \"wind|ows\" }",
        "[dependency.d]\nalias = { os = { macos = \"os|x\" } }",
    ]);
}

/// An option, a feature for one of its values, one that is no option's, a
/// dependency and a library.
const DECLARED: &str = r#"[option.simd]
type = "enum"
values = ["sse", "avx"]
default = "sse"
default.arm64 = "neon"
doc = "Vector units, see [x](command:y)."
[option.werror]
type = "bool"
[feature.simd.avx]
[feature.extra]
[dependency.glm]
kind = "header-only"
[lib.engine]
[lib.net]
kind = "shared"
"#;

fn declared(rest: &str) -> String {
    format!("{DECLARED}{rest}")
}

const OPTION: &str = "**`simd`** · option\n\n\
    Vector units\\, see \\[x\\]\\(command\\:y\\)\\.\n\n\
    Type: `enum`  \n\
    Values: `sse`, `avx`  \n\
    Default: `sse`, `neon` for `arm64`";

#[test]
fn options() {
    for marked in [
        "[bin.a]\nflags = [\"-D${option.si|md}\"]",
        "[bin.a]\noptions = { A = \"${option.si|md}\" }",
    ] {
        let (markdown, word) = hovered(&declared(marked)).unwrap();
        assert_eq!(markdown, OPTION, "{marked}");
        assert_eq!(word, "${option.simd}");
    }
    for (from, to) in [
        ("[option.simd]", "[option.si|md]"),
        ("[feature.simd.avx]", "[feature.si|md.avx]"),
    ] {
        let (markdown, word) = hovered(&DECLARED.replacen(from, to, 1)).unwrap();
        assert_eq!((markdown.as_str(), word.as_str()), (OPTION, "simd"), "{to}");
    }
    let (markdown, _) = hovered(&declared("[bin.a]\nopt = \"${option.wer|ror}\"")).unwrap();
    assert_eq!(markdown, "**`werror`** · option\n\nType: `bool`");
    none(&[&declared("[bin.a]\nflags = [\"${option.no|pe}\"]")]);
}

#[test]
fn names_in_lists() {
    check(&[
        (
            &declared("[bin.a]\ndeps = [\"gl|m\"]"),
            "glm",
            "**`glm`** · dependency",
            "Only headers",
        ),
        (
            &declared("[bin.a]\ndeps.public = [\"eng|ine\"]"),
            "engine",
            "**`engine`** · library",
            "Declared in `[lib.engine]`",
        ),
        (
            &declared("[bin.a]\ndeps = [\"eng|ine\"]"),
            "engine",
            "**`engine`** · library",
            "static library",
        ),
        (
            &declared("[bin.a]\ndeps = [\"ne|t\"]"),
            "net",
            "**`net`** · library",
            "shared library",
        ),
        (
            &declared("[bin.a]\nremove.deps = [\"ne|t\"]"),
            "net",
            "**`net`** · library",
            "`[lib.net]`",
        ),
        (
            &declared("[bin.a]\nfeatures = [\"ext|ra\"]"),
            "extra",
            "**`extra`** · feature",
            "`[feature.extra]`",
        ),
        (
            &declared("[bin.a]\nfeatures = [\"si|md\"]"),
            "simd",
            "**`simd`** · feature",
            "Type: `enum`",
        ),
        (
            &declared("[bin.a]\nfeatures = [\"si|md\"]"),
            "simd",
            "**`simd`** · feature",
            "\\[x\\]\\(command",
        ),
    ]);
    none(&[
        &declared("[bin.a]\ndeps = [\"no|pe\"]"),
        &declared("[bin.a]\ndeps = [\"ext|ra\"]"),
        &declared("[bin.a]\nfeatures = [\"gl|m\"]"),
        &declared("[bin.a]\ndeps = [\"|\"]"),
        &declared("[profile.p]\ndeps = [\"gl|m\"]"),
    ]);
}

#[test]
fn lookups() {
    for name in texts::LOOKUPS {
        let marked = format!(
            "[dependency.d]\nlib_dir = \"lib/${{{}|{}}}/x\"",
            &name[..1],
            &name[1..]
        );
        let (markdown, word) = hovered(&marked).unwrap();
        assert_eq!(word, format!("${{{name}}}"));
        assert!(
            markdown.starts_with(&format!("**`{word}`** · lookup\n\n")),
            "{markdown}"
        );
    }
    check(&[
        (
            "[bin.a]\nflags = [\"${os}|${arch}\"]",
            "${arch}",
            "**`${arch}`** · lookup",
            "processor",
        ),
        (
            "[bin.a]\nflags = ['|${os}']",
            "${os}",
            "**`${os}`** · lookup",
            "system",
        ),
    ]);
    none(&[
        "[bin.a]\nflags = [\"a|b-${os}\"]",
        "[bin.a]\nflags = [\"${os}|\"]",
        "[bin.a]\nflags = [\"${no|pe}\"]",
        "[bin.a]\nflags = [\"${o|s\"]",
        "# ${o|s}",
    ]);
}

#[test]
fn headers() {
    check(&[
        (
            "[wor|kspace]",
            "workspace",
            "**`[workspace]`** · workspace",
            "whole project",
        ),
        (
            "[li|b.engine]",
            "lib",
            "**`[lib.engine]`** · library",
            "A library",
        ),
        (
            "[lib.eng|ine]",
            "engine",
            "**`[lib.engine]`** · library",
            "A library",
        ),
        (
            "[bin.ap|p]",
            "app",
            "**`[bin.app]`** · program",
            "A program",
        ),
        (
            "[lib.a.test.un|it]",
            "unit",
            "**`[lib.a.test.unit]`** · test",
            "`forge test`",
        ),
        (
            "[lib.a.te|st]",
            "test",
            "**`[lib.a.test]`** · test",
            "`forge test`",
        ),
        ("[te|st.t]", "test", "**`[test.t]`** · test", "`forge test`"),
        (
            "[profile.rel|ease]",
            "release",
            "**`[profile.release]`** · profile",
            "`-p`",
        ),
        (
            "[dependency.g|lm]",
            "glm",
            "**`[dependency.glm]`** · dependency",
            "`deps`",
        ),
        (
            "[feature.ext|ra]",
            "extra",
            "**`[feature.extra]`** · feature",
            "`features`",
        ),
        (
            "[opt|ion.o]",
            "option",
            "**`[option.o]`** · option",
            "`--opt",
        ),
        ("[li|b", "lib", "**`[lib`** · library", "A library"),
        (
            "[dependency.d.ali|as]",
            "alias",
            "**`alias`** · dependency",
            "`${os}`",
        ),
        (
            "[dependency.g|lm.alias]",
            "glm",
            "**`[dependency.glm.alias]`** · dependency",
            "`deps`",
        ),
        (
            "[dependency.d.alias.o|s]",
            "os",
            "**`os`** · in `alias`",
            "`${os}`",
        ),
    ]);
    none(&["[oth|er.x]", "[lib.a.no|pe]", "[|]", "[[li|b]]"]);
}

#[test]
fn nothing_to_say() {
    none(&[
        "|",
        "[lib.a]\n# def|ines\n",
        "[lib.a]\n|\n",
        "[lib.a]\nopt = |",
        "[lib.a]\ndefines = [\n  |\n]",
        "[lib.a]\nflags = [\"\"\"\n${o|s}\"\"\"]",
    ]);
}

/// Text of the manifest is no Markdown: nothing in it is a link, an image or a
/// tag.
#[test]
fn text_of_the_manifest_is_escaped() {
    let text = "[option.\"a`b\"]\ntype = \"enum\"\nvalues = [\"x\\ny\"]\n\
                doc = \"\"\"\n![i](u) <b> `c`\n\n    # d\r\ne\"\"\"\n[bin.a]\nwarnings = \"${option.a`|b}\"\n";
    let (markdown, _) = hovered(text).unwrap();
    assert_eq!(
        markdown,
        "**``a`b``** · option\n\n\
         \\!\\[i\\]\\(u\\) \\<b\\> \\`c\\`  \n  \n\\# d  \ne\n\n\
         Type: `enum`  \n\
         Values: `x y`"
    );
}
