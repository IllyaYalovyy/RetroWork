//! Contract tests of the platform through its public API only, the way a
//! module author and a front end use it.

use std::{cell::RefCell, fs, path::Path, rc::Rc, time::Duration};

use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Dependency, DocumentFactory, DocumentKind, Extension, MenuContext, MenuId, Module, ModuleId,
    ModuleManifest, ModuleState, NamePart, NameRequest, OpenRequest, OpenedDocument, PathRequest,
    Platform, RejectReason, SessionState, Shell, SplitAxis, TextModel, ViewContent, ViewEvent,
    ViewId, ViewLocation, ViewProvider, ViewTarget,
    core::{
        COMMAND_CLEAR_OUTPUT, COMMAND_CLOSE_DOCUMENT, COMMAND_CLOSE_GROUP, COMMAND_EXIT,
        COMMAND_FOCUS_OTHER_GROUP, COMMAND_GROW_GROUP, COMMAND_LIST_MODULES, COMMAND_RESET_LAYOUT,
        COMMAND_SHRINK_GROUP, COMMAND_SPLIT_DOWN, COMMAND_SPLIT_RIGHT, MENU_TOOLS, VIEW_OUTPUT,
    },
    tabs::{COMMAND_CLOSE_ALL, COMMAND_MOVE_LEFT, COMMAND_PIN, COMMAND_REOPEN},
};
use semver::Version;
use serde_json::{Value, json};

