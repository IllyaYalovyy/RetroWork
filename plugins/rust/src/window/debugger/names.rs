//! Shorter names of types, values and functions. Adapters write out all the
//! modules that lead to them.

/// `text` about a value or a type without the modules and types that lead to a
/// name, so that `core::option::Option<usize>::Some(1)` becomes `Some(1)`, and
/// without the number that GDB writes before a character.
pub(super) fn short(text: &str) -> String {
    without_paths(text, |_, _| false)
}

/// The function `name` without modules. The type of a method stays, and so does
/// the function that a closure is in.
pub(super) fn short_function(name: &str) -> String {
    without_paths(name, |part, after| {
        let is_module = part.starts_with(|first: char| first.is_lowercase() || first == '_');
        !is_module || after.starts_with('{')
    })
}

/// Removes each part of a path that another one follows, unless `keeps` returns
/// true for the part and what comes after it. Literals stay as they are.
fn without_paths(text: &str, keeps: impl Fn(&str, &str) -> bool) -> String {
    let mut short = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['"', '\'', ':']) {
        short.push_str(&rest[..at]);
        rest = &rest[at..];
        let taken = if let Some(after) = rest.strip_prefix("::") {
            let start = last_part(&short);
            if start == short.len() || keeps(&short[start..], after) {
                short.push_str("::");
            } else {
                short.truncate(start);
            }
            2
        } else {
            let taken = literal(rest).unwrap_or(1);
            if taken > 1 && rest.starts_with('\'') {
                let before = short.trim_end_matches(' ');
                let number = before.trim_end_matches(|c: char| c.is_ascii_digit());
                if number.len() < before.len() {
                    short.truncate(number.len());
                }
            }
            short.push_str(&rest[..taken]);
            taken
        };
        rest = &rest[taken..];
    }
    short.push_str(rest);
    short
}

/// Where the last part of the path at the end of `text` starts. That is the end
/// of `text` when there is none.
fn last_part(text: &str) -> usize {
    let mut end = text.len();
    if text.ends_with('>') {
        let bytes = text.as_bytes();
        let mut open = 0;
        for at in (0..end).rev() {
            match bytes[at] {
                // The arrow before what a function returns.
                b'>' if at > 0 && bytes[at - 1] == b'-' => {}
                b'>' => open += 1,
                b'<' => open -= 1,
                _ => {}
            }
            if open == 0 {
                end = at;
                break;
            }
        }
    }
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    text[..end].trim_end_matches(is_name).len()
}

/// The length of the string or character that `text` starts with. A quote can
/// also start a lifetime.
fn literal(text: &str) -> Option<usize> {
    let quote = text.chars().next().filter(|first| *first != ':')?;
    let mut is_escaped = false;
    let end = text.char_indices().skip(1).find(|(_, c)| {
        let ends = *c == quote && !is_escaped;
        is_escaped = *c == '\\' && !is_escaped;
        ends
    });
    let end = end.map(|(at, _)| at);
    if quote == '"' {
        // A long text can be cut before its end.
        return Some(end.map_or(text.len(), |end| end + 1));
    }
    let inside = &text[1..end?];
    (inside.starts_with('\\') || inside.chars().count() == 1).then(|| inside.len() + 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_types_lose_the_modules_before_their_names() {
        for (long, expected) in [
            (
                "core::option::Option<alloc::string::String>",
                "Option<String>",
            ),
            ("core::option::Option<(a::B, c::D<e::F>)>::None", "None"),
            (
                "app::Sign {symbol: 39 '\\'', text: \"a::b \\\" c::d\", at: app::Kind::Word}",
                "Sign {symbol: '\\'', text: \"a::b \\\" c::d\", at: Word}",
            ),
            ("app::Name(\"cut::of", "Name(\"cut::of"),
            ("&'static app::Name<'a, b::C>", "&'static Name<'a, C>"),
            ("*mut fn(a::B) -> c::D", "*mut fn(B) -> D"),
            ("a::Handler<fn() -> b::C>::Call", "Call"),
            ("0x5555", "0x5555"),
            ("one > two::three", "one > three"),
        ] {
            assert_eq!(short(long), expected, "{long}");
        }
    }

    #[test]
    fn functions_keep_their_type_and_closures_their_function() {
        for (long, expected) in [
            ("app::main", "main"),
            ("app::shell::Shell::show", "Shell::show"),
            ("app::run::{closure#0}", "run::{closure#0}"),
            (
                "<app::Shell as core::fmt::Debug>::fmt",
                "<Shell as Debug>::fmt",
            ),
            (
                "alloc::vec::Vec<T, A>::push<app::Item>",
                "Vec<T, A>::push<Item>",
            ),
            ("__rustc::rust_panic", "rust_panic"),
            ("start", "start"),
        ] {
            assert_eq!(short_function(long), expected, "{long}");
        }
    }
}
