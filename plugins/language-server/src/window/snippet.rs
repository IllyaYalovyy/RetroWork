//! Snippets: the text that a server inserts, with blanks to fill in.

use std::ops::Range;

/// The number of the blank that comes after all others.
const LAST: u32 = u32::MAX;

/// A part of a text that the user is to fill in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Blank {
    /// They are filled in by their numbers. Those with one number get the same
    /// text.
    pub(crate) number: u32,
    /// Where it is, in bytes.
    pub(crate) range: Range<usize>,
}

/// The text of a snippet and the blanks in it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Snippet {
    pub(crate) text: String,
    pub(crate) blanks: Vec<Blank>,
}

impl Snippet {
    /// `text` as it is, with its lines after the first one indented as much as
    /// the line it is inserted into.
    pub(crate) fn plain(text: &str, indentation: &str) -> Self {
        Self {
            text: text.replace('\n', &format!("\n{indentation}")),
            blanks: Vec::new(),
        }
    }

    /// Reads the snippet syntax of the protocol: `$1`, `${1}` and `${1:text}`
    /// are blanks, `$0` is the last one, and a backslash takes the meaning from
    /// the sign behind it. Variables are left out, except for their default
    /// text.
    pub(crate) fn expand(source: &str, indentation: &str) -> Self {
        let mut reader = Reader {
            rest: source,
            text: String::with_capacity(source.len()),
            blanks: Vec::new(),
            indentation,
        };
        reader.read(false);
        Self {
            text: reader.text,
            blanks: reader.blanks,
        }
    }

    /// The caret goes to the end of the text in the end, unless it says another
    /// place.
    pub(crate) fn ending(mut self) -> Self {
        if self.blanks.iter().all(|blank| blank.number != LAST) {
            self.blanks.push(Blank {
                number: LAST,
                range: self.text.len()..self.text.len(),
            });
        }
        self
    }
}

struct Reader<'a> {
    rest: &'a str,
    text: String,
    blanks: Vec<Blank>,
    indentation: &'a str,
}

impl Reader<'_> {
    /// Reads up to the end, or up to the brace that closes a blank.
    fn read(&mut self, nested: bool) {
        while let Some(character) = self.rest.chars().next() {
            self.rest = &self.rest[character.len_utf8()..];
            match character {
                '}' if nested => return,
                '\\' => {
                    let escaped = (self.rest.chars().next())
                        .filter(|next| matches!(next, '$' | '}' | '\\' | ',' | '|'));
                    self.text.push(escaped.unwrap_or('\\'));
                    self.rest = &self.rest[escaped.map_or(0, char::len_utf8)..];
                }
                '$' => self.blank(),
                '\n' => {
                    self.text.push('\n');
                    self.text.push_str(self.indentation);
                }
                _ => self.text.push(character),
            }
        }
    }

    /// Reads what follows a dollar sign.
    fn blank(&mut self) {
        let braced = self.rest.starts_with('{');
        let inner = if braced { &self.rest[1..] } else { self.rest };
        let end = inner
            .find(|character: char| !character.is_alphanumeric() && character != '_')
            .unwrap_or(inner.len());
        let (name, rest) = inner.split_at(end);
        if name.is_empty() {
            self.text.push('$');
            return;
        }
        // `$1st` is the first blank and the letters behind it.
        let digits = name.len() - name.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (name, rest) = if digits > 0 {
            inner.split_at(digits)
        } else {
            (name, rest)
        };
        let (start, index) = (self.text.len(), self.blanks.len());
        let number = name.parse::<u32>().ok();
        self.blanks.extend(number.map(|number| Blank {
            number: if number == 0 { LAST } else { number },
            range: start..start,
        }));
        self.rest = rest;
        if !braced {
            return;
        }
        match rest.chars().next() {
            Some(':') => {
                self.rest = &rest[1..];
                self.read(true);
            }
            // The first of several choices.
            Some('|') => {
                let choices = &rest[1..];
                let end = choices.find("|}").unwrap_or(choices.len());
                let first = choices[..end].split(',').next().unwrap_or_default();
                self.text.push_str(first);
                self.rest = choices.get(end + 2..).unwrap_or_default();
            }
            // The end, or a transformation of a variable, which is left out.
            _ => {
                let end = rest.find('}').map_or(rest.len(), |end| end + 1);
                self.rest = &rest[end..];
            }
        }
        if number.is_some() {
            self.blanks[index].range.end = self.text.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of `source` and what its blanks hold, by their numbers.
    fn expand(source: &str) -> (String, Vec<(u32, String)>) {
        let Snippet { text, mut blanks } = Snippet::expand(source, "  ").ending();
        blanks.sort_by_key(|blank| blank.number);
        let held = |blank: Blank| {
            let before = format!("{}|{}", &text[..blank.range.start], &text[blank.range]);
            (blank.number, before)
        };
        let blanks = blanks.into_iter().map(held).collect();
        (text, blanks)
    }

    fn blanks<'a>(all: impl IntoIterator<Item = (u32, &'a str)>) -> Vec<(u32, String)> {
        let owned = |(number, text): (u32, &str)| (number, text.to_owned());
        all.into_iter().map(owned).collect()
    }

    #[test]
    fn a_snippet_says_what_to_fill_in_and_in_which_order() {
        assert_eq!(
            expand("insert(${2:value}, ${1:key})$0;"),
            (
                "insert(value, key);".into(),
                blanks([
                    (1, "insert(value, |key"),
                    (2, "insert(|value"),
                    (LAST, "insert(value, key)|"),
                ])
            )
        );
        // The end of a text is its last blank if it names none.
        assert_eq!(
            expand("if $1 {\n    ${2:outer(${3:inner})}\n}"),
            (
                "if  {\n      outer(inner)\n  }".into(),
                blanks([
                    (1, "if |"),
                    (2, "if  {\n      |outer(inner)"),
                    (3, "if  {\n      outer(|inner"),
                    (LAST, "if  {\n      outer(inner)\n  }|"),
                ])
            )
        );
    }

    #[test]
    fn signs_choices_and_variables_leave_plain_text() {
        let text = |source| expand(source).0;
        assert_eq!(text(r"\$1 \} \n"), r"$1 } \n");
        assert_eq!(
            expand("${1|one,two|};").1,
            blanks([(1, "|one"), (LAST, "one;|")])
        );
        assert_eq!(text("$TM_FILENAME${NAME:x}${A/b/c/}."), "x.");
        assert_eq!(text("5 $ or ${"), "5 $ or ${");
    }

    #[test]
    fn lines_are_indented_like_the_first_one() {
        assert_eq!(Snippet::plain("a {\n}", "\t").text, "a {\n\t}");
    }
}