type Activate = Box<dyn Fn(&mut ActivationContext<'_>) -> Result<(), ActivationError>>;

struct TestModule {
    manifest: ModuleManifest,
    activate: Activate,
}

fn module(
    id: &'static str,
    dependencies: &[&'static str],
    activate: impl Fn(&mut ActivationContext<'_>) -> Result<(), ActivationError> + 'static,
) -> TestModule {
    let mut manifest = ModuleManifest::bundled(id, id, Version::new(1, 0, 0));
    for dependency in dependencies {
        manifest = manifest.depends_on(Dependency::literal(dependency, "^1"));
    }
    TestModule {
        manifest,
        activate: Box::new(activate),
    }
}

impl Module for TestModule {
    fn manifest(&self) -> ModuleManifest {
        self.manifest.clone()
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        (self.activate)(cx)
    }
}

fn command(id: &'static str) -> CommandId {
    CommandId::literal(id)
}

#[test]
fn source_protection_is_ready_before_pumping_and_failed_activation_leaves_none() {
    use std::path::Path;

    let platform = Platform::builder()
        .module(module("accept-cache", &[], |cx| {
            cx.protect_source_roots(["/accepted-cache".into()]);
            Ok(())
        }))
        .module(module("reject-cache", &[], |cx| {
            cx.protect_source_roots(["/rejected-cache".into()]);
            Err(ActivationError::new("activation stopped"))
        }))
        .build();
    assert!(
        platform
            .shell()
            .is_read_only_source(Path::new("/accepted-cache/lib.rs"))
    );
    assert!(
        !platform
            .shell()
            .is_read_only_source(Path::new("/rejected-cache/lib.rs"))
    );
}

#[test]
fn cached_sources_use_only_current_graph_owners() {
    use std::path::{Path, PathBuf};
    let mut platform = Platform::builder()
        .module(module("source-cache", &[], |cx| {
            cx.protect_source_roots(["/cache".into()]);
            Ok(())
        }))
        .build();
    let shell = platform.shell_mut();
    let cache = PathBuf::from("/cache/repository/commit");
    let source = cache.join("shared/module.rs");
    let package = cache.join("package/src/lib.rs");
    let other_checkout = Path::new("/cache/repository/other-commit/shared/module.rs");
    let (a, b) = (Path::new("/workspace-a"), Path::new("/workspace-b"));
    shell.set_dependency_workspaces([(cache.clone(), vec![b.into()])].into());
    assert_eq!(shell.dependency_workspace(&package), Some(b));
    assert_eq!(shell.dependency_workspace(other_checkout), None);
    assert!(shell.is_read_only_source(other_checkout));
    shell.use_dependency_workspace(&source, a);
    assert_eq!(shell.dependency_workspace(&source), Some(b));
    shell.set_dependency_workspaces([(cache.clone(), vec![a.into(), b.into()])].into());
    shell.use_dependency_workspace(&source, b);
    assert_eq!(shell.dependency_workspace(&source), Some(b));
    shell.set_dependency_workspaces([(cache, vec![a.into()])].into());
    assert_eq!(shell.dependency_workspace(&source), Some(a));
    shell.set_dependency_workspaces(Default::default());
    assert_eq!(shell.dependency_workspace(&source), None);
    assert!(shell.is_read_only_source(&source));
}

fn tools() -> MenuId {
    MenuId::literal(MENU_TOOLS)
}

fn state(platform: &Platform, id: &str) -> ModuleState {
    (platform.modules().iter())
        .find(|report| report.manifest.id.as_str() == id)
        .unwrap_or_else(|| panic!("module {id} is not registered"))
        .state
        .clone()
}

fn rejection(platform: &Platform, id: &str) -> String {
    match state(platform, id) {
        ModuleState::Rejected(reason) => reason.to_string(),
        state => panic!("module {id} is {state:?}"),
    }
}

fn output(platform: &Platform) -> Vec<String> {
    platform
        .shell()
        .output()
        .lines()
        .iter()
        .map(|line| line.text.clone())
        .collect()
}

fn trace_kinds(platform: &Platform, after: u64) -> Vec<String> {
    platform
        .shell()
        .trace()
        .since(after)
        .into_iter()
        .map(|event| format!("{} {}", event.kind, event.detail))
        .collect()
}

struct Blank;
impl ViewProvider for Blank {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
}

#[test]
fn failed_activation_leaves_nothing_behind_and_takes_dependents_with_it() {
    let platform = Platform::builder()
        .module(module("broken", &[], |cx| {
            cx.command(command("broken.run"), "Run", |_| Ok(()))?;
            cx.menu_item(tools(), "run", "Run", command("broken.run"), None, 0)?;
            cx.key_binding("ctrl-shift-y", command("broken.run"), None)?;
            cx.view(
                ViewId::literal("broken.view"),
                "Broken",
                ViewLocation::Left,
                0,
                Rc::new(Blank),
            )?;
            cx.provide(Rc::new(7_u32))?;
            Err(ActivationError::new("license check failed"))
        }))
        .module(module("uses-broken", &["broken"], |cx| {
            cx.command(command("uses-broken.run"), "Run", |_| Ok(()))
        }))
        .module(module("independent", &[], |cx| {
            cx.command(command("independent.run"), "Run", |_| Ok(()))
        }))
        .build();

    assert_eq!(
        state(&platform, "broken"),
        ModuleState::Rejected(RejectReason::ActivationFailed(
            "license check failed".into()
        ))
    );
    assert_eq!(
        state(&platform, "uses-broken"),
        ModuleState::Rejected(RejectReason::DependencyUnavailable(ModuleId::literal(
            "broken"
        )))
    );
    assert_eq!(state(&platform, "independent"), ModuleState::Active);

    let contributions = platform.contributions();
    assert!(contributions.command(&command("broken.run")).is_none());
    assert!(contributions.command(&command("uses-broken.run")).is_none());
    assert!(contributions.command(&command("independent.run")).is_some());
    assert!(contributions.menu_items(&tools()).is_empty());
    assert!(contributions.views(ViewLocation::Left).is_empty());
    assert!(
        contributions
            .key_bindings()
            .iter()
            .all(|binding| binding.chord.as_str() != "ctrl-shift-y")
    );
    assert!(platform.services().get::<u32>().is_none());

    // The user is told, in the Output view, why features are missing.
    assert_eq!(
        output(&platform),
        [
            "Module `broken` was not loaded: activation failed: license check failed.",
            "Module `uses-broken` was not loaded: depends on `broken`, which was rejected or failed.",
        ]
    );
}

#[test]
fn contributions_may_only_refer_to_commands_of_declared_dependencies() {
    let platform = Platform::builder()
        .module(module("owner", &[], |cx| {
            cx.command(command("owner.run"), "Run", |_| Ok(()))
        }))
        .module(module("declared", &["owner"], |cx| {
            cx.menu_item(tools(), "run", "Run", command("owner.run"), None, 0)
        }))
        .module(module("undeclared", &[], |cx| {
            cx.menu_item(tools(), "sneaky", "Run", command("owner.run"), None, 0)
        }))
        .module(module("typo", &[], |cx| {
            cx.toolbar_item("typo", "Run", None, command("owner.rnu"), None, 0)
        }))
        .module(module("no-such-menu", &[], |cx| {
            cx.command(command("no-such-menu.run"), "Run", |_| Ok(()))?;
            cx.menu_item(
                MenuId::literal("nowhere"),
                "run",
                "Run",
                command("no-such-menu.run"),
                None,
                0,
            )
        }))
        .module(module("uses-core", &[], |cx| {
            // Core commands need no declared dependency.
            cx.toolbar_item("exit", "Exit", None, command(COMMAND_EXIT), None, 0)
        }))
        .build();

    assert_eq!(state(&platform, "declared"), ModuleState::Active);
    assert_eq!(state(&platform, "uses-core"), ModuleState::Active);
    assert!(rejection(&platform, "undeclared").contains("not a declared dependency"));
    assert!(rejection(&platform, "typo").contains("unknown command `owner.rnu`"));
    assert!(rejection(&platform, "no-such-menu").contains("unknown menu `nowhere`"));
    let items: Vec<&str> = platform
        .contributions()
        .menu_items(&tools())
        .iter()
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(items, ["run"]);
}

#[test]
fn an_optional_item_shows_once_another_module_brings_its_menu() {
    let late = || MenuId::literal("late");
    let early = || {
        module("early", &[], move |cx| {
            cx.command(command("early.run"), "Run", |_| Ok(()))?;
            cx.optional_menu_item(late(), "run", "Run", command("early.run"), 0)
        })
    };
    let alone = Platform::builder().module(early()).build();
    assert_eq!(state(&alone, "early"), ModuleState::Active);

    // The module of the menu is activated after the one of the item.
    let both = Platform::builder()
        .module(early())
        .module(module("late", &[], move |cx| {
            cx.submenu(late(), "Late", tools(), 0)
        }))
        .build();
    assert_eq!(state(&both, "early"), ModuleState::Active);
    let commands = both.palette_commands();
    let run = commands
        .iter()
        .find(|entry| entry.command == command("early.run"));
    assert_eq!(run.unwrap().path(), "Tools › Late › Run");
}

#[test]
fn a_menu_opens_from_a_row_of_a_registered_one() {
    let platform = Platform::builder()
        .module(module("owner", &[], |cx| {
            let inner = MenuId::literal("inner");
            cx.submenu(inner.clone(), "Inner", tools(), 0)?;
            cx.command(command("owner.run"), "Run", |_| Ok(()))?;
            cx.menu_item(inner, "run", "Run", command("owner.run"), None, 0)
        }))
        .module(module("lost", &[], |cx| {
            let menu = MenuId::literal("lost");
            cx.submenu(menu.clone(), "Lost", menu, 0)
        }))
        .build();
    assert_eq!(state(&platform, "owner"), ModuleState::Active);
    assert!(rejection(&platform, "lost").contains("unknown menu `lost`"));
    let submenus: Vec<_> = platform.contributions().submenus(&tools()).collect();
    assert_eq!(submenus.len(), 1);
    assert_eq!(submenus[0].id.as_str(), "inner");
    let commands = platform.palette_commands();
    let run = commands
        .iter()
        .find(|entry| entry.command == command("owner.run"));
    assert_eq!(run.unwrap().path(), "Tools › Inner › Run");
}

#[test]
fn a_context_menu_leaves_out_what_does_not_belong_there() {
    let platform = Platform::builder()
        .module(module("owner", &[], |cx| {
            for (id, reason) in [
                ("owner.starting", "It is starting"),
                ("owner.never", "Not in a text"),
            ] {
                cx.register_command(
                    CommandDefinition::new(command(id), "Run", |_| Ok(()))
                        .available_when(move |_, _, _| Err(reason.into()))
                        .in_context_when(move |_, _, _| id == "owner.starting"),
                )?;
            }
            cx.register_command(
                CommandDefinition::new(command("owner.at"), "Run Here", |_| Ok(()))
                    .available_when(|_, _, args| match args {
                        Some(_) => Ok(()),
                        None => Err("Nowhere".into()),
                    })
                    .in_context_when_available(),
            )
        }))
        .build();
    let omitted = |id: &'static str, args: Option<&Value>| {
        let refused = platform.command_disabled_reason(&command(id), args);
        assert!(!platform.command_hidden(&command(id), refused.is_some()));
        platform.command_hidden_in_context(&command(id), args, refused.is_some())
    };
    assert!(!omitted("owner.starting", None));
    assert!(omitted("owner.never", None));
    assert!(omitted("owner.at", None));
    assert!(!omitted("owner.at", Some(&Value::Null)));
}

#[test]
fn context_menu_items_are_grouped_by_context_and_checked_like_menu_items() {
    fn tree() -> MenuContext {
        MenuContext::TreeNode(ViewId::literal("owner.tree"))
    }
    let platform = Platform::builder()
        .module(module("owner", &[], |cx| {
            cx.command(command("owner.open"), "Open", |_| Ok(()))?;
            cx.command(command("owner.build"), "Build", |_| Ok(()))?;
            cx.view(
                ViewId::literal("owner.tree"),
                "Tree",
                ViewLocation::Left,
                0,
                Rc::new(Blank),
            )?;
            cx.context_menu_item(tree(), "build", "Build", command("owner.build"), None, 10)?;
            cx.context_menu_item(tree(), "open", "Open", command("owner.open"), None, 0)?;
            cx.context_menu_item(
                MenuContext::Editor,
                "open",
                "Open",
                command("owner.open"),
                None,
                0,
            )
        }))
        .module(module("declared", &["owner"], |cx| {
            cx.context_menu_item(
                MenuContext::ListRow(ViewId::literal("owner.tree")),
                "build",
                "Build",
                command("owner.build"),
                None,
                0,
            )
        }))
        .module(module("undeclared", &[], |cx| {
            cx.command(command("undeclared.run"), "Run", |_| Ok(()))?;
            cx.context_menu_item(tree(), "run", "Run", command("undeclared.run"), None, 0)
        }))
        .module(module("no-such-view", &[], |cx| {
            cx.command(command("no-such-view.run"), "Run", |_| Ok(()))?;
            cx.context_menu_item(
                MenuContext::TreeNode(ViewId::literal("nowhere")),
                "run",
                "Run",
                command("no-such-view.run"),
                None,
                0,
            )
        }))
        .module(module("typo", &[], |cx| {
            cx.context_menu_item(
                MenuContext::Editor,
                "typo",
                "Run",
                command("owner.rnu"),
                None,
                0,
            )
        }))
        .module(module("twice", &[], |cx| {
            cx.command(command("twice.run"), "Run", |_| Ok(()))?;
            for _ in 0..2 {
                cx.context_menu_item(
                    MenuContext::Editor,
                    "run",
                    "Run",
                    command("twice.run"),
                    None,
                    0,
                )?;
            }
            Ok(())
        }))
        .module(module("bad-id", &[], |cx| {
            cx.command(command("bad-id.run"), "Run", |_| Ok(()))?;
            cx.context_menu_item(
                MenuContext::Editor,
                "Run",
                "Run",
                command("bad-id.run"),
                None,
                0,
            )
        }))
        .build();

    assert_eq!(state(&platform, "owner"), ModuleState::Active);
    assert_eq!(state(&platform, "declared"), ModuleState::Active);
    assert!(rejection(&platform, "undeclared").contains("view `owner.tree` of `owner`"));
    assert!(rejection(&platform, "no-such-view").contains("unknown view `nowhere`"));
    assert!(rejection(&platform, "typo").contains("unknown command `owner.rnu`"));
    assert!(
        rejection(&platform, "twice").contains("context menu `editor` already has an item `run`")
    );
    assert!(rejection(&platform, "bad-id").contains("item id `Run`"));

    let contributions = platform.contributions();
    let ids = |context: &MenuContext| -> Vec<String> {
        (contributions.context_menu_items(context).into_iter())
            .map(|item| format!("{}:{}", item.id, item.owner))
            .collect()
    };
    assert_eq!(ids(&tree()), ["open:owner", "build:owner"]);
    assert_eq!(ids(&MenuContext::Editor), ["open:owner"]);
    let list = MenuContext::ListRow(ViewId::literal("owner.tree"));
    assert_eq!(ids(&list), ["build:declared"]);
    // The core module's items come last.
    assert_eq!(
        contributions.menu_contexts(),
        [
            &MenuContext::Editor,
            &tree(),
            &list,
            &MenuContext::Tab,
            &MenuContext::Panel,
            &MenuContext::Toolbar,
        ]
    );
    let names: Vec<String> = (contributions.menu_contexts().into_iter())
        .map(MenuContext::name)
        .collect();
    assert_eq!(
        names,
        [
            "editor",
            "tree.owner.tree",
            "list.owner.tree",
            "tab",
            "panel",
            "toolbar",
        ]
    );
    assert_eq!(MenuContext::Editor.view(), None);
    assert_eq!(MenuContext::Tab.view(), None);
    assert_eq!(list.view(), Some(&ViewId::literal("owner.tree")));
}

#[test]
fn conflicting_ids_and_keys_reject_the_module_activated_later() {
    let platform = Platform::builder()
        // Registered first, but `a-first` is activated first: order is by id.
        .module(module("b-second", &[], |cx| {
            cx.command(command("shared.run"), "Run", |_| Ok(()))
        }))
        .module(module("a-first", &[], |cx| {
            cx.command(command("shared.run"), "Run", |_| Ok(()))?;
            cx.key_binding("ctrl-shift-k", command("shared.run"), None)
        }))
        .module(module("c-key", &[], |cx| {
            cx.command(command("c-key.run"), "Run", |_| Ok(()))?;
            cx.key_binding("shift-ctrl-j", command("c-key.run"), None)?;
            cx.key_binding("ctrl-shift-j", command("c-key.run"), None)
        }))
        .module(module("d-bad-key", &[], |cx| {
            cx.command(command("d-bad-key.run"), "Run", |_| Ok(()))?;
            cx.key_binding("a", command("d-bad-key.run"), None)
        }))
        .build();
    assert_eq!(state(&platform, "a-first"), ModuleState::Active);
    assert!(rejection(&platform, "b-second").contains("already registered by `a-first`"));
    assert!(
        rejection(&platform, "c-key").contains("`ctrl-shift-j` is already bound to `c-key.run`")
    );
    assert!(rejection(&platform, "d-bad-key").contains("would intercept ordinary typing"));
}

#[test]
fn commands_can_share_a_chord() {
    let platform = Platform::builder()
        .module(module("first", &[], |cx| {
            cx.command(command("first.run"), "Run", |_| Ok(()))?;
            cx.key_binding("ctrl-shift-k", command("first.run"), None)
        }))
        .module(module("second", &[], |cx| {
            cx.command(command("second.run"), "Run", |_| Ok(()))?;
            cx.key_binding("ctrl-shift-k", command("second.run"), None)?;
            cx.key_binding("ctrl-shift-l", command("second.run"), None)
        }))
        .build();
    assert_eq!(state(&platform, "first"), ModuleState::Active);
    assert_eq!(state(&platform, "second"), ModuleState::Active);
    let contributions = platform.contributions();
    let shared = |name: &'static str| {
        let others = contributions.shared_bindings(&command(name), None);
        others
            .iter()
            .map(|binding| binding.command.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(shared("first.run"), ["second.run"]);
    assert_eq!(shared("second.run"), ["first.run"]);
    assert!(shared("unbound.run").is_empty());
}

fn with_extensions(mut module: TestModule, values: &[Value]) -> TestModule {
    module.manifest.extensions = values
        .iter()
        .map(|data| Extension {
            point: "words".to_owned(),
            base_dir: None,
            data: data.clone(),
        })
        .collect();
    module
}

#[test]
fn extensions_of_a_module_are_applied_together_or_not_at_all() {
    let words = Rc::new(RefCell::new(Vec::<String>::new()));
    let owner = {
        let words = Rc::clone(&words);
        module("owner", &[], move |cx| {
            let words = Rc::clone(&words);
            cx.extension_point("words", move |extension| {
                let word = extension
                    .data
                    .as_str()
                    .ok_or_else(|| ActivationError::new("a word must be a string"))?
                    .to_owned();
                let words = Rc::clone(&words);
                let owner = extension.owner.clone();
                Ok(Box::new(move || {
                    words.borrow_mut().push(format!("{owner}:{word}"));
                }))
            })
        })
    };
    let nothing = |_: &mut ActivationContext<'_>| Ok(());
    let platform = Platform::builder()
        .module(owner)
        .module(with_extensions(
            module("good", &["owner"], nothing),
            &[json!("one"), json!("two")],
        ))
        .module(with_extensions(
            module("half-bad", &["owner"], nothing),
            &[json!("fine"), json!(42)],
        ))
        .module(with_extensions(
            module("undeclared", &[], nothing),
            &[json!("sneaky")],
        ))
        .build();

    assert_eq!(*words.borrow(), ["good:one", "good:two"]);
    assert!(rejection(&platform, "half-bad").contains("a word must be a string"));
    assert!(rejection(&platform, "undeclared").contains("not a declared dependency"));

    let unknown_point = Platform::builder()
        .module(with_extensions(module("lost", &[], nothing), &[json!("x")]))
        .build();
    assert!(rejection(&unknown_point, "lost").contains("unknown extension point `words`"));
}

#[test]
fn command_failure_is_visible_and_does_not_leak_into_the_next_action() {
    let mut platform = Platform::builder()
        .module(module("m", &[], |cx| {
            cx.command(command("m.fail"), "Fail", |cx| {
                // Queued work of a failed command must be discarded.
                cx.shell.run_command(command("m.mark"), None);
                Err(CommandError::failed("disk on fire"))
            })?;
            cx.command(command("m.mark"), "Mark", |cx| {
                cx.shell.output().append("marked", Default::default());
                Ok(())
            })?;
            cx.command(command("m.ok"), "Ok", |cx| {
                cx.shell.set_status("fine");
                Ok(())
            })?;
            cx.command(command("m.loop"), "Loop", |cx| {
                cx.shell.run_command(command("m.loop"), None);
                Ok(())
            })?;
            cx.command(command("m.args"), "Args", |cx| {
                let name = cx.string_arg("name")?.to_owned();
                cx.shell.set_status(format!("hello {name}"));
                Ok(())
            })
        }))
        .build();
    let before = platform.shell().trace().last_seq();

    assert_eq!(
        platform.execute(&command("m.fail"), None),
        Err(CommandError::Failed("disk on fire".into()))
    );
    let message = "Fail: disk on fire";
    assert_eq!(platform.shell().status(), message);
    assert_eq!(output(&platform), [message]);
    // Output is in front, so the user has seen it.
    assert_eq!(platform.shell().output().unseen_errors(), 0);
    assert_eq!(
        trace_kinds(&platform, before),
        ["command.failed Command `m.fail` failed: disk on fire"]
    );

    platform.execute(&command("m.ok"), None).unwrap();
    assert_eq!(platform.shell().status(), "fine");
    assert_eq!(output(&platform), [message], "`m.mark` must not have run");

    // The status bar counts what failed since the user last saw Output.
    let unseen = |platform: &Platform| {
        let mut labels = platform.contributions().status_entries(platform.shell());
        let label = labels.find(|(id, ..)| *id == Some("status.errors"));
        label.map(|(_, label, _)| (label.text, label.detail.unwrap()))
    };
    let bottom = ViewLocation::Bottom;
    platform.shell_mut().set_dock_visible(bottom, false);
    platform.execute(&command("m.fail"), None).unwrap_err();
    platform.execute(&command("m.mark"), None).unwrap();
    let detail = format!("{message}\nClick to show Output.");
    let expected = ("1 error in Output".to_owned(), detail);
    assert_eq!(unseen(&platform), Some(expected));
    let show = CommandId::literal(retrowork_platform::core::COMMAND_SHOW_OUTPUT);
    platform.execute(&show, None).unwrap();
    assert_eq!(unseen(&platform), None);

    assert_eq!(
        platform.execute(&command("m.loop"), None),
        Err(CommandError::RunawayChain(32))
    );
    assert_eq!(
        platform.execute(&command("m.nope"), None),
        Err(CommandError::UnknownCommand(command("m.nope")))
    );
    assert!(matches!(
        platform.execute(&command("m.args"), Some(&json!({ "nome": "x" }))),
        Err(CommandError::InvalidArguments(_))
    ));
    platform
        .execute(&command("m.args"), Some(&json!({ "name": "world" })))
        .unwrap();
    assert_eq!(platform.shell().status(), "hello world");
}

/// A document whose only state is a note; resource `missing` cannot be opened.
struct Note(RefCell<String>);

impl ViewProvider for Note {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
    fn handle(&self, event: ViewEvent, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::FilterChanged(text) = event {
            *self.0.borrow_mut() = text;
        }
        Ok(())
    }
    fn persisted_state(&self) -> Option<Value> {
        Some(json!({ "note": *self.0.borrow() }))
    }
    fn restore_state(&self, state: &Value) {
        if let Some(note) = state.get("note").and_then(Value::as_str) {
            *self.0.borrow_mut() = note.to_owned();
        }
    }
}

struct NoteFactory;
impl DocumentFactory for NoteFactory {
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        if request.resource == "missing" {
            return Err(CommandError::failed("file is gone"));
        }
        Ok(OpenedDocument {
            title: request.resource.to_uppercase(),
            provider: Rc::new(Note(RefCell::default())),
        })
    }
}

/// A platform with notes, which has nothing left to do from its start.
fn notes_platform(state: Option<&Path>) -> Platform {
    let mut builder = Platform::builder().module(module("notes", &[], |cx| {
        cx.document_factory(DocumentKind::literal("notes.note"), Rc::new(NoteFactory))?;
        cx.view(
            ViewId::literal("notes.extra"),
            "Extra",
            ViewLocation::Bottom,
            50,
            Rc::new(Blank),
        )?;
        cx.command(command("notes.open"), "Open", |cx| {
            let resource = cx.string_arg("resource")?.to_owned();
            cx.shell
                .open_document(DocumentKind::literal("notes.note"), resource);
            Ok(())
        })
    }));
    if let Some(state) = state {
        builder = builder.state_file(state);
    }
    let mut platform = builder.build();
    platform.settle(Duration::from_secs(10));
    platform
}

fn open(platform: &mut Platform, resource: &str) -> Result<(), CommandError> {
    platform.execute(
        &command("notes.open"),
        Some(&json!({ "resource": resource })),
    )
}

fn open_documents(platform: &Platform) -> Vec<(String, String)> {
    platform
        .shell()
        .documents()
        .iter()
        .map(|document| {
            let note = document.provider.persisted_state().unwrap()["note"]
                .as_str()
                .unwrap()
                .to_owned();
            (document.resource.clone(), note)
        })
        .collect()
}

#[test]
fn documents_open_once_and_core_commands_act_on_them() {
    let mut platform = notes_platform(None);
    let close = command(COMMAND_CLOSE_DOCUMENT);
    assert_eq!(
        platform.command_disabled_reason(&close, None).as_deref(),
        Some("No document to close")
    );
    assert_eq!(
        platform.execute(&close, None),
        Err(CommandError::failed("No document to close"))
    );
    open(&mut platform, "a").unwrap();
    open(&mut platform, "b").unwrap();
    open(&mut platform, "a").unwrap();
    assert_eq!(platform.shell().documents().len(), 2, "`a` is opened once");
    assert_eq!(platform.shell().active_document().unwrap().title, "A");

    assert_eq!(
        open(&mut platform, "missing"),
        Err(CommandError::Failed("file is gone".into()))
    );
    assert_eq!(platform.shell().documents().len(), 2);

    let active = platform.shell().active_document().unwrap().id;
    let change = platform
        .shell_mut()
        .reserve_resource(active, "renamed".into(), "Renamed".into(), None)
        .unwrap();
    assert_eq!(
        platform.command_disabled_reason(&close, None).as_deref(),
        Some("A destination change is still running")
    );
    assert!(platform.execute(&close, None).is_err());
    assert_eq!(platform.shell().active_document().unwrap().id, active);
    platform.shell_mut().finish_resource_change(change, false);
    assert_eq!(platform.command_disabled_reason(&close, None), None);
    platform.execute(&close, None).unwrap();
    assert_eq!(platform.shell().active_document().unwrap().title, "B");
    assert_eq!(platform.shell().status(), "Closed A");

    platform.shell().output().clear();
    assert!(output(&platform).is_empty());
    platform
        .execute(&command(COMMAND_LIST_MODULES), None)
        .unwrap();
    assert_eq!(
        output(&platform),
        [
            "Modules (2):",
            "  retrowork.core 0.1.0 [bundled] active",
            "  notes 1.0.0 [bundled] active",
        ]
    );
    let clear = command(COMMAND_CLEAR_OUTPUT);
    assert_eq!(platform.command_disabled_reason(&clear, None), None);
    platform.execute(&clear, None).unwrap();
    assert_eq!(
        platform.command_disabled_reason(&clear, None).as_deref(),
        Some("Output is already empty")
    );
    platform.shell_mut().run_command(clear, None);
    assert_eq!(
        platform.flush_requests(),
        Err(CommandError::failed("Output is already empty"))
    );

    assert!(!platform.shell().quit_requested());
    platform.execute(&command(COMMAND_EXIT), None).unwrap();
    assert!(platform.shell().quit_requested());
}

#[test]
fn session_is_restored_after_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state/state.json");
    {
        let mut platform = notes_platform(Some(&path));
        assert!(!path.exists(), "nothing is written before anything changes");
        for resource in ["a", "b", "c"] {
            open(&mut platform, resource).unwrap();
        }
        platform
            .view_event(
                &ViewTarget::Document(platform.shell().documents()[1].id),
                ViewEvent::FilterChanged("remember me".into()),
            )
            .unwrap();
        platform.activate_document(platform.shell().documents()[1].id);
        assert!(platform.activate_view(&ViewId::literal("notes.extra")));
        assert!(!platform.activate_view(&ViewId::literal("no.such.view")));
    }

    // "Restart": a new platform over the same file. Nothing but the file
    // carries over.
    let mut platform = notes_platform(Some(&path));
    assert_eq!(
        open_documents(&platform),
        [
            ("a".to_owned(), String::new()),
            ("b".to_owned(), "remember me".to_owned()),
            ("c".to_owned(), String::new()),
        ]
    );
    assert_eq!(platform.shell().active_document().unwrap().resource, "b");
    open(&mut platform, "d").unwrap();
    assert_eq!(platform.shell().active_document().unwrap().title, "D");
    platform.close_document(platform.shell().active_document().unwrap().id);
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Bottom)
            .unwrap()
            .as_str(),
        "notes.extra"
    );
    assert_eq!(platform.shell().status(), "Restored 3 documents");

    // A document that can no longer be opened is reported and skipped; the
    // rest of the session still comes back.
    platform.close_document(platform.shell().documents()[2].id);
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    saved["documents"][0]["resource"] = json!("missing");
    saved["active_views"]["bottom"] = json!("view.of.removed.module");
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    drop(platform);
    let platform = notes_platform(Some(&path));
    assert_eq!(
        open_documents(&platform),
        [("b".to_owned(), "remember me".to_owned())]
    );
    assert_eq!(
        output(&platform),
        ["Could not reopen notes.note `missing`: file is gone"]
    );
    assert_eq!(
        platform
            .shell()
            .active_view(ViewLocation::Bottom)
            .unwrap()
            .as_str(),
        VIEW_OUTPUT,
        "an unknown saved view falls back to the default"
    );
}

