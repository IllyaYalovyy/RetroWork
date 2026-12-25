//! Finds changes that make the same edit in many places, such as a new name.

use gix_imara_diff::{Algorithm, Diff, InternedInput, sources};

use super::{LineChange, bytes_of, line_starts, word_starts};

/// The longest change that is looked at. What repeats is short.
const MAX_BYTES: usize = 4 * 1024;
/// The most different replacements that count as one edit.
const MAX_REPLACEMENTS: usize = 3;

/// What a change does, without the words around it that stay: each piece of
/// text that it takes out and the one that it puts there, once.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edit(Vec<(String, String)>);

/// The edit that each of `changes` makes to `old`. `None` for a change that
/// needs a look of its own: it does too many different things, or it names
/// nothing. What a new number, sign or indentation does depends on its line.
pub fn edits(old: &str, new: &str, changes: &[LineChange]) -> Vec<Option<Edit>> {
    let (old_starts, new_starts) = (line_starts(old), line_starts(new));
    (changes.iter())
        .map(|change| {
            let before = &old[bytes_of(&old_starts, &change.old)];
            let after = &new[bytes_of(&new_starts, &change.new)];
            Edit::between(before, after)
        })
        .collect()
}

impl Edit {
    /// The edit that turns `old` into `new`.
    fn between(old: &str, new: &str) -> Option<Self> {
        if old.len() + new.len() > MAX_BYTES {
            return None;
        }
        let input = InternedInput::new(sources::words(old), sources::words(new));
        let mut diff = Diff::compute(Algorithm::Histogram, &input);
        diff.postprocess_no_heuristic(&input);
        let (old_starts, new_starts) = (word_starts(old), word_starts(new));
        let mut pairs: Vec<(String, String)> = Vec::new();
        for hunk in diff.hunks() {
            let before =
                old_starts[hunk.before.start as usize]..old_starts[hunk.before.end as usize];
            let after = new_starts[hunk.after.start as usize]..new_starts[hunk.after.end as usize];
            let pair = (old[before].to_owned(), new[after].to_owned());
            if !pairs.contains(&pair) {
                if pairs.len() == MAX_REPLACEMENTS {
                    return None;
                }
                pairs.push(pair);
            }
        }
        if !pairs.iter().any(tells) {
            return None;
        }
        pairs.sort();
        Some(Self(pairs))
    }

    /// Each piece of text that goes, with the one that comes for it, both on
    /// one line. Left out are those that name nothing, such as a bracket.
    pub fn replacements(&self) -> impl Iterator<Item = (String, String)> {
        let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        (self.0.iter())
            .filter(|pair| tells(pair))
            .map(move |(old, new)| (line(old), line(new)))
    }
}

/// Whether a replacement names something, which numbers, signs and truth
/// values do not.
fn tells((old, new): &(String, String)) -> bool {
    [old, new]
        .into_iter()
        .flat_map(|text| text.split(|letter: char| !letter.is_alphanumeric() && letter != '_'))
        .filter(|word| !word.starts_with(char::is_numeric))
        .any(|word| !matches!(word, "" | "true" | "false" | "True" | "False"))
}
