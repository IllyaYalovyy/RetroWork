//! User overrides for contributed commands, resolved into GPUI bindings.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{App, KeyBinding, KeyBindingContextPredicate, Window};
use retrowork_platform::{
    CommandId, Contributions, KeyChord, PaletteCommand, Platform, Tone,
    document_file::{DocumentFile, FileError},
    settings::read_config_text,
};
use serde_json::Value;

use crate::{KEY_CONTEXT, RunCommand};

pub(crate) const FILE_NAME: &str = "keymap.toml";
const MAX_BYTES: u64 = 64 * 1024;
/// What a new keymap file starts with.
const TEMPLATE: &str = "# RetroWork user keymap. Use one assignment per line.\n\
    # workbench.\"workbench.show-shortcuts\" = \"ctrl-alt-shift-k\"\n\
    # editor.\"workbench.show-shortcuts\" = false\n";

/// The two disjoint scopes of contributed commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Scope {
    Workbench,
    Editor,
}

impl Scope {
    const ALL: [Self; 2] = [Self::Workbench, Self::Editor];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Workbench => "Workbench",
            Self::Editor => "Editor",
        }
    }

    /// The table of the keymap file with this scope's assignments.
    fn table(self) -> &'static str {
        match self {
            Self::Workbench => "workbench",
            Self::Editor => "editor",
        }
    }

    fn predicate(self) -> Rc<KeyBindingContextPredicate> {
        let editor = "Input && mode == editor";
        let predicate = match self {
            Self::Workbench => format!("{KEY_CONTEXT} && !({editor})"),
            Self::Editor => editor.to_owned(),
        };
        Rc::new(KeyBindingContextPredicate::parse(&predicate).expect("valid key context"))
    }

    pub(crate) fn focused(window: &Window) -> Self {
        if window.context_stack().iter().any(|context| {
            context.contains("Input") && context.get("mode").is_some_and(|mode| mode == "editor")
        }) {
            Self::Editor
        } else {
            Self::Workbench
        }
    }
}

/// One line of the shortcuts view: a command with certain arguments.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShortcutRow {
    /// The entry of the command palette that runs the same.
    pub entry: PaletteCommand,
    /// Its shortcuts in the workbench and in an editor.
    pub keys: [Vec<KeyChord>; 2],
    /// In which of the two the keymap file decides about them.
    pub by_user: [bool; 2],
}

impl ShortcutRow {
    /// The shortcuts of both scopes and where they come from, in words.
    pub(crate) fn summary(&self) -> String {
        let scope = |index: usize| {
            let keys = &self.keys[index];
            let source = match self.by_user[index] {
                true => " (User)",
                false if keys.is_empty() => "",
                false => " (Default)",
            };
            let keys = match keys.as_slice() {
                [] => "Unbound".to_owned(),
                keys => (keys.iter().map(KeyChord::display).collect::<Vec<_>>()).join(", "),
            };
            format!("{}: {keys}{source}", Scope::ALL[index].name())
        };
        format!("{} · {}", scope(0), scope(1))
    }
}

struct Binding {
    action: RunCommand,
    line: Option<usize>,
    gpui: KeyBinding,
}

fn bind(
    command: CommandId,
    args: Option<Value>,
    chord: KeyChord,
    scope: Scope,
    line: Option<usize>,
    cx: &App,
) -> Result<Binding, String> {
    let action = RunCommand {
        command,
        args,
        chord,
        scope,
    };
    let gpui = KeyBinding::load(
        action.chord.as_str(),
        Box::new(action.clone()),
        Some(scope.predicate()),
        false,
        None,
        cx,
    )
    .map_err(|error| error.to_string())?;
    Ok(Binding { action, line, gpui })
}

enum Override {
    /// Takes the shortcuts from a command, or only the ones that run it with
    /// these arguments.
    Remove(Option<Value>),
    Bind(KeyChord, Option<Value>),
}