/// The resources each editor group shows, in tab order, with a `*` after the
/// tab in front and a `>` before the focused group.
fn groups(platform: &Platform) -> Vec<String> {
    let shell = platform.shell();
    let groups = shell.editor_groups();
    (groups.groups().iter())
        .map(|group| {
            let tabs: Vec<String> = (group.tabs().iter())
                .map(|&id| {
                    let resource = &shell.document(id).unwrap().resource;
                    let front = if group.active() == Some(id) { "*" } else { "" };
                    format!("{resource}{front}")
                })
                .collect();
            let focus = if groups.focused().id() == group.id() {
                ">"
            } else {
                ""
            };
            format!("{focus}{}", tabs.join(" "))
        })
        .collect()
}

/// A document made of the files of a folder, which can be shown as parts of it.
struct Folder(std::path::PathBuf);
impl ViewProvider for Folder {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
    fn is_review(&self) -> bool {
        true
    }
    fn shows_file(&self, path: &std::path::Path) -> bool {
        path.starts_with(&self.0)
    }
}

/// A file, and whether it has unsaved edits.
struct Page(bool);
impl ViewProvider for Page {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }
    fn can_close(&self) -> Result<(), retrowork_platform::CloseError> {
        if self.0 {
            return Err(retrowork_platform::CloseError::Unsaved { revision: 1 });
        }
        Ok(())
    }
}

