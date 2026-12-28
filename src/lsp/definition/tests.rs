use super::*;

/// The header that the name at the `|` of `marked` leads to.
fn found(marked: &str) -> std::option::Option<String> {
    let cursor = marked.find('|').expect("a cursor");
    let doc = Document::new(marked.replacen('|', "", 1));
    let range = definition(&doc, doc.range(cursor..cursor).start)?;
    let (start, end) = (doc.offset(range.start), doc.offset(range.end));
    // The line, so that two headers of one name are told apart.
    Some(format!("{} {}", range.start.line, &doc.text()[start..end]))
}

const DECLARED: &str = r#"[option.simd]
[feature.simd.avx]
[feature.simd.sse]
[feature.extra.when]
[feature.extra]
[dependency.glm.alias]
[dependency.glm]
[dependency.bare.alias]
[lib.engine.test.unit]
[lib.engine]
[lib.engine]
[dependency."my dep"]
"#;

#[test]
fn from_a_name_to_the_table_that_declares_it() {
    for (rest, expected) in [
        ("[bin.a]\ndeps = [\"eng|ine\"]", "9 [lib.engine]"),
        ("[bin.a]\ndeps.public = [\"g|lm\"]", "6 [dependency.glm]"),
        ("[bin.a]\ndeps = [\"ba|re\"]", "7 [dependency.bare.alias]"),
        (
            "[bin.a]\ndeps = [\"my| dep\"]",
            "11 [dependency.\"my dep\"]",
        ),
        ("[bin.a]\nfeatures = [\"ext|ra\"]", "4 [feature.extra]"),
        ("[bin.a]\nfeatures = [\"si|md\"]", "1 [feature.simd.avx]"),
        ("[bin.a]\nopt = \"${option.si|md}\"", "0 [option.simd]"),
        (
            "[bin.a]\nflags = [\"-I/${os}/${opt|ion.simd}\"]",
            "0 [option.simd]",
        ),
        ("[feature.si|md.neon]", "0 [option.simd]"),
        // Written with an escape.
        ("[bin.a]\ndeps = [\"\\u0065ng|ine\"]", "9 [lib.engine]"),
        (
            "[bin.a]\nfeatures = [\"\\u0065xt|ra\"]",
            "4 [feature.extra]",
        ),
    ] {
        let text = format!("{DECLARED}{rest}");
        assert_eq!(found(&text).as_deref(), Some(expected), "{rest}");
    }
    // Also what is declared further down.
    assert_eq!(
        found("[bin.a]\ndeps = [\"en|gine\"]\n[lib.engine]").as_deref(),
        Some("2 [lib.engine]")
    );
}

#[test]
fn what_leads_nowhere() {
    for rest in [
        // Not declared, or not as what the key names.
        "[bin.a]\ndeps = [\"no|pe\"]",
        "[bin.a]\ndeps = [\"sim|d\"]",
        "[bin.a]\nfeatures = [\"gl|m\"]",
        "[bin.a]\nopt = \"${option.no|pe}\"",
        "[bin.a]\nopt = \"${o|s}\"",
        "[feature.ext|ra]",
        // Not a name that another table declares.
        "[bin.a]\nsources = [\"eng|ine\"]",
        "[bin.a]\noutput = \"eng|ine\"",
        "[bin.a]\nde|ps = []",
        "[bin.a]\n# eng|ine",
        "[lib.eng|ine]",
        "[option.si|md]",
        "[fea|ture.simd.avx]",
        "[feature.simd.a|vx]",
        "[profile.p]\ndeps = [\"eng|ine\"]",
    ] {
        assert_eq!(found(&format!("{DECLARED}{rest}")), None, "{rest}");
    }
}
