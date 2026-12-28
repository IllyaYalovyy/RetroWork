//! Conversion between the positions servers use and the points of a text.
//!
//! A server counts lines from 0 and columns in UTF-16 code units, unless it
//! agreed in `initialize` to count characters. [`TextPoint`]s count both from
//! 1, with columns in characters.

use lsp_types::{Position, PositionEncodingKind};
use retrowork_platform::TextPoint;
use ropey::{LineType, Rope, RopeSlice};
use serde::{Deserialize, Serialize};

/// How a server counts columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoding {
    /// UTF-16 code units, the protocol's default.
    #[default]
    Utf16,
    /// Characters.
    Utf32,
}

impl Encoding {
    /// The encoding a server chose in its `initialize` result.
    pub(crate) fn chosen(kind: Option<&PositionEncodingKind>) -> Self {
        if kind == Some(&PositionEncodingKind::UTF32) {
            Self::Utf32
        } else {
            Self::Utf16
        }
    }

    /// The encodings offered to servers, most preferred first.
    pub(crate) fn offered() -> Vec<PositionEncodingKind> {
        vec![PositionEncodingKind::UTF32, PositionEncodingKind::UTF16]
    }

    /// The position that the byte `offset` of `text` has for the server.
    pub fn position(self, text: &Rope, offset: usize) -> Position {
        position_at(text, offset, self)
    }

    /// The byte of `text` at a server's `position`, if there is such a place.
    pub fn offset(self, text: &Rope, position: Position) -> Option<usize> {
        offset(text, position, self).ok()
    }

    fn units(self, character: char) -> usize {
        match self {
            Self::Utf16 => character.len_utf16(),
            Self::Utf32 => 1,
        }
    }
}

/// The point of a server's `position` in `text`. A line past the end means
/// the end of the text; a column past the end of its line, the line's end.
/// Without the text, UTF-16 columns are taken as characters, which is exact
/// unless the line has characters outside the Basic Multilingual Plane.
pub(crate) fn point(text: Option<&Rope>, position: Position, encoding: Encoding) -> TextPoint {
    let line = position.line as usize;
    let Some(text) = text else {
        return TextPoint::new(line + 1, position.character as usize + 1);
    };
    let last = text.len_lines(LineType::LF_CR) - 1;
    if line > last {
        return TextPoint::new(last + 1, line_chars(text, last).count() + 1);
    }
    let mut units = 0;
    let mut column = 0;
    for character in line_chars(text, line) {
        if units >= position.character as usize {
            break;
        }
        units += encoding.units(character);
        column += 1;
    }
    TextPoint::new(line + 1, column + 1)
}

/// The server position of `point` in `text`, clamped to the text like
/// [`point`].
pub(crate) fn position(text: &Rope, point: TextPoint, encoding: Encoding) -> Position {
    let last = text.len_lines(LineType::LF_CR) - 1;
    let line = point.line.saturating_sub(1).min(last);
    let content = line_content(text, line);
    let column = point.column.saturating_sub(1).min(content.len_chars());
    let character = match encoding {
        Encoding::Utf16 => content.byte_to_utf16_idx(content.char_to_byte_idx(column)),
        Encoding::Utf32 => column,
    };
    Position::new(line as u32, character as u32)
}

/// Encodes a byte offset using the server's line breaks and column units.
/// The byte between CR and LF maps to the preceding line's end.
pub(crate) fn position_at(text: &Rope, offset: usize, encoding: Encoding) -> Position {
    let mut offset = text.floor_char_boundary(offset.min(text.len()));
    if offset > 0 && text.get_byte(offset) == Some(b'\n') && text.byte(offset - 1) == b'\r' {
        offset -= 1;
    }
    let line = text.byte_to_line_idx(offset, LineType::LF_CR);
    let character: usize = text
        .slice(line_start(text, offset)..offset)
        .chars()
        .map(|character| encoding.units(character))
        .sum();
    Position::new(line as u32, character as u32)
}

/// The word of letters, digits and underscores at `point`, or before it.
pub(crate) fn word_at(text: &Rope, point: TextPoint) -> String {
    let (line, start, end) = word_columns(text, point);
    line[start..end].iter().collect()
}