/// Opens folders and files. A file named `unsaved` has unsaved edits.
struct Pages;
impl DocumentFactory for Pages {
    fn backing_file(&self, resource: &str) -> Option<std::path::PathBuf> {
        Some(resource.into())
    }
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let path = std::path::Path::new(request.resource);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        Ok(OpenedDocument {
            provider: if path.is_dir() {
                Rc::new(Folder(path.to_owned()))
            } else {
                Rc::new(Page(name == "unsaved"))
            },
            title: name,
        })
    }
}

#[test]
fn a_document_shows_files_as_parts_of_itself() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    for name in ["folder/one", "folder/two", "folder/unsaved", "other"] {
        fs::write(root.join(name), "").unwrap();
    }
    let path = |name: &str| root.join(name).display().to_string();
    let kind = || DocumentKind::literal("pages.page");
    let mut platform = Platform::builder()
        .module(module("pages", &[], move |cx| {
            cx.document_factory(kind(), Rc::new(Pages))
        }))
        .build();
    // The titles of the document in front and of the one that commands act on.
    let active = |platform: &Platform| {
        let shell = platform.shell();
        [shell.front_document(), shell.active_document()]
            .map(|document| document.unwrap().title.clone())
    };
    let tabs = |platform: &Platform| -> Vec<String> {
        let shell = platform.shell();
        (shell.editor_groups().focused().tabs().iter())
            .map(|&id| shell.document(id).unwrap().title.clone())
            .collect()
    };
    platform.shell_mut().open_document(kind(), path("folder"));
    platform.flush_requests().unwrap();
    let folder = platform.shell().active_document().unwrap().id;
    let next = command(retrowork_platform::review::ReviewCommand::NextChange.id());
    assert_eq!(platform.command_disabled_reason(&next, None), None);

    // Its files open without tabs, and commands act on the one in use.
    for name in ["folder/one", "folder/unsaved"] {
        (platform.shell_mut()).hold_document(folder, kind(), root.join(name));
    }
    platform.flush_requests().unwrap();
    assert_eq!(tabs(&platform), ["folder"]);
    assert_eq!(active(&platform), ["folder", "folder"]);
    let one = platform.shell().held_documents(folder).next().unwrap().id;
    platform.focus_held_document(folder, Some(one));
    assert_eq!(active(&platform), ["folder", "one"]);

    // A jump stays there for its own files, also for one that was not open.
    let jump = |platform: &mut Platform, name: &str| {
        let event = ViewEvent::Reveal(Default::default());
        (platform.shell_mut()).go_to_document(kind(), path(name), event);
        platform.flush_requests().unwrap();
    };
    jump(&mut platform, "folder/two");
    assert_eq!(active(&platform), ["folder", "two"]);
    jump(&mut platform, "other");
    assert_eq!(active(&platform), ["other", "other"]);
    assert_eq!(tabs(&platform), ["folder", "other"]);

    // Closing the tab of a file leaves it open as a part. The commands of a
    // review need one in front.
    (platform.shell_mut()).open_document(kind(), path("folder/one"));
    platform.flush_requests().unwrap();
    assert_eq!(platform.shell().active_document().unwrap().id, one);
    assert!(platform.command_disabled_reason(&next, None).is_some());
    (platform.execute(&command(COMMAND_CLOSE_DOCUMENT), None)).unwrap();
    assert!(platform.shell().document(one).is_some());
    assert_eq!(tabs(&platform), ["folder", "other"]);

    // The files close with it, except the one that would lose its edits.
    platform.activate_document(folder);
    platform.focus_held_document(folder, None);
    (platform.execute(&command(COMMAND_CLOSE_DOCUMENT), None)).unwrap();
    let mut open = (platform.shell().documents().iter())
        .map(|document| document.title.as_str())
        .collect::<Vec<_>>();
    open.sort_unstable();
    assert_eq!(open, ["other", "unsaved"]);
    assert_eq!(tabs(&platform), ["other", "unsaved"]);

    // What had a tab can be opened again, the last one first.
    let reopen = command(COMMAND_REOPEN);
    for name in ["folder", "one"] {
        platform.execute(&reopen, None).unwrap();
        platform.flush_requests().unwrap();
        assert_eq!(active(&platform), [name, name]);
    }
    assert!(platform.command_disabled_reason(&reopen, None).is_some());
}

