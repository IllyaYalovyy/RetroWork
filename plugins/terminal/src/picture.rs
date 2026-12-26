//! What a view draws of a screen.

use alacritty_terminal::{
    Term,
    event::EventListener,
    grid::Dimensions,
    index::Column,
    term::{
        TermMode,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, CursorShape, NamedColor},
};

/// The flags of a cell that are about how its character looks.
const LOOKS: Flags = Flags::BOLD
    .union(Flags::ITALIC)
    .union(Flags::DIM)
    .union(Flags::STRIKEOUT)
    .union(Flags::ALL_UNDERLINES);

/// The part of the text that is on the screen at one time.
#[derive(Clone, Debug)]
pub struct Picture {
    /// What there is to draw in each row, from the left. The cells between two
    /// parts are empty.
    pub rows: Vec<Vec<Part>>,
    /// Where the program writes next, if that can be seen.
    pub cursor: Option<Cursor>,
    /// How many lines are above the ones on the screen.
    pub above: usize,
    /// How many lines are below them, as long as the user looks at older ones.
    pub below: usize,
    /// What the program asked of the terminal.
    pub mode: TermMode,
    /// The text of the rows, with those together that are one line.
    pub(crate) lines: Vec<Written>,
}

/// Cells of one row beside each other that look the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// The column of the first cell.
    pub column: usize,
    /// The number of cells.
    pub width: usize,
    /// The characters in these cells.
    pub text: String,
    /// How they look.
    pub look: Look,
}

/// How a character and the cell behind it look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// The colour of the character.
    pub text: Color,
    /// The colour of the cell.
    pub background: Color,
    /// Bold, underlined and the like.
    pub flags: Flags,
    /// Whether the user selected it.
    pub is_selected: bool,
}

/// The place where the program writes next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// Its row on the screen.
    pub row: usize,
    /// Its column.
    pub column: usize,
    /// The number of cells that it covers.
    pub width: usize,
    /// The character there.
    pub text: String,
    /// What it looks like.
    pub shape: CursorShape,
}

/// A line as the program wrote it, which can take several rows.
#[derive(Clone, Debug, Default)]
pub(crate) struct Written {
    pub(crate) text: String,
    /// The first byte of each character, with its row and column.
    pub(crate) cells: Vec<(usize, usize, usize)>,
}

impl Look {
    fn of(cell: &Cell, is_selected: bool) -> Self {
        let (mut text, mut background) = (cell.fg, cell.bg);
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut text, &mut background);
        }
        Self {
            text,
            background,
            flags: cell.flags & LOOKS,
            is_selected,
        }
    }

    /// Whether nothing shows of a cell with a space in it.
    fn hides_spaces(&self) -> bool {
        self.background == Color::Named(NamedColor::Background)
            && !self.is_selected
            && !(self.flags).intersects(Flags::STRIKEOUT | Flags::ALL_UNDERLINES)
    }
}

impl Part {
    /// Whether a cell of one column at `column` that looks like `look`, and has a
    /// space if `is_space`, can be part of this.
    fn goes_on(&self, column: usize, look: &Look, is_space: bool) -> bool {
        let has_wide_end = self.text.chars().count() < self.width;
        self.column + self.width == column
            && !has_wide_end
            && (self.look == *look || is_space && self.look.hides_spaces() && look.hides_spaces())
    }
}

impl Picture {
    pub(crate) fn of<T: EventListener>(term: &Term<T>) -> Self {
        let content = term.renderable_content();
        let scrolled = content.display_offset;
        let row_of = |line: i32| usize::try_from(line + scrolled as i32).ok();
        let last_column = Column(term.columns() - 1);
        let mut rows = vec![Vec::<Part>::new(); term.screen_lines()];
        let mut lines = Vec::<Written>::new();
        let mut is_wrapped = false;
        for cell in content.display_iter {
            let (column, flags) = (cell.point.column.0, cell.flags);
            let Some(row) = row_of(cell.point.line.0).filter(|row| *row < rows.len()) else {
                continue;
            };
            if column == 0 && !is_wrapped {
                lines.push(Written::default());
            }
            if cell.point.column == last_column {
                is_wrapped = flags.contains(Flags::WRAPLINE);
            }
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }

            let is_hidden = cell.c == '\t' || flags.contains(Flags::HIDDEN);
            let letter = if is_hidden { ' ' } else { cell.c };
            let marks = cell.zerowidth().unwrap_or_default();
            if let Some(line) = lines.last_mut() {
                line.cells.push((line.text.len(), row, column));
                line.text.push(letter);
                line.text.extend(marks);
            }

            let is_selected = (content.selection).is_some_and(|range| range.contains(cell.point));
            let look = Look::of(&cell, is_selected);
            let is_space = letter == ' ' && marks.is_empty();
            let width = if flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let parts = &mut rows[row];
            match parts.last_mut() {
                Some(part) if width == 1 && part.goes_on(column, &look, is_space) => {
                    part.text.push(letter);
                    part.text.extend(marks);
                    part.width += 1;
                }
                _ if is_space && look.hides_spaces() => {}
                _ => parts.push(Part {
                    column,
                    width,
                    text: std::iter::once(&letter).chain(marks).collect(),
                    look,
                }),
            }
        }