/// The point where the word at `point` starts; `point` itself if there is
/// no word before it.
pub(crate) fn word_start(text: &Rope, point: TextPoint) -> TextPoint {
    TextPoint::new(point.line, word_columns(text, point).1 + 1)
}

/// The characters of the line of `point` and the zero-based columns where
/// its word starts and ends.
fn word_columns(text: &Rope, point: TextPoint) -> (Vec<char>, usize, usize) {
    let last = text.len_lines(LineType::LF_CR) - 1;
    let line: Vec<char> = line_chars(text, point.line.saturating_sub(1).min(last)).collect();
    let is_word = |character: &char| character.is_alphanumeric() || *character == '_';
    let at = point.column.saturating_sub(1).min(line.len());
    let before = line[..at].iter().rev().take_while(|c| is_word(c)).count();
    let after = line[at..].iter().take_while(|c| is_word(c)).count();
    (line, at - before, at + after)
}

/// Why a server position is not a place in a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Misplaced {
    /// Its line is past the end of the text.
    PastEnd,
    /// Its column is inside a character, such as between the two UTF-16 units
    /// of a character outside the Basic Multilingual Plane.
    InsideCharacter,
}

/// The byte offset in `text` of a server `position`. A column past the end
/// of its line means the line's end.
pub(crate) fn offset(
    text: &Rope,
    position: Position,
    encoding: Encoding,
) -> Result<usize, Misplaced> {
    let line = position.line as usize;
    if line >= text.len_lines(LineType::LF_CR) {
        return Err(Misplaced::PastEnd);
    }
    let (mut units, mut bytes) = (0, 0);
    for character in line_chars(text, line) {
        if units >= position.character as usize {
            break;
        }
        units += encoding.units(character);
        bytes += character.len_utf8();
    }
    if units > position.character as usize {
        return Err(Misplaced::InsideCharacter);
    }
    Ok(text.line_to_byte_idx(line, LineType::LF_CR) + bytes)
}

/// The point of byte `offset` in `text`.
pub(crate) fn point_at(text: &Rope, offset: usize) -> TextPoint {
    let line = text.byte_to_line_idx(offset, LineType::LF_CR);
    let before = text.slice(line_start(text, offset)..offset);
    TextPoint::new(line + 1, before.chars().count() + 1)
}

/// The byte offset where the line of byte `offset` starts.
pub(crate) fn line_start(text: &Rope, offset: usize) -> usize {
    let line = text.byte_to_line_idx(offset, LineType::LF_CR);
    text.line_to_byte_idx(line, LineType::LF_CR)
}

/// The characters of one line, without its line break.
fn line_chars(text: &Rope, line: usize) -> impl Iterator<Item = char> + '_ {
    line_content(text, line).chars()
}