/// One assignment per line lets the TOML parser reject a malformed entry
/// while later entries still apply.
fn parse_entry(line: &str) -> Result<(Scope, CommandId, Override), String> {
    let root = line
        .parse::<toml::Table>()
        .map_err(|error| error.message().to_owned())?;
    let (group, commands) = only_field(&root).ok_or("expected a workbench or editor assignment")?;
    let scope = match group.as_str() {
        "workbench" => Scope::Workbench,
        "editor" => Scope::Editor,
        _ => return Err("unknown context; use workbench or editor".into()),
    };
    let commands = commands
        .as_table()
        .ok_or("expected a quoted command ID after the context")?;
    let (command, value) = only_field(commands).ok_or("expected one command per line")?;
    let command = CommandId::new(command).map_err(|error| error.to_string())?;
    let (key, args) = match value {
        toml::Value::Table(fields) => {
            if fields.keys().any(|key| key != "key" && key != "args") {
                return Err("only key and args are allowed in a binding table".into());
            }
            let args = fields
                .get("args")
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| error.to_string())?;
            (fields.get("key").ok_or("key must be a string")?, args)
        }
        value => (value, None),
    };
    let entry = match key {
        toml::Value::Boolean(false) => Override::Remove(args),
        toml::Value::String(key) => {
            let chord = KeyChord::parse(key).map_err(|error| error.to_string())?;
            Override::Bind(chord, args)
        }
        _ => return Err("expected a key string, a binding table, or false".into()),
    };
    Ok((scope, command, entry))
}

/// The line of the keymap file that gives `command` with `args` a shortcut in
/// `scope`, or with none takes its shortcuts away.
fn entry_line(
    scope: Scope,
    command: &CommandId,
    args: Option<&Value>,
    chord: Option<&KeyChord>,
) -> Result<String, String> {
    let key = chord.map_or(toml::Value::Boolean(false), |chord| {
        toml::Value::String(chord.to_string())
    });
    let value = match args {
        None => key,
        Some(args) => {
            let args = toml::Value::try_from(args)
                .map_err(|_| "The keymap file cannot hold these arguments".to_owned())?;
            toml::Value::Table(
                [("key".into(), key), ("args".into(), args)]
                    .into_iter()
                    .collect(),
            )
        }
    };
    Ok(format!("{}.\"{command}\" = {value}", scope.table()))
}

fn only_field(table: &toml::Table) -> Option<(&String, &toml::Value)> {
    table.iter().next().filter(|_| table.len() == 1)
}

/// A command whose shortcuts the user took away: all of them, or the ones that
/// run it with these arguments.
struct Removed {
    scope: Scope,
    command: CommandId,
    args: Option<Value>,
}

#[derive(Default)]
struct Effective {
    bindings: Vec<Binding>,
    removed: Vec<Removed>,
    problems: Vec<String>,
    default_conflicts: Vec<String>,
}

impl Effective {
    fn load(defaults: &Contributions, text: &str, file: Option<&Path>, cx: &App) -> Self {
        let mut result = Self::default();
        for binding in defaults.key_bindings() {
            for scope in Scope::ALL {
                match bind(
                    binding.command.clone(),
                    binding.args.clone(),
                    binding.chord.clone(),
                    scope,
                    None,
                    cx,
                ) {
                    Ok(binding) => result.bindings.push(binding),
                    Err(error) => result.problems.push(format!(
                        "Default shortcut {} for {}: {error}",
                        binding.chord, binding.command
                    )),
                }
            }
        }

        for (index, text) in text.lines().enumerate() {
            let text = text.trim();
            if text.is_empty() || text.starts_with('#') {
                continue;
            }
            let line = index + 1;
            if let Err(error) = result.apply(defaults, text, line, cx) {
                let path =
                    file.map_or_else(|| FILE_NAME.to_owned(), |file| file.display().to_string());
                result.problems.push(format!("{path}:{line}: {error}"));
            }
        }
        result.report_conflicts(defaults, file);
        result
    }

