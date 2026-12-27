//! What a command palette lists: every registered command as the controls
//! offer it, and the entries a typed query matches.

use std::cmp::Reverse;

use nucleo::{
    Config, Matcher, Utf32Str,
    pattern::{CaseMatching, Normalization, Pattern},
};
use serde_json::Value;

use crate::{
    contribution::{KeyChord, MenuContext},
    id::CommandId,
    platform::Platform,
};

/// Separates the place of an entry from its name in [`PaletteCommand::path`].
pub(crate) const SEPARATOR: &str = " › ";

/// One runnable entry of a command palette: a command with the arguments of
/// the control, shortcut or choice that offers it.
#[derive(Clone, Debug, PartialEq)]
pub struct PaletteCommand {
    /// Unique among the entries: the command id, followed for a choice by `~`
    /// and the choice id, and for a further set of arguments by `#` and a
    /// number. Command ids contain neither character. A choice whose id an
    /// earlier entry has, with other arguments, gets a number instead.
    pub id: String,
    /// The command to run.
    pub command: CommandId,
    /// The arguments it runs with; `None` when it takes none.
    pub args: Option<Value>,
    /// What the control that offers the command is called, such as
    /// `Left Dock`, with the choice it makes, if any.
    pub name: String,
    /// The menu or other place that offers it, such as `View`. Empty when no
    /// menu, context menu or toolbar does.
    pub place: String,
    /// The name the command was registered with.
    pub title: String,
    /// Other words people look for the command by.
    pub keywords: &'static [&'static str],
    /// The shortcut that runs the command with these arguments.
    pub chord: Option<KeyChord>,
    /// Why the entry cannot run now, if it cannot.
    pub disabled: Option<String>,
}

impl PaletteCommand {
    /// Where the command is found, such as `View › Left Dock`; its name alone
    /// when nothing offers it.
    pub fn path(&self) -> String {
        if self.place.is_empty() {
            self.name.clone()
        } else {
            format!("{}{SEPARATOR}{}", self.place, self.name)
        }
    }
}

/// An entry that a query matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteMatch {
    /// Its position among the entries that were searched.
    pub index: usize,
    /// Positions of the characters in its name that the query matches, in
    /// ascending order, so that a front end can mark them. Empty when other
    /// words of the entry match.
    pub letters: Vec<usize>,
}

/// The entries collected so far, one for each command and arguments.
struct Listing<'a> {
    platform: &'a Platform,
    entries: Vec<PaletteCommand>,
}

impl Listing<'_> {
    /// Adds what a control that runs `command` with `args` offers: a choosing
    /// command without arguments gets one entry for each of its choices.
    /// Anything an earlier control already runs is left out.
    fn offer(&mut self, command: &CommandId, args: Option<&Value>, place: &str, name: &str) {
        let choices = match args {
            None => self.platform.command_choices(command),
            Some(_) => None,
        };
        match choices {
            Some(choices) if !choices.is_empty() => {
                for choice in choices {
                    let id = format!("{command}~{}", choice.id);
                    let name = format!("{name}: {}", choice.label);
                    self.add(id, command, Some(choice.args), (place, name), None);
                }
            }
            choices => {
                let missing = if choices.is_some() {
                    Some("There is nothing to choose")
                } else if args.is_none()
                    && self.platform.contributions().requires_arguments(command)
                {
                    Some("Needs arguments, which a menu item or control gives")
                } else {
                    None
                };
                let id = match self.count(command) {
                    0 => command.to_string(),
                    number => format!("{command}#{number}"),
                };
                self.add(
                    id,
                    command,
                    args.cloned(),
                    (place, name.to_owned()),
                    missing,
                );
            }
        }
    }

    /// How many entries `command` has.
    fn count(&self, command: &CommandId) -> usize {
        (self.entries.iter())
            .filter(|entry| &entry.command == command)
            .count()
    }

    /// `proposed`, or when another entry already has it, the command id with
    /// `#` and the first free number from the command's count of entries.
    fn unused_id(&self, command: &CommandId, proposed: String) -> String {
        let taken = |id: &str| self.entries.iter().any(|entry| entry.id == id);
        if !taken(&proposed) {
            return proposed;
        }
        (self.count(command)..)
            .map(|number| format!("{command}#{number}"))
            .find(|id| !taken(id))
            .expect("there are fewer entries than numbers")
    }

    /// Adds the entry that runs `command` with `args`, unless it is listed,
    /// under the id `proposed` while that is free. It is disabled by the
    /// command's availability for those arguments, or else for the reason in
    /// `missing`.
    fn add(
        &mut self,
        proposed: String,
        command: &CommandId,
        args: Option<Value>,
        (place, name): (&str, String),
        missing: Option<&str>,
    ) {
        let listed =
            (self.entries.iter()).any(|entry| &entry.command == command && entry.args == args);
        let contributions = self.platform.contributions();
        let Some(spec) = contributions.command(command).filter(|_| !listed) else {
            return;
        };
        let disabled = (self.platform)
            .command_disabled_reason(command, args.as_ref())
            .or_else(|| missing.map(str::to_owned));
        self.entries.push(PaletteCommand {
            id: self.unused_id(command, proposed),
            command: command.clone(),
            chord: None,
            args,
            name,
            place: place.to_owned(),
            title: spec.title.clone(),
            keywords: contributions.keywords(command),
            disabled,
        });
    }
}

