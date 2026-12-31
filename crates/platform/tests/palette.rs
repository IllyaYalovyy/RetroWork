//! What the command palette lists and matches, through the platform's public
//! API.

use std::{cell::RefCell, rc::Rc};

use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandDefinition, CommandError, CommandId,
    FocusTarget, MenuContext, MenuId, Module, ModuleManifest, PaletteCommand, Platform, ViewId,
    ViewLocation,
    core::{COMMAND_PALETTE, MENU_TOOLS},
    matching_commands, matching_names,
};
use semver::Version;
use serde_json::{Value, json};

fn id(command: &'static str) -> CommandId {
    CommandId::literal(command)
}

/// Commands offered every way a module can offer them, and some not at all.
struct Offers;

impl Module for Offers {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.offers", "Offers", Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let tools = || MenuId::literal(MENU_TOOLS);
        for (command, title) in [
            ("t.plain", "Plain Command"),
            ("t.hidden", "Hidden Command"),
            ("t.context", "Context Only"),
            ("t.listed", "List Only"),
            ("t.button", "Button Only"),
        ] {
            cx.command(id(command), title, |_| Ok(()))?;
        }
        cx.register_command(
            CommandDefinition::new(id("t.set"), "Set Value", |_| Ok(())).requires_arguments(),
        )?;
        cx.register_command(
            CommandDefinition::new(id("t.bare"), "Bare Value", |_| Ok(())).requires_arguments(),
        )?;
        cx.register_command(
            CommandDefinition::new(id("t.choose"), "Choose", |_| Ok(())).choices(|_, _| {
                ["one", "two"]
                    .map(|name| Choice {
                        id: name.into(),
                        label: name.to_uppercase(),
                        args: json!({ "name": name }),
                        selected: false,
                        unavailable: None,
                    })
                    .to_vec()
            }),
        )?;
        cx.register_command(
            CommandDefinition::new(id("t.empty"), "Recent Items", |_| Ok(()))
                .choices(|_, _| Vec::new()),
        )?;
        cx.register_command(
            CommandDefinition::new(id("t.refused"), "Refused", |_| Ok(()))
                .available_when(|_, _, _| Err("not today".into())),
        )?;
        cx.command_keywords(&id("t.refused"), &["denied"])?;

        cx.menu_item(
            tools(),
            "plain",
            "Do the Plain Thing",
            id("t.plain"),
            None,
            0,
        )?;
        // The same command with the same arguments is listed once.
        cx.menu_item(
            tools(),
            "plain-again",
            "Plain Again",
            id("t.plain"),
            None,
            1,
        )?;
        cx.menu_item(tools(), "low", "Set Low", id("t.set"), Some(json!(1)), 2)?;
        cx.menu_item(tools(), "high", "Set High", id("t.set"), Some(json!(2)), 3)?;
        cx.menu_item(tools(), "choose", "Choose Name", id("t.choose"), None, 4)?;
        cx.menu_item(tools(), "empty", "Recent", id("t.empty"), None, 5)?;
        cx.menu_item(tools(), "refused", "Refused", id("t.refused"), None, 6)?;
        cx.key_binding("ctrl-alt-9", id("t.set"), Some(json!(2)))?;
        cx.key_binding("ctrl-alt-8", id("t.hidden"), None)?;
        // A command a menu offers is not listed again for its other controls.
        cx.context_menu_item(
            MenuContext::Editor,
            "plain",
            "Plain Here",
            id("t.plain"),
            None,
            0,
        )?;
        cx.context_menu_item(
            MenuContext::Editor,
            "context",
            "Only Here",
            id("t.context"),
            None,
            1,
        )?;
        cx.view(
            ViewId::literal("t.rows"),
            "Rows",
            ViewLocation::Bottom,
            50,
            Rc::new(Rows),
        )?;
        cx.context_menu_item(
            MenuContext::ListRow(ViewId::literal("t.rows")),
            "listed",
            "From a Row",
            id("t.listed"),
            None,
            0,
        )?;
        cx.toolbar_item("t.button", "Push", None, id("t.button"), None, 0)
    }
}

struct Rows;

impl retrowork_platform::ViewProvider for Rows {
    fn content(&self, _: &retrowork_platform::Shell) -> retrowork_platform::ViewContent {
        retrowork_platform::ViewContent::Text(retrowork_platform::TextModel::default())
    }
}

fn platform() -> Platform {
    let platform = Platform::builder().module(Offers).build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform
}

fn entry<'a>(commands: &'a [PaletteCommand], entry: &str) -> &'a PaletteCommand {
    commands
        .iter()
        .find(|command| command.id == entry)
        .unwrap_or_else(|| panic!("no entry {entry}"))
}

fn paths(commands: &[PaletteCommand], query: &str) -> Vec<String> {
    matching_commands(commands, query, &[])
        .into_iter()
        .map(|found| commands[found.index].path())
        .collect()
}