#[test]
fn a_document_takes_the_path_of_its_file_or_gives_way_to_the_one_that_has_it() {
    let kind = || DocumentKind::literal("pages.page");
    let mut platform = Platform::builder()
        .module(module("pages", &[], move |cx| {
            cx.document_factory(kind(), Rc::new(Pages))
        }))
        .build();
    let open = |platform: &mut Platform, path: &str| {
        platform.shell_mut().open_document(kind(), path);
        platform.flush_requests().unwrap();
        platform.shell().active_document().unwrap().id
    };
    let file = std::path::Path::new("/files/a.rs");
    let found = |platform: &mut Platform, id, link: &str| {
        (platform.shell_mut()).file_found(id, file, Some(link.as_ref()))
    };
    let first = open(&mut platform, "/links/one.rs");
    assert_eq!(found(&mut platform, first, "/links/one.rs"), None);
    let document = platform.shell().document(first).unwrap();
    assert_eq!(document.resource, "/files/a.rs");
    assert_eq!(document.title, "a.rs");
    assert_eq!(document.backing_file(), Some(file));

    // One in the background goes, and the user stays where they are.
    let second = open(&mut platform, "/links/two.rs");
    let other = open(&mut platform, "/files/b.rs");
    assert_eq!(found(&mut platform, second, "/links/two.rs"), Some(first));
    assert!(platform.shell().document(second).is_none());
    assert_eq!(platform.shell().active_document().unwrap().id, other);

    // One in front brings the other there.
    let third = open(&mut platform, "/links/three.rs");
    assert_eq!(found(&mut platform, third, "/links/three.rs"), Some(first));
    assert_eq!(platform.shell().active_document().unwrap().id, first);
    assert_eq!(platform.shell().documents().len(), 2);
    let document = platform.shell().document(first).unwrap();
    assert_eq!(
        document.opened_paths().collect::<Vec<_>>(),
        ["/links/one.rs", "/links/three.rs", "/links/two.rs"].map(std::path::Path::new)
    );

    // The user never had these tabs, so they cannot open them again.
    let reopen = command(COMMAND_REOPEN);
    assert!(platform.command_disabled_reason(&reopen, None).is_some());
    assert_eq!(found(&mut platform, third, "/links/three.rs"), None);
}

/// The trace after `mark` without the commands that ran.
fn group_events(platform: &Platform, mark: u64) -> Vec<String> {
    (trace_kinds(platform, mark).into_iter())
        .filter(|event| !event.starts_with("command.executed"))
        .collect()
}

#[test]
fn group_commands_split_the_documents_and_follow_the_focused_group() {
    let mut platform = notes_platform(None);
    let run = |platform: &mut Platform, name: &'static str| platform.execute(&command(name), None);
    let reason = |platform: &Platform, name: &'static str| {
        platform.command_disabled_reason(&command(name), None)
    };
    assert_eq!(
        reason(&platform, COMMAND_SPLIT_RIGHT).as_deref(),
        Some("No document to split")
    );
    for name in [
        COMMAND_FOCUS_OTHER_GROUP,
        COMMAND_GROW_GROUP,
        COMMAND_SHRINK_GROUP,
        COMMAND_CLOSE_GROUP,
    ] {
        assert_eq!(
            reason(&platform, name).as_deref(),
            Some("There is one editor group")
        );
    }
    open(&mut platform, "a").unwrap();
    open(&mut platform, "b").unwrap();
    let mark = platform.shell().trace().last_seq();
    run(&mut platform, COMMAND_SPLIT_RIGHT).unwrap();
    assert_eq!(groups(&platform), ["a b*", ">b*"]);
    assert_eq!(
        platform.shell().editor_groups().split(),
        Some((SplitAxis::Right, 0.5))
    );
    assert_eq!(platform.shell().status(), "B is also shown on the right");
    assert_eq!(group_events(&platform, mark), ["group.split right"]);

    // Closing one of two views keeps the document open in the other group.
    let mark = platform.shell().trace().last_seq();
    run(&mut platform, COMMAND_CLOSE_DOCUMENT).unwrap();
    assert_eq!(groups(&platform), [">a b*"]);
    assert_eq!(platform.shell().documents().len(), 2);
    assert_eq!(
        group_events(&platform, mark),
        ["document.view-closed second"]
    );

    // Commands and newly opened documents follow the focused group.
    run(&mut platform, COMMAND_SPLIT_DOWN).unwrap();
    assert_eq!(
        platform.shell().editor_groups().split(),
        Some((SplitAxis::Down, 0.5))
    );
    let mark = platform.shell().trace().last_seq();
    run(&mut platform, COMMAND_FOCUS_OTHER_GROUP).unwrap();
    assert_eq!(platform.shell().active_document().unwrap().resource, "b");
    assert_eq!(group_events(&platform, mark), ["group.focused first"]);
    platform.activate_tab(
        platform.shell().editor_groups().groups()[0].id(),
        platform.shell().documents()[0].id,
    );
    open(&mut platform, "c").unwrap();
    assert_eq!(groups(&platform), [">a b c*", "b*"]);
    let second = platform.shell().editor_groups().groups()[1].id();
    let mark = platform.shell().trace().last_seq();
    platform.focus_group(second);
    assert_eq!(platform.shell().active_document().unwrap().resource, "b");
    assert_eq!(
        group_events(&platform, mark),
        ["group.focused second", "document.activated notes.note:b"]
    );
    open(&mut platform, "a").unwrap();
    assert_eq!(
        groups(&platform),
        ["a b c*", ">b a*"],
        "a second view of `a`"
    );

    // The focused group grows and shrinks within its least share.
    run(&mut platform, COMMAND_GROW_GROUP).unwrap();
    assert_eq!(
        platform.shell().editor_groups().split(),
        Some((SplitAxis::Down, 0.4))
    );
    for _ in 0..6 {
        run(&mut platform, COMMAND_SHRINK_GROUP).unwrap();
    }
    assert_eq!(
        platform.shell().status(),
        "The editor group is at its smallest size"
    );
    platform.set_split_share(0.25);
    assert_eq!(
        platform.shell().editor_groups().split(),
        Some((SplitAxis::Down, 0.25))
    );

    // Closing the focused group keeps its documents and what it had in front.
    let mark = platform.shell().trace().last_seq();
    run(&mut platform, COMMAND_CLOSE_GROUP).unwrap();
    assert_eq!(groups(&platform), [">a* b c"]);
    assert_eq!(group_events(&platform, mark), ["group.closed second"]);
    assert_eq!(
        platform.shell().status(),
        "Closed the editor group; its documents stay open"
    );

    // Reset Layout returns to one group the same way, and closing the last
    // view of a document closes the document.
    run(&mut platform, COMMAND_SPLIT_RIGHT).unwrap();
    run(&mut platform, COMMAND_RESET_LAYOUT).unwrap();
    assert_eq!(groups(&platform), [">a* b c"]);
    let first = platform.shell().editor_groups().groups()[0].id();
    platform.close_tab(first, platform.shell().documents()[0].id);
    assert_eq!(groups(&platform), [">b c*"], "the one used before");
    assert_eq!(platform.shell().documents().len(), 2);
}

#[test]
fn pinned_tabs_stay_open_and_come_back_first() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let run = |platform: &mut Platform, name: &'static str| platform.execute(&command(name), None);
    {
        let mut platform = notes_platform(Some(&path));
        for resource in ["a", "b", "c", "d"] {
            open(&mut platform, resource).unwrap();
        }
        run(&mut platform, COMMAND_PIN).unwrap();
        assert_eq!(platform.command_checked(&command(COMMAND_PIN)), Some(true));
        assert_eq!(groups(&platform), [">d* a b c"]);
        let c = platform.shell().documents()[2].id;
        platform.activate_tab(platform.shell().editor_groups().focused().id(), c);
        run(&mut platform, COMMAND_MOVE_LEFT).unwrap();
        assert_eq!(groups(&platform), [">d a c* b"]);
    }
    let mut platform = notes_platform(Some(&path));
    assert_eq!(groups(&platform), [">d a c* b"]);
    run(&mut platform, COMMAND_CLOSE_ALL).unwrap();
    assert_eq!(groups(&platform), [">d*"]);
    let reason = platform.command_disabled_reason(&command(COMMAND_CLOSE_ALL), None);
    assert_eq!(reason.as_deref(), Some("The tabs are pinned"));
}

#[test]
fn a_split_is_restored_after_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    {
        let mut platform = notes_platform(Some(&path));
        for resource in ["a", "b", "c"] {
            open(&mut platform, resource).unwrap();
        }
        platform
            .execute(&command(COMMAND_SPLIT_DOWN), None)
            .unwrap();
        let first = platform.shell().editor_groups().groups()[0].id();
        platform.activate_tab(first, platform.shell().documents()[1].id);
        platform.set_split_share(0.3);
        assert_eq!(groups(&platform), [">a b* c", "c*"]);
    }
    let mut platform = notes_platform(Some(&path));
    assert_eq!(groups(&platform), [">a b* c", "c*"]);
    assert_eq!(
        platform.shell().editor_groups().split(),
        Some((SplitAxis::Down, 0.3))
    );
    assert_eq!(platform.shell().active_document().unwrap().resource, "b");

    // A group whose documents cannot come back is not restored.
    let second = platform.shell().editor_groups().groups()[1].id();
    platform.focus_group(second);
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["split"]["tabs"], json!([[0, 1, 2], [2]]));
    saved["documents"][2]["resource"] = json!("missing");
    fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    drop(platform);
    let platform = notes_platform(Some(&path));
    assert_eq!(groups(&platform), [">a b*"]);
}

/// A module's session: a list of names. Restoring opens the first one as a
/// note and records what it received.
#[derive(Default)]
struct Names {
    names: RefCell<Vec<String>>,
    restored: RefCell<Vec<(Value, bool)>>,
}