        for part in rows.iter_mut().filter_map(|row| row.last_mut()) {
            // Nothing shows of the spaces at the end of a row.
            if part.look.hides_spaces() {
                let shown = part.text.trim_end_matches(' ').len();
                part.width -= part.text.len() - shown;
                part.text.truncate(shown);
            }
        }

        let cursor = &content.cursor;
        let cell = &term.grid()[cursor.point];
        let cursor = row_of(cursor.point.line.0)
            .filter(|row| *row < rows.len() && cursor.shape != CursorShape::Hidden)
            .map(|row| Cursor {
                row,
                column: cursor.point.column.0,
                width: if cell.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                },
                text: cell.c.to_string(),
                shape: cursor.shape,
            });
        Self {
            rows,
            cursor,
            above: term.history_size() - scrolled,
            below: scrolled,
            mode: content.mode,
            lines,
        }
    }

    /// A screen without anything on it.
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        tests::after("")
    }

    /// The text on the screen. Lines that take several rows are not divided.
    pub fn text(&self) -> String {
        let lines: Vec<_> = (self.lines.iter())
            .map(|line| line.text.trim_end())
            .collect();
        lines.join("\n").trim_end().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::{
        event::VoidListener,
        term::{Config, test::TermSize},
        vte::ansi::{Processor, StdSyncHandler},
    };

    /// What is on a screen of 12 columns and 4 rows after a program wrote `text`.
    pub(crate) fn after(text: &str) -> Picture {
        let mut term = Term::new(Config::default(), &TermSize::new(12, 4), VoidListener);
        Processor::<StdSyncHandler>::new().advance(&mut term, text.as_bytes());
        Picture::of(&term)
    }

    fn parts(row: &[Part]) -> Vec<(usize, &str)> {
        row.iter()
            .map(|part| (part.column, part.text.as_str()))
            .collect()
    }

    #[test]
    fn cells_that_look_the_same_are_one_part() {
        let picture = after("a \x1b[31mred one\x1b[0m\r\n\x1b[4m_ \x1b[0m  z\r\n一二x");
        assert_eq!(parts(&picture.rows[0]), [(0, "a "), (2, "red one")]);
        assert_eq!(parts(&picture.rows[1]), [(0, "_ "), (4, "z")]);
        assert_eq!(parts(&picture.rows[2]), [(0, "一"), (2, "二"), (4, "x")]);
        assert_eq!(picture.rows[0][1].look.text, Color::Named(NamedColor::Red));
        let cursor = picture.cursor.as_ref().unwrap();
        assert_eq!((cursor.row, cursor.column), (2, 5));
        assert_eq!(picture.text(), "a red one\n_   z\n一二x");
    }

    #[test]
    fn a_long_line_is_one_text_and_what_left_the_screen_is_counted() {
        let picture = after("0\r\n1\r\nabcdefghijklmnop\r\n4\r\n5");
        assert_eq!(picture.text(), "abcdefghijklmnop\n4\n5");
        assert_eq!((picture.above, picture.below), (2, 0));
        assert_eq!(picture.lines[0].cells[12], (12, 1, 0));
    }

    #[test]
    fn inverse_cells_change_their_colours_also_without_a_character() {
        let picture = after("\x1b[7m \x1b[0m");
        let look = picture.rows[0][0].look;
        assert_eq!(look.text, Color::Named(NamedColor::Background));
        assert_eq!(look.background, Color::Named(NamedColor::Foreground));
    }
}