#[test]
fn every_command_is_listed_with_its_place_and_shortcut() {
    let platform = platform();
    let commands = platform.palette_commands();
    for spec in platform.contributions().commands() {
        assert!(
            commands.iter().any(|command| command.command == spec.id),
            "{} is not listed",
            spec.id
        );
    }
    let listed = |id: &str| {
        let command = entry(&commands, id);
        let chord = command.chord.as_ref().map(|chord| chord.display());
        (command.path(), chord, command.disabled.clone())
    };
    let plain = |path: &str| (path.to_owned(), None, None);
    assert_eq!(listed("t.plain"), plain("Tools › Do the Plain Thing"));
    assert_eq!(
        commands
            .iter()
            .filter(|command| command.command == id("t.plain"))
            .count(),
        1
    );
    assert_eq!(listed("t.set"), plain("Tools › Set Low"));
    assert_eq!(
        listed("t.set#1"),
        ("Tools › Set High".into(), Some("Ctrl+Alt+9".into()), None)
    );
    assert_eq!(entry(&commands, "t.set#1").args, Some(json!(2)));
    assert_eq!(listed("t.choose~one"), plain("Tools › Choose Name: ONE"));
    assert_eq!(
        entry(&commands, "t.choose~two").args,
        Some(json!({ "name": "two" }))
    );
    assert_eq!(
        listed("t.empty").2.as_deref(),
        Some("There is nothing to choose")
    );
    assert_eq!(listed("t.refused").2.as_deref(), Some("not today"));
    assert_eq!(
        listed("t.context"),
        plain("Editor context menu › Only Here")
    );
    assert_eq!(listed("t.listed"), plain("Rows context menu › From a Row"));
    assert_eq!(listed("t.button"), plain("Toolbar › Push"));
    assert_eq!(
        listed("t.hidden"),
        ("Hidden Command".into(), Some("Ctrl+Alt+8".into()), None)
    );
    assert_eq!(
        listed("t.bare").2.as_deref(),
        Some("Needs arguments, which a menu item or control gives")
    );
    assert_eq!(
        listed(COMMAND_PALETTE),
        (
            "View › Command Palette…".into(),
            Some("Ctrl+Shift+P".into()),
            None
        )
    );
    // Menus come first, in menu order.
    assert_eq!(commands[0].place, "File");
}

#[test]
fn the_palette_command_asks_the_front_end_to_open_it() {
    let mut platform = platform();
    platform.execute(&id(COMMAND_PALETTE), None).unwrap();
    assert_eq!(
        platform.shell_mut().take_focus_request(),
        Some(FocusTarget::CommandPalette)
    );
}

#[test]
fn queries_match_loosely_and_rank_the_closest_first() {
    let platform = platform();
    let commands = platform.palette_commands();
    let all: Vec<_> = (matching_commands(&commands, "  ", &[]).into_iter())
        .map(|found| found.index)
        .collect();
    assert_eq!(all, (0..commands.len()).collect::<Vec<_>>());
    // Letters in order, and words in any order across menu and item.
    assert_eq!(paths(&commands, "pltng")[0], "Tools › Do the Plain Thing");
    assert_eq!(paths(&commands, "high tools"), ["Tools › Set High"]);
    // The registered name finds an item the menu words differently.
    assert_eq!(
        paths(&commands, "plain command"),
        ["Tools › Do the Plain Thing"]
    );
    // Equal matches: the shorter place first.
    let output = paths(&commands, "output");
    assert_eq!(output[0], "View › Output");
    assert!(output.contains(&"View › Clear Messages".to_owned()));
    // Only a query with capitals is case sensitive.
    assert_eq!(paths(&commands, "HIGH"), Vec::<String>::new());
    assert_eq!(paths(&commands, "High"), ["Tools › Set High"]);
    assert!(paths(&commands, "qqqq").is_empty());
    assert!(paths(&commands, &"x".repeat(10_000)).is_empty());
    // Other words find a command that cannot run, too.
    assert_eq!(paths(&commands, "denied"), ["Tools › Refused"]);
}

#[test]
fn a_word_matches_where_words_start_or_with_letters_in_a_row() {
    let commands = [
        "Select Build Configuration: Go",
        "Go to Line",
        "Open Generated Documentation",
        "Rename",
        "Toggle Comment",
    ]
    .map(|name| PaletteCommand {
        id: name.into(),
        command: id("t.named"),
        args: None,
        name: name.into(),
        place: String::new(),
        title: name.into(),
        keywords: &[],
        chord: None,
        disabled: None,
    });
    for (query, expected) in [
        ("go to line", &["Go to Line"] as &[&str]),
        ("gtl", &["Go to Line"]),
        ("rename", &["Rename"]),
        ("tgcm", &["Toggle Comment"]),
        ("gen doc", &["Open Generated Documentation"]),
        ("ment", &["Toggle Comment", "Open Generated Documentation"]),
        ("eti", &[]),
    ] {
        assert_eq!(paths(&commands, query), expected, "{query}");
    }
}