impl SessionState for Names {
    fn save(&self) -> Value {
        json!(*self.names.borrow())
    }
    fn restore(&self, saved: &Value, reopen: bool, cx: &mut CommandContext<'_>) {
        self.restored.borrow_mut().push((saved.clone(), reopen));
        *self.names.borrow_mut() = serde_json::from_value(saved.clone()).unwrap_or_default();
        if let (true, Some(first)) = (reopen, self.names.borrow().first()) {
            cx.shell
                .open_document(DocumentKind::literal("notes.note"), first.clone());
        }
    }
}

fn names_platform(path: &std::path::Path, names: &Rc<Names>, empty: bool) -> Platform {
    let names = Rc::clone(names);
    let mut builder = Platform::builder()
        .module(module("notes", &[], |cx| {
            cx.document_factory(DocumentKind::literal("notes.note"), Rc::new(NoteFactory))?;
            cx.command(command("notes.open"), "Open", |cx| {
                let resource = cx.string_arg("resource")?.to_owned();
                cx.shell
                    .open_document(DocumentKind::literal("notes.note"), resource);
                Ok(())
            })
        }))
        .module(module("names", &["notes"], move |cx| {
            cx.session_state(names.clone())
        }))
        .state_file(path);
    if empty {
        builder = builder.start_empty();
    }
    let platform = builder.build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

fn saved(path: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn module_sessions_come_back_and_unreadable_documents_are_named() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    let names = Rc::new(Names::default());
    {
        let mut platform = names_platform(&path, &names, false);
        assert!(names.restored.borrow().is_empty(), "nothing was saved yet");
        open(&mut platform, "a").unwrap();
        open(&mut platform, "b").unwrap();
        // Changed without a platform turn: only the shutdown snapshot has it.
        *names.names.borrow_mut() = vec!["c".into(), "late".into()];
    }
    assert_eq!(saved(&path)["modules"]["names"], json!(["c", "late"]));

    let mut file = saved(&path);
    file["documents"][0]["resource"] = json!("missing");
    file["modules"]["unloaded.module"] = json!({ "kept": true });
    fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let names = Rc::new(Names::default());
    {
        let mut platform = names_platform(&path, &names, false);
        assert_eq!(*names.restored.borrow(), [(json!(["c", "late"]), true)]);
        assert_eq!(
            open_documents(&platform)
                .into_iter()
                .map(|(resource, _)| resource)
                .collect::<Vec<_>>(),
            ["b", "c"],
            "the skipped document is gone and the module reopened its own"
        );
        assert_eq!(
            output(&platform),
            ["Could not reopen notes.note `missing`: file is gone"]
        );
        assert_eq!(
            platform.shell().status(),
            "Restored 1 document; 1 could not be reopened (see Output)"
        );
        assert!(
            platform
                .shell()
                .trace()
                .since(0)
                .iter()
                .any(|event| event.kind == "state.document_skipped" && event.detail == "missing")
        );
        platform.flush_requests().unwrap();
        platform
            .persistence()
            .unwrap()
            .flush(Duration::from_secs(5))
            .unwrap();
        assert_eq!(
            saved(&path)["modules"]["unloaded.module"],
            json!({ "kept": true }),
            "a module that is not loaded keeps its session"
        );
    }

    let names = Rc::new(Names::default());
    let platform = names_platform(&path, &names, true);
    assert!(platform.shell().documents().is_empty(), "an empty start");
    assert_eq!(*names.restored.borrow(), [(json!(["c", "late"]), false)]);
    drop(platform);
    assert_eq!(
        saved(&path)["modules"]["names"],
        json!(["c", "late"]),
        "an empty start keeps what the module remembers"
    );
}

#[test]
fn a_module_keeps_one_session_state() {
    let platform = Platform::builder()
        .module(module("twice", &[], |cx| {
            cx.session_state(Rc::new(Names::default()))?;
            cx.session_state(Rc::new(Names::default()))
        }))
        .build();
    assert!(rejection(&platform, "twice").contains("already keeps a session state"));
}

#[test]
fn unreadable_or_newer_state_is_never_destroyed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");

    fs::write(&path, b"{ not json").unwrap();
    let mut platform = notes_platform(Some(&path));
    assert!(platform.shell().documents().is_empty());
    let message = &output(&platform)[0];
    assert!(message.contains("could not be read"), "{message}");
    assert_eq!(
        fs::read(directory.path().join("state.json.corrupt-1")).unwrap(),
        b"{ not json"
    );
    open(&mut platform, "a").unwrap();
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    assert!(path.exists(), "the fresh session saves normally");
    drop(platform);

    let newer = br#"{"schema": 99, "documents": "from the future"}"#;
    fs::write(&path, newer).unwrap();
    let mut platform = notes_platform(Some(&path));
    assert!(output(&platform)[0].contains("newer version (schema 99)"));
    open(&mut platform, "a").unwrap();
    platform.close_document(platform.shell().documents()[0].id);
    assert_eq!(
        fs::read(&path).unwrap(),
        newer,
        "the newer file is untouched"
    );
}

#[test]
fn background_work_reaches_the_shell_only_through_pump() {
    let mut platform = notes_platform(None);
    let inbox = platform.services().inbox().clone();
    assert!(!platform.wait(Duration::from_millis(1)));

    let worker = std::thread::spawn(move || {
        let _ = inbox.try_post(Box::new(|cx| {
            cx.shell.set_status("from the worker");
            cx.shell
                .open_document(DocumentKind::literal("notes.note"), "async");
        }));
    });
    worker.join().unwrap();

    assert_eq!(platform.shell().status(), "Ready", "nothing ran yet");
    assert!(platform.wait(Duration::from_secs(5)));
    assert_eq!(platform.pump(), 1);
    assert_eq!(platform.shell().status(), "from the worker");
    assert_eq!(
        platform.shell().active_document().unwrap().resource,
        "async"
    );
    assert_eq!(platform.pump(), 0);
}

#[test]
fn waker_coalesces_posts_until_the_queue_is_drained() {
    let platform = notes_platform(None);
    let (sender, receiver) = std::sync::mpsc::channel();
    platform.set_waker(move || {
        let _ = sender.send(());
    });
    platform
        .services()
        .inbox()
        .try_post(Box::new(|_| {}))
        .unwrap();
    platform
        .services()
        .inbox()
        .try_post(Box::new(|_| {}))
        .unwrap();
    assert_eq!(receiver.try_iter().count(), 1);
}

#[test]
fn staged_service_registrations_follow_the_whole_activation_transaction() {
    let registry = Rc::new(retrowork_platform::Registry::<&'static str>::new(
        ModuleId::literal("test.owner"),
    ));
    let mut builder = Platform::builder().module(module("test.owner", &[], |_| Ok(())));
    for (id, failure) in [
        ("test.good", 0),
        ("test.failed", 1),
        ("test.invalid", 2),
        ("test.duplicate", 3),
    ] {
        let registry = registry.clone();
        builder = builder.module(module(id, &["test.owner"], move |cx| {
            registry.register(cx, id, id)?;
            match failure {
                1 => Err(ActivationError::new("rejected")),
                2 => cx.key_binding("ctrl-9", command("missing.command"), None),
                3 => registry.register(cx, id, id),
                _ => Ok(()),
            }
        }));
    }
    let undeclared = registry.clone();
    builder = builder.module(module("test.undeclared", &[], move |cx| {
        undeclared.register(cx, "bad", "bad")
    }));
    let platform = builder.build();
    let [good] = &registry.values()[..] else {
        panic!("one value is registered");
    };
    assert_eq!(good.clone().into_data(), "test.good");
    assert_eq!(good.guard().owner().as_str(), "test.good");
    for id in [
        "test.failed",
        "test.invalid",
        "test.duplicate",
        "test.undeclared",
    ] {
        assert!(matches!(state(&platform, id), ModuleState::Rejected(_)));
    }
    platform.begin_shutdown();
    assert!(registry.values().is_empty());
}

#[test]
fn inbox_bounds_admission_and_work_per_turn_and_releases_producers_on_shutdown() {
    use retrowork_platform::{INBOX_CAPACITY, PostError};
    let mut platform = notes_platform(None);
    let inbox = platform.services().inbox().clone();
    for _ in 0..INBOX_CAPACITY {
        inbox.try_post(Box::new(|_| {})).unwrap();
    }
    let rejected = inbox.try_post(Box::new(|_| {})).unwrap_err();
    assert_eq!(rejected.reason, PostError::Full);
    let pumped = platform.pump();
    assert!(pumped > 0 && pumped <= 32);
    assert!(platform.wait(Duration::ZERO));
    for _ in 0..pumped {
        inbox.try_post(Box::new(|_| {})).unwrap();
    }
    let worker_inbox = inbox.clone();
    let (sent, received) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        sent.send(
            worker_inbox
                .post_blocking(Box::new(|_| {}))
                .map_err(|error| error.reason),
        )
        .unwrap();
    });
    assert!(received.recv_timeout(Duration::from_millis(30)).is_err());
    drop(platform);
    assert_eq!(
        received.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err(PostError::Closed)
    );
    worker.join().unwrap();
    assert_eq!(
        inbox.try_post(rejected.completion).unwrap_err().reason,
        PostError::Closed
    );
}