    /// Validates the entire entry before replacing anything in its scope. A
    /// shortcut the user assigns replaces the command's own for the same
    /// arguments, and other commands that have it by default lose it.
    fn apply(
        &mut self,
        defaults: &Contributions,
        text: &str,
        line: usize,
        cx: &App,
    ) -> Result<(), String> {
        let (scope, command, entry) = parse_entry(text)?;
        if defaults.command(&command).is_none() {
            return Err(format!("unknown command {command}"));
        }
        let ours = |action: &RunCommand| action.command == command && action.scope == scope;
        let binding = match entry {
            Override::Remove(args) => {
                self.bindings.retain(|binding| {
                    let action = &binding.action;
                    !ours(action) || (args.is_some() && action.args != args)
                });
                self.removed.push(Removed {
                    scope,
                    command,
                    args,
                });
                return Ok(());
            }
            Override::Bind(key, args) => {
                let args = match args {
                    Some(args) => Some(args),
                    None => default_args(defaults, &command)?,
                };
                if args.is_none() && defaults.requires_arguments(&command) {
                    return Err(format!(
                        "{command} requires arguments; specify args explicitly"
                    ));
                }
                bind(command.clone(), args, key, scope, Some(line), cx)?
            }
        };
        let new = &binding.action;
        self.bindings.retain(|binding| {
            let action = &binding.action;
            let replaced = ours(action) && action.args == new.args;
            let taken =
                binding.line.is_none() && action.scope == scope && action.chord == new.chord;
            !replaced && !taken
        });
        (self.removed).retain(|removed| removed.scope != scope || removed.command != command);
        self.bindings.push(binding);
        Ok(())
    }