impl Platform {
    /// Every registered command with its place, shortcut and availability
    /// now, once for each set of arguments something runs it with: first what
    /// the menus offer, in menu order, then what context menus, the toolbar
    /// and shortcuts add to that, then the commands nothing offers.
    pub fn palette_commands(&self) -> Vec<PaletteCommand> {
        self.palette_commands_with_bindings(
            self.contributions()
                .key_bindings()
                .iter()
                .map(|binding| (&binding.command, binding.args.as_ref(), &binding.chord)),
        )
    }

    /// Lists the palette entries for the supplied shortcuts. Of several for a
    /// command and arguments, the first is the one shown.
    pub fn palette_commands_with_bindings<'a>(
        &'a self,
        bindings: impl IntoIterator<Item = (&'a CommandId, Option<&'a Value>, &'a KeyChord)>,
    ) -> Vec<PaletteCommand> {
        let contributions = self.contributions();
        let mut listing = Listing {
            platform: self,
            entries: Vec::new(),
        };
        for menu in contributions.menus() {
            let place = contributions.menu_path(menu);
            for item in contributions.menu_items(&menu.id) {
                listing.offer(&item.command, item.args.as_ref(), &place, &item.title);
            }
        }
        for context in contributions.menu_contexts() {
            let place = match context {
                MenuContext::Editor => "Editor",
                MenuContext::Tab => "Tab",
                MenuContext::Panel => "Panel",
                MenuContext::Text => "Text",
                // These act on what the pointer is at.
                MenuContext::Toolbar | MenuContext::Gutter(_) => continue,
                MenuContext::TreeNode(view)
                | MenuContext::ListRow(view)
                | MenuContext::Content(view) => contributions
                    .view(view)
                    .map_or(view.as_str(), |spec| spec.title.as_str()),
            };
            let place = format!("{place} context menu");
            for item in contributions.context_menu_items(context) {
                listing.offer(&item.command, item.args.as_ref(), &place, &item.title);
            }
        }
        for item in contributions.toolbar() {
            listing.offer(&item.command, item.args.as_ref(), "Toolbar", &item.title);
        }
        // The text editor handles the keys that menu items name.
        let menu_keys = (contributions.menus().into_iter())
            .flat_map(|menu| contributions.menu_items(&menu.id))
            .filter_map(|item| Some((&item.command, item.args.as_ref(), item.key.as_ref()?)));
        for (command, args, chord) in bindings.into_iter().chain(menu_keys) {
            if let Some(spec) = contributions.command(command) {
                listing.offer(command, args, "", &spec.title);
                if let Some(entry) = listing
                    .entries
                    .iter_mut()
                    .find(|entry| &entry.command == command && entry.args.as_ref() == args)
                {
                    // Of several shortcuts the first is the one to show.
                    entry.chord.get_or_insert_with(|| chord.clone());
                }
            }
        }
        for spec in contributions.commands() {
            if listing.count(&spec.id) == 0 {
                listing.offer(&spec.id, None, "", &spec.title);
            }
        }
        listing.entries
    }
}

