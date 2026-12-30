//! Changes a list that is written over several lines in a configuration file, so that
//! the comments of the entries that stay are kept.

use std::collections::BTreeMap;

use toml_edit::{Array, Value};

/// An entry of a list as it is written.
struct Entry {
    /// The line break, the comment lines and the indentation before the value.
    above: String,
    value: Value,
    /// The comment after the value and its comma, on the same line.
    beside: String,
}

/// Makes `desired` the entries of `list`. An entry that stays, or that is changed in its
/// place, keeps the comments above and beside it. Those of a removed entry go with it.
pub(super) fn update_list(list: &mut Array, desired: &[toml::Value]) -> Result<(), String> {
    let written = values(list)?;
    let kept = kept_entries(&written, desired);
    let (opening, entries, closing) = split(list);
    let line_start = (entries.iter().rev())
        .find_map(|entry| entry.above.rfind('\n').map(|at| &entry.above[at..]))
        .unwrap_or(" ");

    list.clear();
    let mut before = opening;
    for (wanted, kept) in desired.iter().zip(kept) {
        let entry = kept.map(|index| (&entries[index], written[index] == *wanted));
        let mut value = match entry {
            Some((entry, true)) => entry.value.clone(),
            _ => to_written(wanted)?,
        };
        if let Some((entry, false)) = entry {
            value.decor_mut().clone_from(entry.value.decor());
        }
        let above = entry.map_or(line_start, |(entry, _)| &entry.above);
        value.decor_mut().set_prefix(join(&before, above));
        list.push_formatted(value);
        before = entry.map_or_else(String::new, |(entry, _)| entry.beside.clone());
    }
    list.set_trailing(join(&before, &closing));
    Ok(())
}

/// The value as it is written when there is nothing to keep.
pub(super) fn to_written(value: &toml::Value) -> Result<Value, String> {
    (value.to_string().parse()).map_err(|error: toml_edit::TomlError| error.to_string())
}

/// The entries of `list` without the way in which they are written.
fn values(list: &Array) -> Result<Vec<toml::Value>, String> {
    let mut bare = list.clone();
    bare.decor_mut().clear();
    let read: BTreeMap<String, Vec<toml::Value>> =
        toml::from_str(&format!("list = {bare}")).map_err(|error| error.to_string())?;
    Ok(read.into_values().flatten().collect())
}

/// For each value in `desired`, the entry of `written` whose place and comments it takes.
fn kept_entries(written: &[toml::Value], desired: &[toml::Value]) -> Vec<Option<usize>> {
    let mut free = vec![true; written.len()];
    // Equal entries are told apart by the one before them.
    let mut next = 0;
    let mut kept: Vec<Option<usize>> = (desired.iter())
        .map(|value| {
            let mut candidates = (next..written.len()).chain(0..next);
            let index = candidates.find(|index| free[*index] && written[*index] == *value)?;
            free[index] = false;
            next = index + 1;
            Some(index)
        })
        .collect();
    if written.len() == desired.len() {
        for (index, entry) in kept.iter_mut().enumerate() {
            if entry.is_none() && free[index] {
                *entry = Some(index);
            }
        }
    }
    kept
}

/// The comment after the opening bracket, the entries, and what stands before the
/// closing bracket. The parser gives the comment after a comma to the next entry; here
/// it belongs to the entry on its line.
fn split(list: &Array) -> (String, Vec<Entry>, String) {
    let text = |raw: Option<&toml_edit::RawString>| {
        let text = raw.and_then(toml_edit::RawString::as_str);
        text.unwrap_or_default().to_owned()
    };
    let prefix = |value: &Value| text(value.decor().prefix());
    let trailing = text(Some(list.trailing()));
    let (opening, mut above) = split_line(&list.get(0).map_or_else(|| trailing.clone(), prefix));
    let mut entries = Vec::new();
    for (index, value) in list.iter().enumerate() {
        let mut value = value.clone();
        let after = match list.get(index + 1) {
            Some(next) => prefix(next),
            None if list.trailing_comma() => trailing.clone(),
            None => {
                let suffix = text(value.decor().suffix());
                value.decor_mut().set_suffix("");
                suffix + &trailing
            }
        };
        let (beside, below) = split_line(&after);
        entries.push(Entry {
            above: std::mem::replace(&mut above, below),
            value,
            beside,
        });
    }
    (opening, entries, above)
}