/// The line content without its LF, CRLF, or CR terminator.
pub(crate) fn line_content(text: &Rope, line: usize) -> RopeSlice<'_> {
    let line = text.line(line, LineType::LF_CR);
    let mut end = line.len();
    if end > 0 && line.byte(end - 1) == b'\n' {
        end -= 1;
    }
    if end > 0 && line.byte(end - 1) == b'\r' {
        end -= 1;
    }
    line.slice(..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_columns_count_surrogate_pairs_twice() {
        let text = Rope::from_str("fn é() {}\n// 🚀 x\r\nlast");
        let utf16 =
            |line, character| point(Some(&text), Position::new(line, character), Encoding::Utf16);
        assert_eq!(utf16(0, 4), TextPoint::new(1, 5));
        // The rocket takes two UTF-16 units and one character.
        assert_eq!(utf16(1, 6), TextPoint::new(2, 6));
        assert_eq!(
            point(Some(&text), Position::new(1, 5), Encoding::Utf32),
            TextPoint::new(2, 6)
        );
        assert_eq!(
            position(&text, TextPoint::new(2, 6), Encoding::Utf16),
            Position::new(1, 6)
        );
        assert_eq!(
            position(&text, TextPoint::new(2, 6), Encoding::Utf32),
            Position::new(1, 5)
        );
    }

    #[test]
    fn positions_outside_the_text_are_clamped() {
        let text = Rope::from_str("ab\ncd");
        assert_eq!(
            point(Some(&text), Position::new(0, 99), Encoding::Utf16),
            TextPoint::new(1, 3)
        );
        assert_eq!(
            point(Some(&text), Position::new(7, 0), Encoding::Utf16),
            TextPoint::new(2, 3)
        );
        assert_eq!(
            position(&text, TextPoint::new(9, 9), Encoding::Utf16),
            Position::new(1, 2)
        );
        assert_eq!(
            position(&text, TextPoint::new(0, 0), Encoding::Utf16),
            Position::new(0, 0)
        );
        // Without the text, columns are trusted.
        assert_eq!(
            point(None, Position::new(4, 2), Encoding::Utf16),
            TextPoint::new(5, 3)
        );
    }

    #[test]
    fn the_word_at_a_point_includes_both_sides() {
        let text = Rope::from_str("let greet_name = 1;\n");
        assert_eq!(word_at(&text, TextPoint::new(1, 8)), "greet_name");
        assert_eq!(word_at(&text, TextPoint::new(1, 15)), "greet_name");
        assert_eq!(word_at(&text, TextPoint::new(1, 16)), "");
        assert_eq!(word_at(&text, TextPoint::new(1, 99)), "");
        assert_eq!(word_at(&text, TextPoint::new(5, 1)), "");
    }

    #[test]
    fn a_word_starts_where_its_first_letter_is() {
        let text = Rope::from_str("let greet_name = 1;\n");
        assert_eq!(
            word_start(&text, TextPoint::new(1, 8)),
            TextPoint::new(1, 5)
        );
        assert_eq!(
            word_start(&text, TextPoint::new(1, 16)),
            TextPoint::new(1, 16)
        );
    }

    #[test]
    fn offsets_count_bytes_by_the_servers_columns() {
        let text = Rope::from_str("é🚀x\nsecond");
        let at =
            |line, character, encoding| offset(&text, Position::new(line, character), encoding);
        // The accent takes two bytes, the rocket four bytes and two UTF-16 units.
        assert_eq!(at(0, 3, Encoding::Utf16), Ok(6));
        assert_eq!(at(0, 2, Encoding::Utf32), Ok(6));
        assert_eq!(at(0, 99, Encoding::Utf16), Ok(7));
        assert_eq!(at(1, 3, Encoding::Utf16), Ok(11));
        assert_eq!(at(2, 0, Encoding::Utf16), Err(Misplaced::PastEnd));
        // A column between the two units of the rocket is not a place.
        assert_eq!(at(0, 2, Encoding::Utf16), Err(Misplaced::InsideCharacter));
    }

    #[test]
    fn byte_positions_respect_lf_crlf_and_lone_carriage_returns() {
        let text = Rope::from_str("é🦀\r\nA\rB\n");
        let at = |offset| position_at(&text, offset, Encoding::Utf16);
        assert_eq!(at(6), Position::new(0, 3));
        assert_eq!(at(7), Position::new(0, 3));
        assert_eq!(at(8), Position::new(1, 0));
        assert_eq!(at(9), Position::new(1, 1));
        assert_eq!(at(10), Position::new(2, 0));
        assert_eq!(at(11), Position::new(2, 1));
        assert_eq!(at(12), Position::new(3, 0));
        assert_eq!(position_at(&text, 6, Encoding::Utf32), Position::new(0, 2));
    }

    #[test]
    fn points_count_characters_from_one() {
        let text = Rope::from_str("é🚀x\nsecond");
        assert_eq!(point_at(&text, 0), TextPoint::new(1, 1));
        assert_eq!(point_at(&text, 6), TextPoint::new(1, 3));
        assert_eq!(point_at(&text, 9), TextPoint::new(2, 2));
    }

    #[test]
    fn servers_that_choose_characters_are_recognized() {
        assert_eq!(
            Encoding::chosen(Some(&PositionEncodingKind::UTF32)),
            Encoding::Utf32
        );
        assert_eq!(
            Encoding::chosen(Some(&PositionEncodingKind::UTF8)),
            Encoding::Utf16
        );
        assert_eq!(Encoding::chosen(None), Encoding::Utf16);
        assert_eq!(Encoding::offered()[0], PositionEncodingKind::UTF32);
    }
}