/// The entries of `commands` that `query` matches, best first. Its words match
/// in any order against the name, the place, the registered name and the
/// keywords, and case matters only for a query with capitals. A word matches
/// where words start, so that `gtl` finds `Go to Line`, or as three or more
/// letters in a row inside a word.
///
/// Among equal scores a name that is the whole query comes first, then a match
/// of the name, an entry that can run, the entries of `recent` in its order,
/// and the shorter path. A blank query keeps every entry in its order.
pub fn matching_commands(
    commands: &[PaletteCommand],
    query: &str,
    recent: &[String],
) -> Vec<PaletteMatch> {
    let query = query.trim();
    if query.is_empty() {
        let all = |index| PaletteMatch {
            index,
            letters: Vec::new(),
        };
        return (0..commands.len()).map(all).collect();
    }
    let mut search = Search::new(query);
    let whole = query.to_lowercase();
    let mut found: Vec<_> = (commands.iter().enumerate())
        .filter_map(|(index, command)| {
            let path = command.path();
            let mut score = |text: &str| search.find(text).map(|(score, _)| score);
            let name = score(&command.name).max(score(&command.title));
            // Other words find a command, but never better than its name.
            let keywords = score(&command.keywords.join(" ")).map(|score| score / 2);
            let best = name.max(score(&path)).max(keywords)?;
            let exact = [&command.name, &command.title]
                .iter()
                .any(|name| name.trim_end_matches('…').to_lowercase() == whole);
            let used = recent.iter().position(|id| *id == command.id);
            let order = (
                Reverse(best),
                Reverse(exact),
                Reverse(name),
                command.disabled.is_some(),
                used.unwrap_or(usize::MAX),
                path.chars().count(),
                index,
            );
            Some((order, search.letters(command, &path)))
        })
        .collect();
    found.sort_unstable();
    (found.into_iter())
        .map(|((.., index), letters)| PaletteMatch { index, letters })
        .collect()
}

/// The `names` that `query` matches, best first. Its words match them as those for
/// [`matching_commands`] match a name. Among equal scores a name that is the whole
/// query comes first, and then the order of the `names` counts. A blank query keeps
/// every name in its order.
pub fn matching_names<'a>(
    names: impl IntoIterator<Item = &'a str>,
    query: &str,
) -> Vec<PaletteMatch> {
    let mut search = Search::new(query);
    let whole = query.trim().to_lowercase();
    let mut found: Vec<_> = (names.into_iter().enumerate())
        .filter_map(|(index, name)| {
            let (score, letters) = search.find(name)?;
            let order = (Reverse(score), name.to_lowercase() != whole, index);
            Some((order, places(letters, 0)))
        })
        .collect();
    found.sort_unstable();
    (found.into_iter())
        .map(|((.., index), letters)| PaletteMatch { index, letters })
        .collect()
}

/// A query and what the matcher needs to compare it with texts.
struct Search {
    pattern: Pattern,
    matcher: Matcher,
    buffer: Vec<char>,
}

impl Search {
    fn new(query: &str) -> Self {
        Self {
            pattern: Pattern::parse(query, CaseMatching::Smart, Normalization::Smart),
            matcher: Matcher::new(Config::DEFAULT),
            buffer: Vec::new(),
        }
    }

    /// How well the query matches `text` and the positions of the characters
    /// that match, or `None` if one of its words does not.
    fn find(&mut self, text: &str) -> Option<(u32, Vec<u32>)> {
        let text = Utf32Str::new(text, &mut self.buffer);
        let mut score = 0;
        let mut all = Vec::new();
        for word in &self.pattern.atoms {
            let mut letters = Vec::new();
            score += u32::from(word.indices(text, &mut self.matcher, &mut letters)?);
            letters.sort_unstable();
            if !is_deliberate(text, &letters) {
                return None;
            }
            all.extend(letters);
        }
        Some((score, all))
    }

    /// The characters of the entry's name that the query matches. With words
    /// for its place too, those of the path that lie in the name.
    fn letters(&mut self, command: &PaletteCommand, path: &str) -> Vec<usize> {
        let in_name = self.find(&command.name).map(|(_, letters)| (0, letters));
        let found = in_name.or_else(|| {
            let start = path.chars().count() - command.name.chars().count();
            self.find(path).map(|(_, letters)| (start, letters))
        });
        found.map_or_else(Vec::new, |(start, letters)| places(letters, start))
    }
}

/// The `letters` from `start` on, counted from there, in order.
fn places(letters: Vec<u32>, start: usize) -> Vec<usize> {
    let mut places: Vec<_> = (letters.into_iter())
        .filter_map(|letter| (letter as usize).checked_sub(start))
        .collect();
    places.sort_unstable();
    places.dedup();
    places
}

/// Whether the matched `letters` of `text` look meant: in each word they touch
/// they include its first letter, or they are three or more in a row. Letters
/// scattered in the middle of words match almost every long text.
fn is_deliberate(text: Utf32Str<'_>, letters: &[u32]) -> bool {
    let starts_word = |index: u32| {
        let letter = text.get(index);
        (index.checked_sub(1).map(|before| text.get(before))).is_none_or(|before| {
            !before.is_alphanumeric() || (before.is_lowercase() && letter.is_uppercase())
        })
    };
    letters
        .chunk_by(|a, b| !(a + 1..=*b).any(starts_word))
        .all(|part| {
            starts_word(part[0])
                || (part.len() > 2 && part.windows(2).all(|pair| pair[0] + 1 == pair[1]))
        })
}
