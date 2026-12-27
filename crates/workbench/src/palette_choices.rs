//! What the user decides about the command palette. Settings give its size and
//! place. The commands they pinned or hid, and the ones they ran from it last,
//! are kept with the session.

use std::cell::RefCell;

use gpui::Pixels;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, PaletteCommand, Setting, SettingDefinition,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::theme::px;

/// Where the palette opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Position {
    #[default]
    Top,
    Middle,
}

/// The settings of the palette.
struct Settings {
    width: Setting<u32>,
    height: Setting<u32>,
    position: Setting<Position>,
    recent: Setting<usize>,
    unavailable: Setting<bool>,
}

/// A command with the arguments that tell it from others of its kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Entry {
    command: CommandId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    args: Option<Value>,
}

impl Entry {
    fn is(&self, command: &PaletteCommand) -> bool {
        self.command == command.command && self.args == command.args
    }
}

impl From<&PaletteCommand> for Entry {
    fn from(command: &PaletteCommand) -> Self {
        Self {
            command: command.command.clone(),
            args: command.args.clone(),
        }
    }
}

/// The commands the user picked for something, in the order they did.
#[derive(Default)]
pub(crate) struct Picked(RefCell<Vec<Entry>>);

impl Picked {
    pub(crate) fn contains(&self, command: &PaletteCommand) -> bool {
        self.0.borrow().iter().any(|entry| entry.is(command))
    }

    /// Adds `command`, or takes it away if it is there. Returns whether it is
    /// there now.
    pub(crate) fn toggle(&self, command: &PaletteCommand) -> bool {
        let there = self.contains(command);
        let mut entries = self.0.borrow_mut();
        if there {
            entries.retain(|entry| !entry.is(command));
        } else {
            entries.push(command.into());
        }
        !there
    }

    /// Their positions in `commands`. Commands that do not exist now are left
    /// out but not forgotten, since their module may be back later.
    fn positions(&self, commands: &[PaletteCommand]) -> Vec<usize> {
        let position = |entry: &Entry| commands.iter().position(|command| entry.is(command));
        self.0.borrow().iter().filter_map(position).collect()
    }
}

/// The choices in effect, shared by the palette and the session that keeps
/// them.
#[derive(Default)]
pub(crate) struct PaletteChoices {
    pub(crate) pinned: Picked,
    pub(crate) hidden: Picked,
    /// The last one first.
    recent: Picked,
    settings: Option<Settings>,
}

/// How many recent commands are remembered without a setting.
const RECENT: usize = 8;

impl PaletteChoices {
    /// Registers the settings.
    pub(crate) fn register(cx: &mut ActivationContext<'_>) -> Result<Self, ActivationError> {
        let settings = Settings {
            width: cx.setting(
                SettingDefinition::new(
                    "palette.width",
                    720,
                    "Width of the command palette, in pixels.",
                )
                .check(within(400, 2000)),
            )?,
            height: cx.setting(
                SettingDefinition::new(
                    "palette.height",
                    480,
                    "Height of the list in the command palette, in pixels. It shrinks to fit the window.",
                )
                .check(within(120, 2000)),
            )?,
            position: cx.setting(
                SettingDefinition::new(
                    "palette.position",
                    Position::Top,
                    "Where the command palette opens in the window.",
                )
                .one_of([(Position::Top, "At the Top"), (Position::Middle, "In the Middle")]),
            )?,
            recent: cx.setting(
                SettingDefinition::new(
                    "palette.recent-commands",
                    RECENT,
                    "How many of the commands run last the command palette lists first.",
                )
                .check(|count| match count {
                    0..=50 => Ok(()),
                    _ => Err("must be at most 50".into()),
                }),
            )?,
            unavailable: cx.setting(SettingDefinition::new(
                "palette.unavailable-commands",
                true,
                "List commands in the command palette that cannot run now, with the reason.",
            ))?,
        };
        Ok(Self {
            settings: Some(settings),
            ..Self::default()
        })
    }

    /// The width of the palette, the most height of its list, and how far
    /// below the top of a window `space` high it opens.
    pub(crate) fn bounds(&self, space: Pixels) -> (Pixels, Pixels, Pixels) {
        // What the search field, the footer and the frame add to the list.
        let rest = px(96.);
        let settings = self.settings.as_ref();
        let width = settings.map_or(720, |settings| settings.width.get());
        let height = settings.map_or(480, |settings| settings.height.get());
        let height = px(height as f32).min((space - rest - px(24.)).max(px(60.)));
        let middle = settings.is_some_and(|settings| settings.position.get() == Position::Middle);
        let top = if middle {
            ((space - height - rest) / 2.).max(px(12.))
        } else {
            px(48.).min(space - height - rest)
        };
        (px(width as f32), height, top)
    }