    fn report_conflicts(&mut self, defaults: &Contributions, file: Option<&Path>) {
        let mut groups = BTreeMap::<_, BTreeMap<_, _>>::new();
        for binding in &self.bindings {
            let action = &binding.action;
            groups
                .entry((action.scope, &action.chord))
                .or_default()
                .insert(&action.command, binding.line);
        }
        for ((scope, chord), commands) in groups {
            if commands.len() < 2 {
                continue;
            }
            let has_user_binding = commands.values().any(Option::is_some);
            let names = commands
                .into_iter()
                .map(|(id, line)| {
                    let title = &defaults.command(id).expect("resolved command").title;
                    match line.zip(file) {
                        Some((line, file)) => format!("{title} ({id}, {}:{line})", file.display()),
                        None => format!("{title} ({id})"),
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let problem = format!(
                "Shortcut conflict in {} for {}: {names}",
                scope.name(),
                chord.display()
            );
            if has_user_binding {
                self.problems.push(problem);
            } else {
                self.default_conflicts.push(problem);
            }
        }
    }

    /// What the command palette offers, in its order, with the shortcuts of
    /// each entry. Choices of a command, which change while the program runs,
    /// are listed when they have one.
    fn rows(&self, platform: &Platform) -> Vec<ShortcutRow> {
        let commands = platform.contributions();
        let actions = self.bindings.iter().map(|binding| &binding.action);
        platform
            .palette_commands_with_bindings(
                actions.map(|action| (&action.command, action.args.as_ref(), &action.chord)),
            )
            .into_iter()
            .filter(|entry| entry.chord.is_some() || !entry.id.contains('~'))
            .filter(|entry| entry.args.is_some() || !commands.requires_arguments(&entry.command))
            .map(|entry| {
                let in_scope = |scope: Scope| {
                    (self.bindings.iter()).filter(move |binding| binding.action.scope == scope)
                };
                let runs = |action: &RunCommand| {
                    action.command == entry.command && action.args == entry.args
                };
                let keys = Scope::ALL.map(|scope| {
                    (in_scope(scope).filter(|binding| runs(&binding.action)))
                        .map(|binding| binding.action.chord.clone())
                        .collect()
                });
                let by_user = Scope::ALL.map(|scope| {
                    in_scope(scope).any(|binding| binding.line.is_some() && runs(&binding.action))
                        || self.removed.iter().any(|removed| {
                            removed.scope == scope
                                && removed.command == entry.command
                                && (removed.args.is_none() || removed.args == entry.args)
                        })
                });
                ShortcutRow {
                    entry,
                    keys,
                    by_user,
                }
            })
            .collect()
    }
}

/// By default, rebinding carries over the command's contributed arguments
/// when they are unambiguous.
fn default_args(defaults: &Contributions, command: &CommandId) -> Result<Option<Value>, String> {
    let mut variants = defaults
        .key_bindings()
        .iter()
        .filter(|binding| &binding.command == command)
        .map(|binding| &binding.args);
    let Some(first) = variants.next() else {
        return Ok(None);
    };
    if variants.any(|args| args != first) {
        return Err(format!(
            "{command} has multiple default arguments; specify args explicitly"
        ));
    }
    Ok(first.clone())
}

/// What to do with the shortcut of a command.
pub(crate) enum Change {
    /// Gives it this one.
    Assign(KeyChord),
    /// Leaves it without any.
    Remove,
    /// Gives back the default.
    Reset,
}

/// The current effective map shared by the workbench and shortcuts view.
#[derive(Default)]
pub(crate) struct Keymap {
    pub file: Option<PathBuf>,
    revision: Cell<Option<u64>>,
    text: RefCell<Option<String>>,
    error: RefCell<Option<String>>,
    effective: RefCell<Effective>,
    rows: RefCell<Rc<Vec<ShortcutRow>>>,
}

impl Keymap {
    pub(crate) fn new(file: Option<PathBuf>) -> Self {
        Self {
            file,
            ..Self::default()
        }
    }

    /// Rebuilds the contributed portion of GPUI's map in one UI-thread turn.
    /// A failed read retains the last resolved map and is retried on notice.
    pub(crate) fn reload(&self, platform: &Platform, cx: &mut App) {
        let revision = platform.settings().file_watch_revision();
        if self.revision.replace(Some(revision)) == Some(revision) {
            return;
        }
        let read = self
            .file
            .as_deref()
            .map_or(Ok(None), |file| read_config_text(file, MAX_BYTES));
        let text = match read {
            Ok(text) => text.unwrap_or_default(),
            Err(error) => {
                let problem = format!(
                    "{}: {error}",
                    self.file.as_ref().expect("file was read").display()
                );
                if self.error.replace(Some(problem.clone())).as_ref() != Some(&problem) {
                    platform.shell().output().append(problem, Tone::Warning);
                }
                if self.text.borrow().is_none() {
                    self.install(platform, "", cx);
                    self.text.replace(Some(String::new()));
                }
                return;
            }
        };
        self.error.take();
        if self.text.borrow().as_ref() == Some(&text) {
            return;
        }
        self.install(platform, &text, cx);
        self.text.replace(Some(text));
    }

    fn install(&self, platform: &Platform, text: &str, cx: &mut App) {
        let effective = Effective::load(platform.contributions(), text, self.file.as_deref(), cx);
        for problem in &effective.problems {
            platform
                .shell()
                .output()
                .append(problem.clone(), Tone::Warning);
        }
        self.rows.replace(Rc::new(effective.rows(platform)));
        // GPUI only offers a whole-map reset. Keep framework and widget
        // bindings, and discard the previous generation of command actions.
        let mut bindings: Vec<_> = cx
            .key_bindings()
            .borrow()
            .bindings()
            .filter(|binding| !binding.action().as_any().is::<RunCommand>())
            .cloned()
            .collect();
        bindings.extend(
            effective
                .bindings
                .iter()
                .map(|binding| binding.gpui.clone()),
        );
        cx.clear_key_bindings();
        cx.bind_keys(bindings);
        self.effective.replace(effective);
    }

    /// The keymap file, which is created with a short explanation if it does
    /// not exist.
    pub(crate) fn create_file(&self) -> Result<&Path, String> {
        let file = (self.file.as_deref()).ok_or("No user keymap file is configured")?;
        let describe = |error: &dyn std::fmt::Display| format!("{}: {error}", file.display());
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder).map_err(|error| describe(&error))?;
        }
        match DocumentFile::create(file, TEMPLATE) {
            Err(FileError::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => Ok(file),
            created => created.map(|()| file).map_err(|error| describe(&error)),
        }
    }

    /// Writes to the keymap file that `chord` runs `command` with `args`
    /// everywhere, or that nothing does, and applies the file. With
    /// `Change::Reset` the defaults count again. Other lines stay as they are.
    pub(crate) fn change(
        &self,
        command: &CommandId,
        args: Option<&Value>,
        change: Change,
        platform: &Platform,
        cx: &mut App,
    ) -> Result<(), String> {
        let chord = match &change {
            Change::Assign(chord) => Some(Some(chord)),
            Change::Remove => Some(None),
            Change::Reset => None,
        };
        // Without a need for them, the arguments are left out.
        let written = match default_args(platform.contributions(), command) {
            Ok(default) if default.as_ref() == args => None,
            _ => args,
        };
        let added = match chord {
            Some(chord) => (Scope::ALL.into_iter())
                .map(|scope| entry_line(scope, command, written, chord))
                .collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        };
        let path = self.create_file()?;
        let describe = |error: FileError| format!("{}: {error}", path.display());
        let mut file = DocumentFile::open(path, MAX_BYTES).map_err(describe)?;
        let text = file.text();
        let of_entry = |line: &&str| {
            let Ok((_, of, entry)) = parse_entry(line.trim()) else {
                return false;
            };
            let (Override::Remove(given) | Override::Bind(_, given)) = entry;
            of == *command && (given.as_ref() == args || given.as_ref() == written)
        };
        let mut lines: Vec<_> = text.lines().filter(|line| !of_entry(line)).collect();
        lines.extend(added.iter().map(String::as_str));
        let mut text = lines.join("\n");
        text.push('\n');
        file.save(text.into()).map_err(describe)?;
        self.revision.set(None);
        self.reload(platform, cx);
        Ok(())
    }

    /// The entries of the shortcuts view that `chord` runs now, in either
    /// scope.
    pub(crate) fn runs(&self, chord: &KeyChord) -> Vec<PaletteCommand> {
        (self.rows.borrow().iter())
            .filter(|row| row.keys.iter().flatten().any(|key| key == chord))
            .map(|row| row.entry.clone())
            .collect()
    }

    /// The line of the shortcuts view about `command` with `args`.
    pub(crate) fn row(&self, command: &CommandId, args: Option<&Value>) -> Option<ShortcutRow> {
        (self.rows.borrow().iter())
            .find(|row| &row.entry.command == command && row.entry.args.as_ref() == args)
            .cloned()
    }

    pub(crate) fn palette_commands(
        &self,
        scope: Scope,
        platform: &Platform,
    ) -> Vec<PaletteCommand> {
        let effective = self.effective.borrow();
        platform.palette_commands_with_bindings(
            effective
                .bindings
                .iter()
                .map(|binding| &binding.action)
                .filter(|action| action.scope == scope)
                .map(|action| (&action.command, action.args.as_ref(), &action.chord)),
        )
    }

    /// The shortcut to show for `command` with `args`: the first of several.
    pub(crate) fn chord(
        &self,
        scope: Scope,
        command: &CommandId,
        args: Option<&Value>,
    ) -> Option<KeyChord> {
        self.effective
            .borrow()
            .bindings
            .iter()
            .map(|binding| &binding.action)
            .find(|action| {
                action.scope == scope && &action.command == command && action.args.as_ref() == args
            })
            .map(|action| action.chord.clone())
    }

    pub(crate) fn yields_to_available(&self, action: &RunCommand, platform: &Platform) -> bool {
        platform
            .command_disabled_reason(&action.command, action.args.as_ref())
            .is_some()
            && self.effective.borrow().bindings.iter().any(|binding| {
                let other = &binding.action;
                other.scope == action.scope
                    && other.chord == action.chord
                    && other != action
                    && platform
                        .command_disabled_reason(&other.command, other.args.as_ref())
                        .is_none()
            })
    }

    pub(crate) fn chords(&self) -> Vec<KeyChord> {
        self.effective
            .borrow()
            .bindings
            .iter()
            .map(|binding| binding.action.chord.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn rows(&self) -> Rc<Vec<ShortcutRow>> {
        self.rows.borrow().clone()
    }

    pub(crate) fn problems(&self) -> Vec<String> {
        let effective = self.effective.borrow();
        self.error
            .borrow()
            .iter()
            .chain(&effective.problems)
            .chain(&effective.default_conflicts)
            .cloned()
            .collect()
    }
}