#[test]
fn a_refused_name_is_asked_for_again() {
    let mut platform = Platform::builder()
        .module(module("names", &[], |cx| {
            cx.command(command("names.take"), "Take a Name", |cx| {
                let name = cx.string_arg("name")?.to_owned();
                if name == "taken" {
                    return Err(CommandError::failed("taken exists already"));
                }
                cx.shell
                    .set_status(format!("{} {name}", cx.string_arg("greeting")?));
                Ok(())
            })
        }))
        .build();
    platform.shell_mut().ask_name(NameRequest {
        kind: "name",
        title: "Name".to_owned(),
        detail: String::new(),
        confirm: "Take",
        name: "old.name".to_owned(),
        selected: NamePart::Stem,
        problem: None,
        is_secret: false,
        cancel: None,
        command: command("names.take"),
        args: serde_json::Map::from_iter([("greeting".to_owned(), json!("Hello"))]),
    });
    let mut asked = |name: &str| {
        let Some(PathRequest::Name(request)) = platform.shell_mut().take_path_request() else {
            panic!("no name is asked for");
        };
        platform.answer_name(request.clone(), name.to_owned());
        (request, platform.shell().status().to_owned())
    };

    let (first, _) = asked("taken");
    assert_eq!(first.selected.length(&first.name), "old".len());
    let (second, status) = asked("free");
    assert_eq!(second.name, "taken");
    assert_eq!(second.problem.as_deref(), Some("taken exists already"));
    assert_eq!(status, "Hello free");
    assert!(platform.shell_mut().take_path_request().is_none());
}

#[test]
fn unavailable_commands_do_not_invoke_their_handlers() {
    let mut platform = Platform::builder()
        .module(module("test.actions", &[], |cx| {
            cx.register_command(
                retrowork_platform::CommandDefinition::new(
                    command("test.disabled"),
                    "Disabled",
                    |_| panic!("must not execute"),
                )
                .available_when(|_, _, _| Err("select a runnable target".into())),
            )
        }))
        .build();
    assert_eq!(
        platform
            .command_disabled_reason(&command("test.disabled"), None)
            .as_deref(),
        Some("select a runnable target")
    );
    assert!(
        platform
            .execute(&command("test.disabled"), None)
            .unwrap_err()
            .to_string()
            .contains("select a runnable target")
    );
}

#[test]
fn unchanged_state_is_retried_after_storage_recovers() {
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().join("blocked");
    fs::write(&parent, "not a directory").unwrap();
    let path = parent.join("state.json");
    let mut platform = notes_platform(Some(&path));
    open(&mut platform, "a").unwrap();
    assert!(
        platform
            .persistence()
            .unwrap()
            .flush(Duration::from_secs(5))
            .is_err()
    );
    assert!(!path.exists());
    fs::remove_file(&parent).unwrap();
    // A retry of its own may have come first.
    fs::create_dir_all(&parent).unwrap();
    open(&mut platform, "a").unwrap();
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(5))
        .unwrap();
    assert!(path.exists(), "the unchanged dirty state must be retried");
}

#[test]
fn services_require_declared_dependencies_and_resources_stop_in_reverse_order() {
    struct Resource(&'static str, Rc<RefCell<Vec<&'static str>>>);
    impl retrowork_platform::ModuleResource for Resource {
        fn shutdown(&self) {
            self.1.borrow_mut().push(self.0);
        }
    }
    let order = Rc::new(RefCell::new(Vec::new()));
    let a = order.clone();
    let b = order.clone();
    let rejected = order.clone();
    let platform = Platform::builder()
        .module(module("test.a", &[], move |cx| {
            cx.provide(Rc::new(42usize))?;
            cx.manage(Rc::new(Resource("a", a.clone())));
            Ok(())
        }))
        .module(module("test.b", &["test.a"], move |cx| {
            assert_eq!(*cx.require_service::<usize>()?, 42);
            cx.manage(Rc::new(Resource("b", b.clone())));
            Ok(())
        }))
        .module(module("test.c", &[], move |cx| {
            cx.manage(Rc::new(Resource("rejected", rejected.clone())));
            cx.require_service::<usize>()?;
            Ok(())
        }))
        .build();
    assert!(rejection(&platform, "test.c").contains("not a declared dependency"));
    assert_eq!(
        platform.services().owner::<usize>().unwrap().as_str(),
        "test.a"
    );
    platform.begin_shutdown();
    platform.begin_shutdown();
    drop(platform);
    assert_eq!(*order.borrow(), ["rejected", "b", "a"]);
}

#[test]
fn document_identity_survives_tab_shifts_and_rejects_closed_targets() {
    let mut platform = notes_platform(None);
    open(&mut platform, "a").unwrap();
    open(&mut platform, "b").unwrap();
    let first = platform.shell().documents()[0].id;
    let second = platform.shell().documents()[1].id;
    platform.close_document(first);
    assert!(
        platform
            .view_event(
                &ViewTarget::Document(first),
                ViewEvent::FilterChanged("wrong".into())
            )
            .is_err()
    );
    platform
        .view_event(
            &ViewTarget::Document(second),
            ViewEvent::FilterChanged("right".into()),
        )
        .unwrap();
    assert_eq!(
        open_documents(&platform),
        [("b".to_owned(), "right".to_owned())]
    );
    platform.close_document(first);
    assert!(platform.shell().document(second).is_some());
    open(&mut platform, "a").unwrap();
    assert_ne!(platform.shell().active_document().unwrap().id, first);
}

#[test]
fn rejected_completions_can_be_retried_and_blocking_submission_is_never_allowed_on_the_ui_thread() {
    use retrowork_platform::{INBOX_CAPACITY, PostError};
    let mut platform = notes_platform(None);
    let inbox = platform.services().inbox().clone();
    assert_eq!(
        inbox.post_blocking(Box::new(|_| {})).unwrap_err().reason,
        PostError::UiThread
    );
    for _ in 0..INBOX_CAPACITY {
        inbox.try_post(Box::new(|_| {})).unwrap();
    }
    let rejected = inbox
        .try_post(Box::new(|cx| cx.shell.set_status("retried")))
        .unwrap_err();
    assert_eq!(rejected.reason, PostError::Full);
    platform.pump();
    inbox.try_post(rejected.completion).unwrap();
    while platform.pump() != 0 {}
    assert_eq!(platform.shell().status(), "retried");
}

#[test]
fn native_providers_reject_wrong_event_types_without_changing_their_model() {
    use retrowork_platform::{NativeModel, NativeProvider, NativeValue};
    #[derive(Clone, Debug, PartialEq)]
    struct Model(u32);
    impl NativeModel for Model {
        type Event = u32;
    }
    struct Provider(std::cell::Cell<u32>);
    impl NativeProvider for Provider {
        fn can_close(&self) -> Result<(), retrowork_platform::CloseError> {
            if self.0.get() == 0 {
                Ok(())
            } else {
                Err(retrowork_platform::CloseError::Blocked(
                    "Unsaved native data".into(),
                ))
            }
        }
        type Model = Model;
        fn model(&self, _: &Shell) -> Model {
            Model(self.0.get())
        }
        fn handle_native(
            &self,
            event: &u32,
            _: &mut CommandContext<'_>,
        ) -> Result<(), CommandError> {
            self.0.set(self.0.get() + event);
            Ok(())
        }
    }
    let provider = Provider(std::cell::Cell::new(1));
    let view: &dyn ViewProvider = &provider;
    assert_eq!(
        view.can_close().unwrap_err().to_string(),
        "Unsaved native data"
    );
    provider.0.set(0);
    assert!(view.can_close().is_ok());
    let mut platform = Platform::builder()
        .module(module("test.native", &[], |cx| {
            cx.view(
                ViewId::literal("test.native"),
                "Native",
                ViewLocation::Bottom,
                0,
                Rc::new(Provider(std::cell::Cell::new(0))),
            )
        }))
        .build();
    let target = ViewTarget::View(ViewId::literal("test.native"));
    assert!(
        platform
            .view_event(&target, ViewEvent::Native(NativeValue::new("wrong")))
            .is_err()
    );
    assert!(
        platform
            .view_event(&target, ViewEvent::RowSelect(0))
            .is_err()
    );
    platform
        .view_event(&target, ViewEvent::Native(NativeValue::new(7u32)))
        .unwrap();
    let Some(ViewContent::Native(value)) = platform.view_content(&ViewId::literal("test.native"))
    else {
        panic!("native model missing");
    };
    assert_eq!(value.get::<Model>(), Some(&Model(7)));
    assert!(value.get::<String>().is_none());
    assert_eq!(value, NativeValue::new(Model(7)));
    assert_ne!(value, NativeValue::new(7u32));
    assert!(value.type_name().ends_with("Model"));
}

#[test]
fn command_predicates_handlers_and_queued_work_keep_their_module_service_scope() {
    let mut platform = Platform::builder()
        .module(module("test.owner", &[], |cx| cx.provide(Rc::new(42usize))))
        .module(module("test.stranger", &[], |cx| {
            cx.register_command(
                retrowork_platform::CommandDefinition::new(
                    command("test.stranger.run"),
                    "Stranger",
                    |cx| {
                        assert!(cx.services.get::<usize>().is_none());
                        cx.services
                            .inbox()
                            .try_post(Box::new(|cx| {
                                assert!(cx.services.get::<usize>().is_none());
                                cx.shell.set_status("stranger completed");
                            }))
                            .unwrap();
                        Ok(())
                    },
                )
                .available_when(|_, services, _| {
                    assert!(services.get::<usize>().is_none());
                    Ok(())
                }),
            )
        }))
        .module(module("test.dependent", &["test.owner"], |cx| {
            cx.command(command("test.dependent.run"), "Dependent", |cx| {
                assert_eq!(*cx.services.get::<usize>().unwrap(), 42);
                cx.services
                    .inbox()
                    .try_post(Box::new(|cx| {
                        assert_eq!(*cx.services.get::<usize>().unwrap(), 42);
                        cx.shell.set_status("dependent completed");
                    }))
                    .unwrap();
                Ok(())
            })
        }))
        .build();
    for (id, status) in [
        ("test.stranger.run", "stranger completed"),
        ("test.dependent.run", "dependent completed"),
    ] {
        platform
            .execute(&CommandId::new(id).unwrap(), None)
            .unwrap();
        platform.pump();
        assert_eq!(platform.shell().status(), status);
    }
    platform.begin_shutdown();
    assert!(
        platform
            .execute(&command("test.dependent.run"), None)
            .unwrap_err()
            .to_string()
            .contains("shutting down")
    );
    assert!(
        platform
            .view_event(
                &ViewTarget::View(ViewId::literal(VIEW_OUTPUT)),
                ViewEvent::RowSelect(0)
            )
            .is_err()
    );
}