#[test]
fn a_match_says_which_letters_of_the_name_to_mark() {
    let platform = platform();
    let commands = platform.palette_commands();
    let marked = |query: &str| {
        let found = &matching_commands(&commands, query, &[])[0];
        let name: Vec<_> = commands[found.index].name.chars().collect();
        let letters: String = found.letters.iter().map(|letter| name[*letter]).collect();
        (commands[found.index].path(), letters)
    };
    let set_high = || "Tools › Set High".to_owned();
    assert_eq!(marked("shigh"), (set_high(), "SHigh".into()));
    // Letters of the place are not letters of the name.
    assert_eq!(marked("high tools"), (set_high(), "High".into()));
    // Nor are other words, even when the name has some of their letters.
    assert_eq!(
        marked("denied"),
        ("Tools › Refused".to_owned(), String::new())
    );
}

#[test]
fn names_are_matched_by_the_words_that_they_are_made_of() {
    let names = ["maintenance", "main", "origin/main", "fix/crash-on-start"];
    let found = |query| {
        let found = matching_names(names, query).into_iter();
        found.map(|found| names[found.index]).collect::<Vec<_>>()
    };
    assert_eq!(found(" "), names);
    assert_eq!(found("main"), ["main", "maintenance", "origin/main"]);
    // Letters from the middle of a word are no part of a name.
    assert_eq!(found("rsh"), [""; 0]);
    let words = &matching_names(names, "start cr")[0];
    assert_eq!(
        (words.index, &*words.letters),
        (3, &[4, 5, 13, 14, 15, 16, 17][..])
    );
}

#[test]
fn among_equal_matches_the_ones_used_last_come_first() {
    let platform = platform();
    let commands = platform.palette_commands();
    let first = |recent: &[String]| {
        let found = &matching_commands(&commands, "set", recent)[0];
        commands[found.index].path()
    };
    assert_eq!(first(&[]), "Tools › Set Low");
    assert_eq!(first(&["t.set#1".into()]), "Tools › Set High");
}

/// Commands whose entries differ only by their arguments; each run records
/// the arguments it got.
#[derive(Default)]
struct Variants {
    ran: Rc<RefCell<Vec<Option<Value>>>>,
}

impl Variants {
    fn command(&self, command: &'static str, title: &str) -> CommandDefinition {
        let ran = Rc::clone(&self.ran);
        CommandDefinition::new(id(command), title, move |cx| {
            ran.borrow_mut().push(cx.args.cloned());
            Ok(())
        })
    }
}

impl Module for Variants {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.variants", "Variants", Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let tools = || MenuId::literal(MENU_TOOLS);
        // Only the choice whose arguments say so can run.
        let pick = self
            .command("v.pick", "Pick")
            .choices(|_, _| {
                [("yes", true), ("no", false)]
                    .map(|(name, ok)| Choice {
                        id: name.into(),
                        label: name.into(),
                        args: json!({ "ok": ok }),
                        selected: false,
                        unavailable: None,
                    })
                    .to_vec()
            })
            .available_when(|_, _, args| match args {
                Some(args) if args["ok"] == true => Ok(()),
                _ => Err("not that one".into()),
            });
        cx.register_command(pick)?;
        // Two choices of different arguments under one id.
        let twins = self.command("v.twin", "Twin").choices(|_, _| {
            [1, 2]
                .map(|number| Choice {
                    id: "same".into(),
                    label: number.to_string(),
                    args: json!(number),
                    selected: false,
                    unavailable: None,
                })
                .to_vec()
        });
        cx.register_command(twins)?;
        cx.menu_item(tools(), "twin", "Twin", id("v.twin"), None, 2)?;
        cx.menu_item(tools(), "pick", "Pick One", id("v.pick"), None, 0)?;
        // A shortcut with the arguments of a choice is that choice.
        cx.key_binding("ctrl-alt-1", id("v.pick"), Some(json!({ "ok": true })))?;

        cx.register_command(
            self.command("v.shortcut", "Jump Ahead")
                .requires_arguments(),
        )?;
        cx.key_binding("ctrl-alt-2", id("v.shortcut"), Some(json!({ "by": 2 })))?;