/// The rest of a line, and what follows from its line break on. Without a line break
/// there is no comment, and all of `text` is space before the next value.
fn split_line(text: &str) -> (String, String) {
    match text.find('\n') {
        Some(end) => (text[..end].trim_end().to_owned(), text[end..].to_owned()),
        None => (String::new(), text.to_owned()),
    }
}

/// Writes `above` after `beside`, on a new line if `beside` is a comment.
fn join(beside: &str, above: &str) -> String {
    let line_break = if beside.is_empty() || above.starts_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{beside}{line_break}{above}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of a list after its entries have been changed to `desired`.
    fn changed(text: &str, desired: &[&str]) -> String {
        let mut document: toml_edit::DocumentMut = text.parse().unwrap();
        let desired: Vec<toml::Value> = desired.iter().map(|&value| value.into()).collect();
        update_list(document["a"].as_array_mut().unwrap(), &desired).unwrap();
        let written = document.to_string();
        let read: toml::Table = written.parse().unwrap();
        assert_eq!(read["a"], toml::Value::Array(desired), "{written}");
        written
    }

    #[test]
    fn the_entries_that_stay_keep_their_comments() {
        let list = "a = [ # quick ones\n  # Since the outage.\n  \"one\", # slow\n  'two',\n  \
                    \"three\", # flaky\n  # Add yours here.\n] # end\n";
        assert_eq!(changed(list, &["one", "two", "three"]), list);
        // Added at the end and in the middle.
        assert_eq!(
            changed(list, &["one", "new", "two", "three", "last"]),
            list.replace("  'two',\n", "  \"new\",\n  'two',\n")
                .replace("# flaky\n", "# flaky\n  \"last\",\n")
        );
        // Removed, with its own comments only.
        assert_eq!(
            changed(list, &["one", "two"]),
            list.replace("  \"three\", # flaky\n", "")
        );
        assert_eq!(
            changed(list, &["two", "three"]),
            list.replace("  # Since the outage.\n  \"one\", # slow\n", "")
        );
        // Corrected in its place, and moved.
        assert_eq!(
            changed(list, &["once", "two", "three"]),
            list.replace("\"one\"", "\"once\"")
        );
        assert_eq!(
            changed(list, &["three", "one", "two"]),
            "a = [ # quick ones\n  \"three\", # flaky\n  # Since the outage.\n  \"one\", # slow\n  \
             'two',\n  # Add yours here.\n] # end\n"
        );
    }

    #[test]
    fn a_comment_never_swallows_an_entry_or_the_end_of_the_list() {
        let open = "a = [\n  \"one\",\n  \"two\" # last\n]\n";
        assert_eq!(
            changed(open, &["one", "two", "three"]),
            "a = [\n  \"one\",\n  \"two\", # last\n  \"three\"\n]\n"
        );
        assert_eq!(changed(open, &["two"]), "a = [\n  \"two\" # last\n]\n");
        let mixed = "a = [\"one\", \"two\", # both\n  \"three\"]\n";
        assert!(changed(mixed, &["one", "two"]).contains("\"two\" # both\n]"));
        assert!(changed(mixed, &["two", "one"]).contains("\"two\", # both\n"));
        assert!(changed("a = [ # none\n]\n", &["one"]).contains("# none\n"));
    }

    #[test]
    fn an_option_that_is_given_twice_keeps_the_right_comment() {
        let list = "a = [\n  \"-p\", # first\n  \"x\",\n  \"-p\", # second\n  \"y\",\n]\n";
        assert_eq!(
            changed(list, &["x", "-p", "y"]),
            list.replace("  \"-p\", # first\n", "")
        );
    }
}