/// Treats resources that differ only in letter case as one document.
struct CaseInsensitiveFactory;
impl DocumentFactory for CaseInsensitiveFactory {
    fn identify(&self, resource: &str) -> Result<String, CommandError> {
        if resource == "unnameable" {
            return Err(CommandError::failed("no key"));
        }
        Ok(resource.to_lowercase())
    }
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        Ok(OpenedDocument {
            title: request.resource.to_owned(),
            provider: Rc::new(Note(RefCell::default())),
        })
    }
}

#[test]
fn documents_open_once_per_identity_and_default_identity_is_the_resource() {
    let mut platform = Platform::builder()
        .module(module("aliases", &[], |cx| {
            cx.document_factory(
                DocumentKind::literal("aliases.doc"),
                Rc::new(CaseInsensitiveFactory),
            )?;
            cx.document_factory(DocumentKind::literal("plain.doc"), Rc::new(NoteFactory))
        }))
        .build();
    for (kind, resource) in [
        ("aliases.doc", "File"),
        ("aliases.doc", "FILE"),
        ("aliases.doc", "file"),
        ("aliases.doc", "retrowork:detached:Notes.rs"),
        ("plain.doc", "File"),
        ("plain.doc", "FILE"),
    ] {
        platform
            .shell_mut()
            .open_document(DocumentKind::literal(kind), resource);
        platform.flush_requests().unwrap();
    }
    platform
        .shell_mut()
        .open_document(DocumentKind::literal("aliases.doc"), "unnameable");
    let error = platform.flush_requests().unwrap_err();
    assert!(error.to_string().contains("no key"));
    let opened: Vec<_> = platform
        .shell()
        .documents()
        .iter()
        .map(|document| (document.kind.as_str().to_owned(), document.resource.clone()))
        .collect();
    assert_eq!(
        opened,
        [
            ("aliases.doc".to_owned(), "file".to_owned()),
            (
                "aliases.doc".to_owned(),
                "retrowork:detached:notes.rs".to_owned()
            ),
            ("plain.doc".to_owned(), "File".to_owned()),
            ("plain.doc".to_owned(), "FILE".to_owned()),
        ]
    );
}

/// Records the resources open each time it is told about a turn.
#[derive(Default)]
struct Watcher(RefCell<Vec<Vec<String>>>);
impl retrowork_platform::DocumentObserver for Watcher {
    fn documents_changed(&self, shell: &Shell) {
        let open = shell
            .documents()
            .iter()
            .map(|document| document.resource.clone())
            .collect();
        self.0.borrow_mut().push(open);
    }
}

#[test]
fn document_observers_see_every_turn_until_shutdown() {
    let watcher = Rc::new(Watcher::default());
    let observer = Rc::clone(&watcher);
    let mut platform = Platform::builder()
        .module(module("notes", &[], |cx| {
            cx.document_factory(DocumentKind::literal("notes.note"), Rc::new(NoteFactory))?;
            cx.command(command("notes.open"), "Open", |cx| {
                let resource = cx.string_arg("resource")?.to_owned();
                cx.shell
                    .open_document(DocumentKind::literal("notes.note"), resource);
                Ok(())
            })
        }))
        .module(module("watcher", &[], move |cx| {
            cx.observe_documents(observer.clone());
            Ok(())
        }))
        .build();
    let seen = |watcher: &Watcher| watcher.0.borrow().last().cloned().unwrap_or_default();

    open(&mut platform, "a").unwrap();
    assert_eq!(seen(&watcher), ["a"]);
    open(&mut platform, "b").unwrap();
    assert_eq!(seen(&watcher), ["a", "b"]);
    let first = platform.shell().documents()[0].id;
    platform.close_document(first);
    assert_eq!(seen(&watcher), ["b"]);

    let inbox = platform.services().inbox().clone();
    inbox
        .try_post(Box::new(|cx| {
            cx.shell
                .open_document(DocumentKind::literal("notes.note"), "c");
        }))
        .unwrap();
    platform.pump();
    assert_eq!(
        seen(&watcher),
        ["b", "c"],
        "background work ends a turn too"
    );

    let turns = watcher.0.borrow().len();
    platform.begin_shutdown();
    assert!(open(&mut platform, "d").is_err());
    assert_eq!(watcher.0.borrow().len(), turns, "no turns after shutdown");
}

#[test]
fn choosing_commands_list_their_values_and_dialog_views_open_and_close() {
    let chosen = Rc::new(RefCell::new(String::from("one")));
    let (listed, handled) = (Rc::clone(&chosen), Rc::clone(&chosen));
    let mut platform = Platform::builder()
        .module(module("test.choices", &[], move |cx| {
            let (listed, handled) = (Rc::clone(&listed), Rc::clone(&handled));
            cx.register_command(
                retrowork_platform::CommandDefinition::new(
                    command("test.choose"),
                    "Choose",
                    move |cx| {
                        *handled.borrow_mut() = cx.string_arg("name")?.to_owned();
                        cx.shell.show_view(ViewId::literal("test.dialog"));
                        Ok(())
                    },
                )
                .choices(move |_, _| {
                    ["one", "two"]
                        .map(|name| retrowork_platform::Choice {
                            id: name.into(),
                            label: name.to_uppercase(),
                            args: json!({ "name": name }),
                            selected: *listed.borrow() == name,
                            unavailable: None,
                        })
                        .to_vec()
                }),
            )?;
            cx.view(
                ViewId::literal("test.dialog"),
                "Dialog",
                ViewLocation::Dialog,
                0,
                Rc::new(Blank),
            )
        }))
        .build();
    let selected = |platform: &Platform| -> Vec<(String, bool)> {
        (platform
            .command_choices(&command("test.choose"))
            .unwrap()
            .into_iter())
        .map(|choice| (choice.label, choice.selected))
        .collect()
    };
    assert_eq!(
        selected(&platform),
        [("ONE".into(), true), ("TWO".into(), false)]
    );
    assert_eq!(
        platform.command_choices(&command(COMMAND_CLEAR_OUTPUT)),
        None
    );
    assert_eq!(platform.command_choices(&command("test.unknown")), None);

    // Running a choice opens the dialog view; closing it is traced once.
    let mark = platform.shell().trace().last_seq();
    platform
        .execute(&command("test.choose"), Some(&json!({ "name": "two" })))
        .unwrap();
    assert_eq!(
        selected(&platform),
        [("ONE".into(), false), ("TWO".into(), true)]
    );
    assert_eq!(
        platform.shell().active_view(ViewLocation::Dialog),
        Some(&ViewId::literal("test.dialog"))
    );
    assert!(
        platform
            .view_content(&ViewId::literal("test.dialog"))
            .is_some()
    );
    platform.close_dialog();
    platform.close_dialog();
    assert_eq!(platform.shell().active_view(ViewLocation::Dialog), None);
    let closed: Vec<String> = trace_kinds(&platform, mark)
        .into_iter()
        .filter(|kind| kind.starts_with("view."))
        .collect();
    assert_eq!(
        closed,
        ["view.activated test.dialog", "view.closed test.dialog"]
    );
    // Dialogs are never docked or restored.
    assert_eq!(ViewLocation::Dialog.as_str(), "dialog");
    assert_eq!(ViewLocation::parse("dialog"), None);
    assert_eq!(platform.persisted_state().active_views.get("dialog"), None);
}

#[test]
fn confirmed_action_and_its_completion_retain_the_command_owner() {
    let mut platform = Platform::builder()
        .module(module("visible", &[], |cx| cx.provide(Rc::new(42_u32))))
        .module(module("private", &[], |cx| cx.provide(Rc::new(23_u64))))
        .module(module("requester", &["visible"], |cx| {
            cx.command(command("requester.confirm"), "Confirm", |cx| {
                cx.confirm_action(
                    retrowork_platform::Question {
                        kind: "test-consent",
                        title: "Continue?".into(),
                        detail: "Run the confirmed command".into(),
                        agree: "Continue",
                        enter: retrowork_platform::Answer::Agree,
                    },
                    |cx| {
                        assert_eq!(cx.services.get::<u32>().as_deref(), Some(&42));
                        assert!(cx.services.get::<u64>().is_none());
                        cx.services
                            .inbox()
                            .try_post(Box::new(|cx| {
                                assert_eq!(cx.services.get::<u32>().as_deref(), Some(&42));
                                assert!(cx.services.get::<u64>().is_none());
                                cx.shell.set_status("Confirmed completion");
                            }))
                            .expect("queue the completion");
                        cx.shell.set_status("Confirmed action");
                        Ok(())
                    },
                )
                .map_err(CommandError::failed)
            })
        }))
        .build();
    platform
        .execute(&command("requester.confirm"), None)
        .unwrap();
    let confirmation = platform.shell_mut().take_confirmation().unwrap();
    platform.answer_confirmation(&confirmation, true);
    assert_eq!(platform.shell().status(), "Confirmed action");
    platform.pump();
    assert_eq!(platform.shell().status(), "Confirmed completion");
}