        cx.register_command(self.command("v.zoom", "Zoom"))?;
        cx.menu_item(
            tools(),
            "zoom-in",
            "Zoom In",
            id("v.zoom"),
            Some(json!(1)),
            1,
        )?;
        cx.context_menu_item(
            MenuContext::Editor,
            "zoom-in",
            "Zoom In Here",
            id("v.zoom"),
            Some(json!(1)),
            0,
        )?;
        cx.context_menu_item(
            MenuContext::Editor,
            "zoom-out",
            "Zoom Out Here",
            id("v.zoom"),
            Some(json!(-1)),
            1,
        )?;
        cx.toolbar_item("zoom-out", "Out", None, id("v.zoom"), Some(json!(-1)), 0)?;
        cx.toolbar_item("zoom-reset", "Reset", None, id("v.zoom"), Some(json!(0)), 1)?;
        cx.key_binding("ctrl-alt-3", id("v.zoom"), Some(json!(0)))?;
        cx.key_binding("ctrl-alt-4", id("v.zoom"), None)
    }
}

/// A platform with [`Variants`] and the record of what its commands ran with.
fn variants() -> (Platform, Rc<RefCell<Vec<Option<Value>>>>) {
    let module = Variants::default();
    let ran = Rc::clone(&module.ran);
    let platform = Platform::builder().module(module).build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    (platform, ran)
}

/// The id, path, shortcut and reason of each entry of `command`.
fn entries_of(
    commands: &[PaletteCommand],
    command: &str,
) -> Vec<(String, String, Option<String>, Option<String>)> {
    (commands.iter())
        .filter(|entry| entry.command.as_str() == command)
        .map(|entry| {
            (
                entry.id.clone(),
                entry.path(),
                entry.chord.as_ref().map(|chord| chord.display()),
                entry.disabled.clone(),
            )
        })
        .collect()
}

/// Runs the entry `entry_id` as a front end does.
fn run(platform: &mut Platform, entry_id: &str) -> Result<(), CommandError> {
    let commands = platform.palette_commands();
    let chosen = entry(&commands, entry_id);
    platform.execute(&chosen.command, chosen.args.as_ref())
}

#[test]
fn each_choice_is_available_by_its_own_arguments() {
    let (mut platform, ran) = variants();
    assert_eq!(
        entries_of(&platform.palette_commands(), "v.pick"),
        [
            (
                "v.pick~yes".into(),
                "Tools › Pick One: yes".into(),
                Some("Ctrl+Alt+1".into()),
                None
            ),
            (
                "v.pick~no".into(),
                "Tools › Pick One: no".into(),
                None,
                Some("not that one".into())
            ),
        ]
    );
    run(&mut platform, "v.pick~yes").unwrap();
    assert_eq!(
        run(&mut platform, "v.pick~no"),
        Err(CommandError::failed("not that one"))
    );
    assert_eq!(*ran.borrow(), [Some(json!({ "ok": true }))]);
}

#[test]
fn arguments_only_a_shortcut_gives_are_found_and_run_by_name() {
    let (mut platform, ran) = variants();
    let commands = platform.palette_commands();
    assert_eq!(
        entries_of(&commands, "v.shortcut"),
        [(
            "v.shortcut".into(),
            "Jump Ahead".into(),
            Some("Ctrl+Alt+2".into()),
            None
        )]
    );
    let found = matching_commands(&commands, "jump", &[]);
    run(&mut platform, &commands[found[0].index].id).unwrap();
    assert_eq!(*ran.borrow(), [Some(json!({ "by": 2 }))]);
}

#[test]
fn each_set_of_arguments_of_a_command_is_listed_once() {
    let (platform, _) = variants();
    let commands = platform.palette_commands();
    let listed = |id: &str, path: &str, chord: Option<&str>| {
        (id.into(), path.into(), chord.map(str::to_owned), None)
    };
    assert_eq!(
        entries_of(&commands, "v.zoom"),
        [
            listed("v.zoom", "Tools › Zoom In", None),
            listed("v.zoom#1", "Editor context menu › Zoom Out Here", None),
            listed("v.zoom#2", "Toolbar › Reset", Some("Ctrl+Alt+3")),
            listed("v.zoom#3", "Zoom", Some("Ctrl+Alt+4")),
        ]
    );
    assert_eq!(
        (commands.iter())
            .filter(|entry| entry.command.as_str() == "v.zoom")
            .map(|entry| entry.args.clone())
            .collect::<Vec<_>>(),
        [Some(json!(1)), Some(json!(-1)), Some(json!(0)), None]
    );
}

#[test]
fn choices_that_share_an_id_get_their_own_entries() {
    let (mut platform, ran) = variants();
    let commands = platform.palette_commands();
    let listed = |id: &str, path: &str| (id.into(), path.into(), None, None);
    assert_eq!(
        entries_of(&commands, "v.twin"),
        [
            listed("v.twin~same", "Tools › Twin: 1"),
            listed("v.twin#1", "Tools › Twin: 2"),
        ]
    );
    run(&mut platform, "v.twin#1").unwrap();
    run(&mut platform, "v.twin~same").unwrap();
    assert_eq!(*ran.borrow(), [Some(json!(2)), Some(json!(1))]);
}
