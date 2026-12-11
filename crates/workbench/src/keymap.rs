//! User overrides for contributed commands, resolved into GPUI bindings.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{App, KeyBinding, KeyBindingContextPredicate, Window};
use retrowork_platform::{
    CommandId, Contributions, KeyChord, Platform, Tone, settings::read_config_text,
};
use serde_json::Value;

use crate::{KEY_CONTEXT, RunCommand};

pub(crate) const FILE_NAME: &str = "keymap.toml";
const MAX_BYTES: u64 = 64 * 1024;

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

/// One command in the shortcuts view, with a summary per scope.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShortcutRow {
    pub id: CommandId,
    pub title: String,
    pub keys: [String; 2],
    pub search_keys: String,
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
    Remove,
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
        toml::Value::Boolean(false) => return Ok((scope, command, Override::Remove)),
        toml::Value::String(key) => (key.as_str(), None),
        toml::Value::Table(fields) => {
            if fields.keys().any(|key| key != "key" && key != "args") {
                return Err("only key and args are allowed in a binding table".into());
            }
            let key = fields
                .get("key")
                .and_then(toml::Value::as_str)
                .ok_or("key must be a string")?;
            let args = fields
                .get("args")
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| error.to_string())?;
            (key, args)
        }
        _ => return Err("expected a key string, a binding table, or false".into()),
    };
    let chord = KeyChord::parse(key).map_err(|error| error.to_string())?;
    Ok((scope, command, Override::Bind(chord, args)))
}

fn only_field(table: &toml::Table) -> Option<(&String, &toml::Value)> {
    table.iter().next().filter(|_| table.len() == 1)
}

#[derive(Default)]
struct Effective {
    bindings: Vec<Binding>,
    removed: BTreeSet<(Scope, CommandId)>,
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

    /// Validates the entire entry before replacing anything in its scope.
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
        let replacement = match entry {
            Override::Remove => None,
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
                Some(bind(command.clone(), args, key, scope, Some(line), cx)?)
            }
        };
        self.bindings
            .retain(|binding| binding.action.command != command || binding.action.scope != scope);
        if let Some(binding) = replacement {
            self.removed.remove(&(scope, command));
            self.bindings.push(binding);
        } else {
            self.removed.insert((scope, command));
        }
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

    fn rows(&self, commands: &Contributions) -> Vec<ShortcutRow> {
        let mut rows: Vec<_> = commands
            .commands()
            .map(|command| {
                let mut search_keys = String::new();
                let keys = Scope::ALL.map(|scope| {
                    let text = self
                        .bindings
                        .iter()
                        .filter(|binding| {
                            binding.action.scope == scope && binding.action.command == command.id
                        })
                        .map(|binding| {
                            let chord = &binding.action.chord;
                            let display = chord.display();
                            search_keys.push_str(&format!(" {chord} {display}"));
                            let source = if binding.line.is_some() {
                                "User"
                            } else {
                                "Default"
                            };
                            format!("{display} ({source})")
                        })
                        .collect::<Vec<_>>();
                    if !text.is_empty() {
                        text.join(", ")
                    } else if self.removed.contains(&(scope, command.id.clone())) {
                        "Unbound (User)".into()
                    } else {
                        "Unbound".into()
                    }
                });
                ShortcutRow {
                    id: command.id.clone(),
                    title: command.title.clone(),
                    keys,
                    search_keys,
                }
            })
            .collect();
        rows.sort_by(|a, b| (&a.title, &a.id).cmp(&(&b.title, &b.id)));
        rows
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
        self.rows
            .replace(Rc::new(effective.rows(platform.contributions())));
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

    pub(crate) fn palette_commands(
        &self,
        scope: Scope,
        platform: &Platform,
    ) -> Vec<retrowork_platform::PaletteCommand> {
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
            .rev()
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
