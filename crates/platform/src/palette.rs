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

/// Separates a menu from its item in [`PaletteCommand::path`].
const SEPARATOR: &str = " › ";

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
    /// Where the command is found, such as `View › Left Dock`; the command's
    /// name alone when no menu, context menu or toolbar offers it.
    pub path: String,
    /// The name the command was registered with.
    pub title: String,
    /// The shortcut that runs the command with these arguments.
    pub chord: Option<KeyChord>,
    /// Why the entry cannot run now, if it cannot.
    pub disabled: Option<String>,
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
    fn offer(&mut self, command: &CommandId, args: Option<&Value>, path: String) {
        let choices = match args {
            None => self.platform.command_choices(command),
            Some(_) => None,
        };
        match choices {
            Some(choices) if !choices.is_empty() => {
                for choice in choices {
                    let id = format!("{command}~{}", choice.id);
                    let path = format!("{path}: {}", choice.label);
                    self.add(id, command, Some(choice.args), path, None);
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
                self.add(id, command, args.cloned(), path, missing);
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
        path: String,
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
            path,
            title: spec.title.clone(),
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

    /// Lists the palette entries for the supplied shortcuts in application
    /// order. The last shortcut for a command and arguments supplies its hint.
    pub fn palette_commands_with_bindings<'a>(
        &self,
        bindings: impl IntoIterator<Item = (&'a CommandId, Option<&'a Value>, &'a KeyChord)>,
    ) -> Vec<PaletteCommand> {
        let contributions = self.contributions();
        let mut listing = Listing {
            platform: self,
            entries: Vec::new(),
        };
        for menu in contributions.menus() {
            for item in contributions.menu_items(&menu.id) {
                let path = format!("{}{SEPARATOR}{}", menu.title, item.title);
                listing.offer(&item.command, item.args.as_ref(), path);
            }
        }
        for context in contributions.menu_contexts() {
            let place = match context {
                MenuContext::Editor => "Editor",
                MenuContext::Tab => "Tab",
                MenuContext::Gutter(_) => continue,
                MenuContext::TreeNode(view) | MenuContext::ListRow(view) => contributions
                    .view(view)
                    .map_or(view.as_str(), |spec| spec.title.as_str()),
            };
            for item in contributions.context_menu_items(context) {
                let path = format!("{place} context menu{SEPARATOR}{}", item.title);
                listing.offer(&item.command, item.args.as_ref(), path);
            }
        }
        for item in contributions.toolbar() {
            let path = format!("Toolbar{SEPARATOR}{}", item.title);
            listing.offer(&item.command, item.args.as_ref(), path);
        }
        for (command, args, chord) in bindings {
            if let Some(spec) = contributions.command(command) {
                listing.offer(command, args, spec.title.clone());
                if let Some(entry) = listing
                    .entries
                    .iter_mut()
                    .find(|entry| &entry.command == command && entry.args.as_ref() == args)
                {
                    entry.chord = Some(chord.clone());
                }
            }
        }
        for spec in contributions.commands() {
            if listing.count(&spec.id) == 0 {
                listing.offer(&spec.id, None, spec.title.clone());
            }
        }
        listing.entries
    }
}

/// The positions in `commands` of the entries `query` fuzzy-matches, best
/// first. Words match in any order against the path or the name, and case
/// matters only for a query with capitals. Among equal scores a match of the
/// name comes first, then the shorter path. A blank query keeps every entry
/// in its order.
pub fn matching_commands(commands: &[PaletteCommand], query: &str) -> Vec<usize> {
    let query = query.trim();
    if query.is_empty() {
        return (0..commands.len()).collect();
    }
    let pattern = Pattern::parse(query, CaseMatching::Smart, Normalization::Smart);
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut buffer = Vec::new();
    let mut score = |text: &str| pattern.score(Utf32Str::new(text, &mut buffer), &mut matcher);
    let mut found: Vec<_> = commands
        .iter()
        .enumerate()
        .filter_map(|(index, command)| {
            let name = score(&command.title);
            let best = name.max(score(&command.path))?;
            let length = command.path.chars().count();
            Some((Reverse(best), Reverse(name), length, index))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(.., index)| index).collect()
}
