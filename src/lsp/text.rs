//! Positions as editors give them, and the byte offsets they stand for.

/// LSP's: from 0, `character` in UTF-16 units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// Where each line of a text starts. A line ends with `\n`, `\r\n` or `\r`.
#[derive(Debug, Clone)]
pub(super) struct Lines(Vec<usize>);

impl Lines {
    pub(super) fn new(text: &str) -> Lines {
        let bytes = text.as_bytes();
        let ends = |i: usize| match bytes[i] {
            b'\n' => true,
            b'\r' => bytes.get(i + 1) != Some(&b'\n'),
            _ => false,
        };
        let starts = (0..bytes.len()).filter(|&i| ends(i)).map(|i| i + 1);
        Lines(std::iter::once(0).chain(starts).collect())
    }

    /// The byte offset of `at`. Past the end of its line is the end of that
    /// line, past the last line the end of the text.
    pub(super) fn offset(&self, text: &str, at: Position) -> usize {
        let Some(&start) = self.0.get(at.line as usize) else {
            return text.len();
        };
        let mut units = 0;
        for (i, c) in text[start..].char_indices() {
            units += c.len_utf16();
            if matches!(c, '\r' | '\n') || units > at.character as usize {
                return start + i;
            }
        }
        text.len()
    }

    pub(super) fn position(&self, text: &str, offset: usize) -> Position {
        let mut offset = boundary(text, offset);
        if text[..offset].ends_with('\r') && text[offset..].starts_with('\n') {
            offset -= 1;
        }
        let line = self.0.partition_point(|&start| start <= offset) - 1;
        Position {
            line: line as u32,
            character: text[self.0[line]..offset].encode_utf16().count() as u32,
        }
    }
}

/// `offset` in the text, at the start of the character that it is in.
pub(super) fn boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[cfg(test)]
mod tests {
    use crate::lsp::document::Document;

    use super::*;

    fn position(line: u32, character: u32) -> Position {
        Position { line, character }
    }

    #[test]
    fn characters_are_counted_in_utf16_units() {
        // `é` is 2 bytes and 1 unit, `😀` 4 bytes and 2 units.
        let doc = Document::new("é😀x\r\n# é\nlast".to_owned());
        for (offset, line, character) in [
            (0, 0, 0),
            (2, 0, 1),
            (6, 0, 3),
            (7, 0, 4),
            (9, 1, 0),
            (13, 1, 3),
            (14, 2, 0),
            (18, 2, 4),
        ] {
            assert_eq!(doc.offset(position(line, character)), offset, "{offset}");
            assert_eq!(
                doc.range(offset..offset).start,
                position(line, character),
                "{offset}"
            );
        }
        assert_eq!(
            doc.range(2..13),
            Range {
                start: position(0, 1),
                end: position(1, 3)
            }
        );
        // Between the halves of a character is its start.
        assert_eq!(doc.offset(position(0, 2)), 2);
    }

    #[test]
    fn past_the_end_is_the_end() {
        let doc = Document::new("ab\r\ncd\n".to_owned());
        assert_eq!(doc.offset(position(0, 99)), 2);
        assert_eq!(doc.offset(position(1, 99)), 6);
        assert_eq!(doc.offset(position(2, 0)), 7);
        assert_eq!(doc.offset(position(2, 5)), 7);
        assert_eq!(doc.offset(position(99, 0)), 7);
        assert_eq!(doc.range(7..99).end, position(2, 0));
        assert_eq!(Document::new(String::new()).offset(position(0, 1)), 0);
    }

    #[test]
    fn offset_and_range_undo_each_other() {
        let text = "\u{feff}a = \"é😀\"\r\n\r\nb\rc\n\n";
        let doc = Document::new(text.to_owned());
        for offset in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let at = doc.range(offset..offset).start;
            // There is no position between a `\r` and its `\n`.
            let between =
                offset > 0 && text[..offset].ends_with('\r') && text[offset..].starts_with('\n');
            assert_eq!(doc.offset(at), offset - usize::from(between), "{offset}");
        }
    }
}
