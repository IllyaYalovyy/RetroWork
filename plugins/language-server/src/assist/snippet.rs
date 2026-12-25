//! Snippets: the text a completion inserts, with places to type in.

/// The text of a snippet and where the caret goes in it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Snippet {
    pub(super) text: String,
    /// The first place to type in, in bytes; the end of a text without one.
    pub(super) caret: usize,
}

impl Snippet {
    /// `text` as it is, with its lines after the first one indented as much as
    /// the line it is inserted into.
    pub(super) fn plain(text: &str, indentation: &str) -> Self {
        let text = indented(text, indentation);
        Self {
            caret: text.len(),
            text,
        }
    }

    /// Reads the snippet syntax of the protocol: `$1`, `${1}` and `${1:text}`
    /// are places to type in, `$0` is the last one, and a backslash takes the
    /// meaning from the sign behind it. Variables are left out, except for
    /// their default text.
    pub(super) fn expand(source: &str, indentation: &str) -> Self {
        let mut reader = Reader {
            rest: source,
            text: String::with_capacity(source.len()),
            first: None,
            indentation,
        };
        reader.read(false);
        let caret = reader.first.map_or(reader.text.len(), |(_, caret)| caret);
        Self {
            text: reader.text,
            caret,
        }
    }
}

fn indented(text: &str, indentation: &str) -> String {
    text.replace('\n', &format!("\n{indentation}"))
}

struct Reader<'a> {
    rest: &'a str,
    text: String,
    /// The place to type in first: its number, where `$0` counts as the
    /// highest, and its offset in the text.
    first: Option<(u32, usize)>,
    indentation: &'a str,
}

impl Reader<'_> {
    /// Reads up to the end, or up to the brace that closes a place.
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
                '$' => self.place(),
                '\n' => {
                    self.text.push('\n');
                    self.text.push_str(self.indentation);
                }
                _ => self.text.push(character),
            }
        }
    }

    /// Reads what follows a dollar sign.
    fn place(&mut self) {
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
        // `$1st` is the first place and the letters behind it.
        let digits = name.len() - name.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let (name, rest) = if digits > 0 {
            inner.split_at(digits)
        } else {
            (name, rest)
        };
        if let Ok(number) = name.parse::<u32>() {
            let order = if number == 0 { u32::MAX } else { number };
            if self.first.is_none_or(|(first, _)| order < first) {
                self.first = Some((order, self.text.len()));
            }
        }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(source: &str) -> (String, String) {
        let Snippet { text, caret } = Snippet::expand(source, "  ");
        let (before, after) = text.split_at(caret);
        (before.to_owned(), after.to_owned())
    }

    fn parts(before: &str, after: &str) -> (String, String) {
        (before.to_owned(), after.to_owned())
    }

    #[test]
    fn the_caret_goes_to_the_first_place_to_type_in() {
        assert_eq!(expand("push($0)"), parts("push(", ")"));
        assert_eq!(
            expand("insert(${2:value}, ${1:key})$0"),
            parts("insert(value, ", "key)")
        );
        assert_eq!(
            expand("if ${1:condition} {\n    $0\n}"),
            parts("if ", "condition {\n      \n  }")
        );
        assert_eq!(expand("plain"), parts("plain", ""));
        assert_eq!(
            expand("${1:outer(${2:inner})}!"),
            parts("", "outer(inner)!")
        );
    }

    #[test]
    fn signs_choices_and_variables_leave_plain_text() {
        assert_eq!(expand(r"\$1 \} \n"), parts(r"$1 } \n", ""));
        assert_eq!(expand("${1|one,two|};"), parts("", "one;"));
        assert_eq!(expand("$TM_FILENAME${NAME:x}${A/b/c/}."), parts("x.", ""));
        assert_eq!(expand("5 $ or ${"), parts("5 $ or ${", ""));
    }

    #[test]
    fn lines_are_indented_like_the_first_one() {
        assert_eq!(
            Snippet::plain("a {\n}", "\t"),
            Snippet {
                text: "a {\n\t}".into(),
                caret: 6,
            }
        );
    }
}