    /// Whether the palette lists commands that cannot run now.
    pub(crate) fn shows_unavailable(&self) -> bool {
        (self.settings.as_ref()).is_none_or(|settings| settings.unavailable.get())
    }

    /// Remembers that `command` ran.
    pub(crate) fn ran(&self, command: &PaletteCommand) {
        let mut recent = self.recent.0.borrow_mut();
        recent.retain(|entry| !entry.is(command));
        recent.insert(0, command.into());
        recent.truncate(self.most_recent());
    }

    fn most_recent(&self) -> usize {
        (self.settings.as_ref()).map_or(RECENT, |settings| settings.recent.get())
    }

    /// Positions in `commands` of the pinned ones and of the other ones that
    /// ran last, in the order to list them.
    pub(crate) fn first(&self, commands: &[PaletteCommand]) -> [Vec<usize>; 2] {
        let pinned = self.pinned.positions(commands);
        let mut recent = self.recent.positions(commands);
        recent.retain(|index| !pinned.contains(index));
        recent.truncate(self.most_recent());
        [pinned, recent]
    }

    /// What the session keeps.
    pub(crate) fn save(&self) -> Value {
        json!({
            "pinned": *self.pinned.0.borrow(),
            "hidden": *self.hidden.0.borrow(),
            "recent": *self.recent.0.borrow(),
        })
    }

    /// Takes over what [`Self::save`] returned. Anything else is ignored.
    pub(crate) fn restore(&self, saved: &Value) {
        for (name, picked) in [
            ("pinned", &self.pinned),
            ("hidden", &self.hidden),
            ("recent", &self.recent),
        ] {
            let entries = (saved.get(name).cloned())
                .and_then(|entries| serde_json::from_value(entries).ok())
                .unwrap_or_default();
            picked.0.replace(entries);
        }
    }
}

/// Accepts whole numbers from `least` to `most`.
fn within(least: u32, most: u32) -> impl Fn(&u32) -> Result<(), String> + 'static {
    move |value| {
        if (least..=most).contains(value) {
            Ok(())
        } else {
            Err(format!("must be between {least} and {most}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str) -> PaletteCommand {
        PaletteCommand {
            id: name.into(),
            command: CommandId::new(name).unwrap(),
            args: None,
            name: name.into(),
            place: String::new(),
            title: name.into(),
            keywords: &[],
            chord: None,
            disabled: None,
        }
    }

    #[test]
    fn pinned_commands_come_before_recent_ones_and_both_survive_a_restart() {
        let commands = ["t.a", "t.b", "t.c", "t.d"].map(command);
        let choices = PaletteChoices::default();
        for index in [0, 1, 2, 1] {
            choices.ran(&commands[index]);
        }
        assert!(choices.pinned.toggle(&commands[3]));
        assert!(choices.pinned.toggle(&commands[0]));
        assert!(choices.hidden.toggle(&commands[2]));
        assert_eq!(choices.first(&commands), [vec![3, 0], vec![1, 2]]);

        let restored = PaletteChoices::default();
        restored.restore(&choices.save());
        assert_eq!(restored.first(&commands), [vec![3, 0], vec![1, 2]]);
        assert!(restored.hidden.contains(&commands[2]));
        assert!(!restored.pinned.toggle(&commands[3]));
        // A command whose module is missing is not listed, but kept.
        assert_eq!(restored.first(&commands[1..]), [vec![], vec![0, 1]]);
        assert_eq!(restored.first(&commands), [vec![0], vec![1, 2]]);
        restored.restore(&json!({ "pinned": 3 }));
        assert_eq!(
            restored.first(&commands),
            [const { Vec::<usize>::new() }; 2]
        );
        assert!(!restored.hidden.contains(&commands[2]));
    }

    #[test]
    fn the_palette_fits_into_a_small_window() {
        let choices = PaletteChoices::default();
        assert_eq!(choices.bounds(px(900.)), (px(720.), px(480.), px(48.)));
        let (_, height, top) = choices.bounds(px(400.));
        assert!(top + height + px(96.) <= px(400.), "{top} {height}");
    }
}
