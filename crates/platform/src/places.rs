//! Places in files that a text names, such as `src/main.rs:12:5`, and addresses
//! of web pages.

use std::{ops::Range, sync::LazyLock};

use regex::Regex;

use crate::TextPoint;

/// A name without spaces or quotes, followed by a line and maybe a column.
static PLACE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"[^\s:"'`()\[\]{}<>|,;=]+:[0-9]+(?::[0-9]+)?"#).expect("a valid pattern")
});

/// An address up to a character that seldom is in one.
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s"'`<>\[\]{}|\\^]+"#).expect("a valid pattern"));

/// Takes `main.rs:12` or `main.rs:12:5` apart into the name and the place in
/// the file, also as the compiler prints it after an arrow.
pub fn name_and_place(text: &str) -> (&str, Option<TextPoint>) {
    let text = text.trim_start().trim_start_matches("-->").trim();
    let Some((name, place)) = text.split_once(':') else {
        return (text, None);
    };
    if !(place.chars()).all(|letter| letter.is_ascii_digit() || letter == ':') {
        return (text, None);
    }
    let mut numbers = (place.split(':')).map(|number| number.parse().ok().filter(|n| *n > 0));
    let line = numbers.next().flatten();
    let column = numbers.next().flatten().unwrap_or(1);
    (name, line.map(|line| TextPoint::new(line, column)))
}

/// The bytes of everything in `line` that looks like the name of a file with a
/// place in it. Whether there is such a file is for the caller to find out.
pub fn places_in(line: &str) -> impl Iterator<Item = Range<usize>> {
    PLACE.find_iter(line).map(|found| found.range())
}

/// The bytes of the web addresses in `line`, without the punctuation of the
/// sentence they are in.
pub fn addresses_in(line: &str) -> impl Iterator<Item = Range<usize>> {
    ADDRESS.find_iter(line).map(|found| {
        let address = (found.as_str()).trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        found.start()..found.start() + address.len()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_can_say_where_to_go() {
        let at = |line, column| Some(TextPoint::new(line, column));
        for (text, name, place) in [
            ("main.rs", "main.rs", None),
            ("main.rs:", "main.rs", None),
            ("main.rs:12", "main.rs", at(12, 1)),
            ("main.rs:12:", "main.rs", at(12, 1)),
            ("  --> src/main.rs:12:5", "src/main.rs", at(12, 5)),
            ("main.rs:0", "main.rs", None),
            ("a:b", "a:b", None),
        ] {
            assert_eq!(name_and_place(text), (name, place), "{text}");
        }
    }

    #[test]
    fn places_are_found_the_way_tools_print_them() {
        for (line, places) in [
            ("  --> src/main.rs:12:5", vec!["src/main.rs:12:5"]),
            (
                "thread 'main' (71) panicked at src/a b.rs:4:9:",
                vec!["b.rs:4:9"],
            ),
            (
                "[src/lib.rs:7:3] (a.rs:1, b.rs:2)",
                vec!["src/lib.rs:7:3", "a.rs:1", "b.rs:2"],
            ),
            (
                "at /src/lib.rs:7: \"x.rs:3\"",
                vec!["/src/lib.rs:7", "x.rs:3"],
            ),
            ("no place: src/main.rs", vec![]),
        ] {
            let found: Vec<_> = places_in(line).map(|range| &line[range]).collect();
            assert_eq!(found, places, "{line}");
        }
    }
}
