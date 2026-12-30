//! Plugin views, trees, menus and focus: what stays in place while other
//! parts change, and which control receives input.

use super::*;

#[gpui::test]
fn a_tree_stays_scrolled_when_other_docks_change(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    let mut ui = Ui::new(&mut driver);
    // The first row in view, and where it is.
    let top = |ui: &mut Ui<'_>| {
        let snapshot = ui.wait_for("the tree", |_| true).unwrap();
        let rows = snapshot.with_prefix("view.logs.sources.node.");
        (rows[0].id.clone(), rows[0].bounds.y)
    };
    // A tall lower pane leaves the tree too little room for its rows.
    let lower = ui.visible("dock.left-lower").unwrap().bounds;
    let edge = (lower.x + lower.width / 2., lower.y);
    ui.drag(edge, (edge.0, 10.)).unwrap();
    let upper = ui.visible("dock.left").unwrap().bounds;
    let before = top(&mut ui);
    ui.scroll_at((upper.x + 60., upper.y + upper.height - 10.), 1)
        .unwrap();
    let scrolled = top(&mut ui);
    assert_ne!(scrolled, before);
    ui.press("ctrl-j").unwrap();
    ui.expect_absent("dock.bottom").unwrap();
    assert_eq!(top(&mut ui), scrolled);
}

/// A tall tree that follows the caret of the open source, and the same table
/// drawn by the workbench and by the component library.
struct SidebarPlugin;

/// The number of symbols in [`symbol_source`].
const SYMBOLS: usize = 120;

/// Source with a symbol on every even line and nothing on the lines between.
fn symbol_source() -> String {
    let symbols = (0..SYMBOLS).map(|row| format!("\nfn symbol_{row}() {{}}"));
    symbols.collect::<Vec<_>>().join("\n")
}

/// Lists the symbols of [`symbol_source`] and selects the one on the caret's
/// line, if any.
struct FollowingTree;

impl ViewProvider for FollowingTree {
    fn content(&self, shell: &Shell) -> ViewContent {
        let caret = (shell.active_document())
            .and_then(|document| document.provider.analysis_session())
            .map(|session| session.cursor());
        let node = |row: usize| {
            retrowork_platform::TreeNode::leaf(row.to_string(), format!("Symbol {row}"))
        };
        ViewContent::Tree(retrowork_platform::TreeModel {
            roots: (0..SYMBOLS).map(node).collect(),
            selected: (caret.filter(|caret| caret.line % 2 == 0))
                .map(|caret| (caret.line / 2 - 1).to_string()),
            follows: caret.map(retrowork_platform::Followed::Caret),
            ..Default::default()
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        use retrowork_platform::ViewEvent::{TreeActivate, TreeSelect};
        if let TreeSelect(node) | TreeActivate(node) = event {
            let path = PathBuf::from(&cx.shell.active_document().unwrap().resource);
            let line = 2 * (node.parse::<usize>().unwrap() + 1);
            let point = retrowork_platform::TextPoint::new(line, 1);
            retrowork_editor::open_source(cx.shell, &path, point);
        }
        Ok(())
    }
}

/// A table drawn by the given control. Its selected row is shared.
struct WideTable(
    Rc<std::cell::Cell<Option<usize>>>,
    fn(retrowork_platform::TableModel) -> ViewContent,
);

impl ViewProvider for WideTable {
    fn content(&self, _: &Shell) -> ViewContent {
        let column = retrowork_platform::TableColumn::new;
        let row = |message: &str| retrowork_platform::TableRow {
            kind: None,
            cells: vec!["error".into(), message.into(), "main.rs:1".into()],
            tone: Tone::Error,
        };
        self.1(retrowork_platform::TableModel {
            columns: vec![
                column("Severity", Some(80.)),
                column("Message", None),
                column("Location", Some(120.)),
            ],
            rows: Rc::new(vec![row("mismatched types"), row("unresolved module")]),
            selected: self.0.get(),
            filter: None,
            summary: String::new(),
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        if let retrowork_platform::ViewEvent::RowSelect(row) = event {
            self.0.set(Some(row));
        }
        Ok(())
    }
}

impl Module for SidebarPlugin {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.sidebar", "Sidebar", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.view(
            ViewId::literal("test.tree"),
            "Tree",
            ViewLocation::LeftLower,
            0,
            Rc::new(FollowingTree),
        )?;
        let selected = Rc::default();
        for (id, title, draw) in [
            ("test.table", "Table", ViewContent::Table as fn(_) -> _),
            ("test.grid", "Grid", ViewContent::ComponentTable),
        ] {
            let provider = Rc::new(WideTable(Rc::clone(&selected), draw));
            cx.view(
                ViewId::literal(id),
                title,
                ViewLocation::Bottom,
                0,
                provider,
            )?;
        }
        Ok(())
    }
}

#[gpui::test]
fn a_tree_that_follows_the_caret_keeps_its_node_in_view(cx: &mut TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("symbols.txt");
    fs::write(&path, symbol_source()).unwrap();
    let platform = Platform::builder()
        .module(retrowork_editor::EditorModule)
        .module(SidebarPlugin)
        .build();
    let mut driver = Headless::launch(cx, open_test_source(platform, &path));
    let mut ui = Ui::new(&mut driver);
    let node = |row: usize| format!("view.test.tree.node.{row}");
    // Whether the row is highlighted, and how much of it is in view. Rows out of
    // view are not drawn.
    let seen = |ui: &mut Ui<'_>, row: usize| {
        let snapshot = ui.wait_for("the tree", |_| true).unwrap();
        let Some(node) = snapshot.find(&node(row)) else {
            return HIDDEN;
        };
        let height = node.visible.map_or(0., |visible| visible.height);
        (node.selected, height / node.bounds.height)
    };
    const SHOWN: (bool, f32) = (true, 1.);
    const HIDDEN: (bool, f32) = (false, 0.);
    let last = SYMBOLS - 1;
    ui.click("doc.source").unwrap();
    ui.press("ctrl-end").unwrap();
    assert_eq!(seen(&mut ui, last), SHOWN);
    ui.press("ctrl-home").unwrap();
    assert_eq!(seen(&mut ui, last), (false, 1.), "no symbol, no scrolling");
    ui.press("down").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // The user can look elsewhere until the caret moves, even on its line.
    let list = ui.visible("dock.left-lower").unwrap().bounds;
    let look_elsewhere = |ui: &mut Ui<'_>| {
        ui.scroll_at(list.center(), 5).unwrap();
        assert_eq!(seen(ui, 0), HIDDEN);
    };
    look_elsewhere(&mut ui);
    ui.press("ctrl-j").unwrap();
    assert_eq!(seen(&mut ui, 0), HIDDEN);
    ui.press("right").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);
    ui.press("left").unwrap();

    // Showing the tree again finds the node, though the caret did not move.
    look_elsewhere(&mut ui);
    ui.press("ctrl-b").unwrap();
    ui.expect_absent("dock.left-lower").unwrap();
    ui.press("ctrl-b").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // Leaving the symbol and coming back to the same place is a move too.
    look_elsewhere(&mut ui);
    ui.press("up").unwrap();
    ui.expect_text_contains("doc.position", "Ln 1, Col 1")
        .unwrap();
    assert_eq!(seen(&mut ui, 0), HIDDEN);
    ui.press("down").unwrap();
    ui.expect_text_contains("doc.position", "Ln 2, Col 1")
        .unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // So is the first move after clicks that left the caret where it was.
    ui.double_click(&node(0)).unwrap();
    look_elsewhere(&mut ui);
    ui.press("right").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);

    // A click on a cut-off row leaves it under the pointer.
    ui.scroll_at(list.center(), 10).unwrap();
    let snapshot = ui.wait_for("the tree", |_| true).unwrap();
    let rows = snapshot.with_prefix("view.test.tree.node.");
    assert!(rows.len() < SYMBOLS / 2, "{} rows", rows.len());
    let cut = (rows.into_iter())
        .find(|node| {
            let height = node.visible.map_or(0., |visible| visible.height);
            height > 2. && height < node.bounds.height - 2.
        })
        .expect("a row is cut off")
        .clone();
    ui.click(&cut.id).unwrap();
    ui.expect_selected(&cut.id, true).unwrap();
    assert_eq!(ui.visible(&cut.id).unwrap().bounds, cut.bounds);

    // The keys reach rows that were never drawn.
    ui.press("home").unwrap();
    assert_eq!(seen(&mut ui, 0), SHOWN);
    ui.press("end").unwrap();
    assert_eq!(seen(&mut ui, last), SHOWN);
}

#[gpui::test]
fn queued_work_yields_to_pointer_and_keyboard_input(cx: &mut TestAppContext) {
    use retrowork_platform::INBOX_CAPACITY;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let packages = sample_packages();
    let platform = demo_platform(packages.path(), None);
    let inbox = platform.services().inbox().clone();
    let mut driver = Headless::launch(cx, platform);
    let completed = Arc::new(AtomicUsize::new(0));
    // Fills the queue, beside what other threads have put there.
    let fill = || {
        let post = |_: &usize| {
            let completed = completed.clone();
            let work = Box::new(move |_: &mut retrowork_platform::CommandContext<'_>| {
                completed.fetch_add(1, Ordering::SeqCst);
            });
            inbox.try_post(work).is_ok()
        };
        (0..INBOX_CAPACITY).take_while(post).count()
    };
    let queued = fill();
    assert!(queued > INBOX_CAPACITY / 2, "{queued}");
    // The window takes some of them in each frame, and may be done with this one.
    driver.frame();
    driver.cx.run_until_parked();
    let first = completed.load(Ordering::SeqCst);
    assert!((1..=64).contains(&first), "{first} of {queued}");
    Ui::new(&mut driver).click(SOURCE_AUTH).unwrap();
    assert!(completed.load(Ordering::SeqCst) < queued);
    assert!(driver.cx.read(|cx| {
        driver
            .workbench
            .read(cx)
            .platform()
            .shell()
            .active_document()
            .is_some()
    }));

    let queued = queued + fill();
    Ui::new(&mut driver).press("ctrl-f").unwrap();
    assert!(completed.load(Ordering::SeqCst) < queued);
    Ui::new(&mut driver).type_text("level:warn").unwrap();
    Ui::new(&mut driver)
        .expect_text("doc.summary", "2 of 12 records")
        .unwrap();
    for _ in 0..INBOX_CAPACITY {
        if completed.load(Ordering::SeqCst) == queued {
            break;
        }
        driver.frame();
    }
    assert_eq!(completed.load(Ordering::SeqCst), queued);
}

#[gpui::test]
fn native_views_must_observe_declared_controls_without_duplicate_ids(cx: &mut TestAppContext) {
    use gpui::{IntoElement, ParentElement, Styled};
    use retrowork_platform::{NativeModel, NativeProvider};
    use retrowork_workbench::{
        semantics::{Control, Role},
        views::{ViewContext, ViewRenderer, ViewRenderers, WorkbenchModule},
    };
    #[derive(Clone, Debug, PartialEq)]
    struct Model;
    impl NativeModel for Model {
        type Event = ();
    }
    struct Provider;
    impl NativeProvider for Provider {
        type Model = Model;
        fn model(&self, _: &Shell) -> Model {
            Model
        }
        fn handle_native(
            &self,
            _: &(),
            _: &mut retrowork_platform::CommandContext<'_>,
        ) -> Result<(), retrowork_platform::CommandError> {
            Ok(())
        }
    }
    struct Renderer(bool);
    impl ViewRenderer for Renderer {
        type Model = Model;
        fn controls(&self) -> &'static [&'static str] {
            &["button"]
        }
        fn render(&self, _: &Model, context: &mut ViewContext<'_, ()>) -> gpui::AnyElement {
            let mut element = gpui::div().relative().child("Button");
            if self.0 {
                element = element
                    .child(context.observe(Control::new("button", Role::Button, "Button")))
                    .child(context.observe(Control::new("button", Role::Button, "Button")));
            }
            element.into_any_element()
        }
    }
    struct Plugin(bool);
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.observation",
                "Observation",
                semver::Version::new(1, 0, 0),
            )
            .depends_on(Dependency::literal(
                retrowork_workbench::views::MODULE_ID,
                "^0.1",
            ))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.require_service::<ViewRenderers>()?
                .register(cx, Renderer(self.0))?;
            cx.view(
                ViewId::literal("test.observation"),
                "Observation",
                ViewLocation::Bottom,
                -100,
                Rc::new(Provider),
            )
        }
    }
    for (duplicate, expected) in [
        (false, "missing observed control"),
        (true, "duplicate element id"),
    ] {
        let platform = Platform::builder()
            .module(WorkbenchModule)
            .module(Plugin(duplicate))
            .build();
        let mut driver = Headless::launch(cx, platform);
        let error = driver.snapshot().unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[gpui::test]
fn system_folder_cancellation_restores_shortcuts(cx: &mut TestAppContext) {
    let packages = sample_packages();
    let mut driver = Headless::launch(cx, demo_platform(packages.path(), None));
    for _ in 0..2 {
        Ui::new(&mut driver).press("ctrl-o").unwrap();
        assert!(driver.cx.did_prompt_for_paths());
        driver.cx.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            assert_eq!(options.prompt.as_deref(), Some("Open"));
            None
        });
        driver.frame();
    }
}

#[gpui::test]
fn document_filter_submission_keeps_workbench_shortcuts_working(cx: &mut TestAppContext) {
    use retrowork_platform::{
        CommandContext, CommandError, DocumentFactory, DocumentKind, FilterModel, FocusTarget,
        OpenRequest, OpenedDocument, TableModel, ViewEvent,
    };
    use std::cell::RefCell;

    #[derive(Clone, Default)]
    struct Filter(Rc<RefCell<String>>, bool);
    impl DocumentFactory for Filter {
        fn open(
            &self,
            request: &OpenRequest<'_>,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "Filter".into(),
                provider: Rc::new(Self(self.0.clone(), request.resource == "result")),
            })
        }
    }
    impl ViewProvider for Filter {
        fn content(&self, _: &Shell) -> ViewContent {
            if self.1 {
                return ViewContent::Source(retrowork_platform::SourceModel {
                    editing: None,
                    text: std::sync::Arc::from(self.0.borrow().as_str()),
                    reveal: None,
                    message: String::new(),
                    actions: Vec::new(),
                    language: None,
                    style: Default::default(),
                });
            }
            ViewContent::Table(TableModel {
                columns: vec![],
                rows: Rc::default(),
                selected: None,
                filter: Some(FilterModel {
                    text: self.0.borrow().clone(),
                    placeholder: "Query".into(),
                }),
                summary: String::new(),
            })
        }
        fn handle(
            &self,
            event: ViewEvent,
            cx: &mut CommandContext<'_>,
        ) -> Result<(), CommandError> {
            match event {
                ViewEvent::FilterChanged(text) => *self.0.borrow_mut() = text,
                ViewEvent::InputSubmitted(text) => {
                    cx.shell.set_status(format!("Submitted: {text}"));
                    cx.shell
                        .open_document(DocumentKind::literal("test.filter"), "result");
                }
                _ => {}
            }
            Ok(())
        }
    }
    struct Plugin;
    impl Module for Plugin {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.filter-submit",
                "Filter",
                semver::Version::new(0, 1, 0),
            )
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(
                DocumentKind::literal("test.filter"),
                Rc::new(Filter::default()),
            )?;
            cx.command(CommandId::literal("test.open-filter"), "Filter", |cx| {
                cx.shell
                    .open_document(DocumentKind::literal("test.filter"), "filter");
                cx.shell.request_focus(FocusTarget::DocumentFilter);
                Ok(())
            })?;
            cx.key_binding("ctrl-p", CommandId::literal("test.open-filter"), None)
        }
    }
    let mut driver = Headless::launch(cx, Platform::builder().module(Plugin).build());
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-p").unwrap();
    ui.expect_focused("doc.filter").unwrap();
    ui.type_text("query").unwrap();
    ui.press("enter").unwrap();
    ui.expect_text_contains("status.message", "Submitted: query")
        .unwrap();
    ui.expect_text("doc.source", "query").unwrap();
    for _ in 0..2 {
        ui.press("ctrl-p").unwrap();
        ui.expect_focused("doc.filter").unwrap();
        ui.expect_text("doc.filter", "query").unwrap();
        ui.press("enter").unwrap();
        ui.expect_text("doc.source", "query").unwrap();
    }
}

/// A turning spinner asks for frames forever, so a native test would never
/// see the screen catch up with the frame it compares. Automation stills it.
#[gpui::test]
fn automation_draws_a_spinning_status_still(cx: &mut TestAppContext) {
    struct Spinning;
    impl Module for Spinning {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.spinning", "Spinning", semver::Version::new(1, 0, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.status_indicator("test.spinning", 0, None, |_| {
                let mut label = retrowork_platform::StatusLabel::new("Waiting");
                label.progress = Some(retrowork_platform::StatusProgress::Unknown);
                Some(label)
            });
            Ok(())
        }
    }
    let platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(Spinning)
        .build();
    let mut driver = Headless::launch(cx, platform);
    // Counts the frames that one fresh draw asks for.
    let frames_requested = |driver: &mut Headless| {
        driver.cx.run_until_parked();
        driver
            .cx
            .update_window(driver.window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.refresh();
                window.draw(cx).clear(cx);
                window.simulate_next_frame(cx)
            })
            .unwrap()
    };
    assert!(frames_requested(&mut driver) > 0);

    driver
        .cx
        .update(retrowork_workbench::automation::reduce_motion);
    assert_eq!(frames_requested(&mut driver), 0);
    Ui::new(&mut driver)
        .expect_text("test.spinning", "Waiting")
        .unwrap();
}

/// A tree and a list whose context menus run one command each. The tree's
/// command reports the selected node and refuses node `b`; the list's
/// reports the selected row.
struct ContextPlugin;

/// What the test views have selected.
#[derive(Default)]
struct ContextSelection {
    node: std::cell::RefCell<Option<String>>,
    row: std::cell::Cell<Option<usize>>,
}

struct ContextTree(Rc<ContextSelection>);

impl ViewProvider for ContextTree {
    fn content(&self, _: &Shell) -> ViewContent {
        let leaf = |id: &str| retrowork_platform::TreeNode::leaf(id, format!("Node {id}"));
        ViewContent::Tree(retrowork_platform::TreeModel {
            roots: vec![leaf("a"), leaf("b")],
            selected: self.0.node.borrow().clone(),
            ..Default::default()
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        if let retrowork_platform::ViewEvent::TreeSelect(node) = event {
            *self.0.node.borrow_mut() = Some(node);
        }
        Ok(())
    }
}

struct ContextList(Rc<ContextSelection>);

impl ViewProvider for ContextList {
    fn content(&self, _: &Shell) -> ViewContent {
        let row = |text: &str| retrowork_platform::TableRow {
            kind: None,
            cells: vec![text.into()],
            tone: Tone::Normal,
        };
        ViewContent::Table(retrowork_platform::TableModel {
            columns: vec![retrowork_platform::TableColumn::new("Row", None)],
            rows: Rc::new(vec![row("first"), row("second")]),
            selected: self.0.row.get(),
            filter: None,
            summary: String::new(),
        })
    }

    fn handle(
        &self,
        event: retrowork_platform::ViewEvent,
        _: &mut retrowork_platform::CommandContext<'_>,
    ) -> Result<(), retrowork_platform::CommandError> {
        if let retrowork_platform::ViewEvent::RowSelect(row) = event {
            self.0.row.set(Some(row));
        }
        Ok(())
    }
}

impl Module for ContextPlugin {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.context", "Context", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        use retrowork_platform::{CommandDefinition, MenuContext};
        let selection = Rc::new(ContextSelection::default());
        cx.view(
            ViewId::literal("test.items"),
            "Items",
            ViewLocation::Left,
            -100,
            Rc::new(ContextTree(Rc::clone(&selection))),
        )?;
        cx.view(
            ViewId::literal("test.rows"),
            "Rows",
            ViewLocation::Bottom,
            -100,
            Rc::new(ContextList(Rc::clone(&selection))),
        )?;
        let (reported, checked) = (Rc::clone(&selection), Rc::clone(&selection));
        cx.register_command(
            CommandDefinition::new(CommandId::literal("test.which"), "Which", move |cx| {
                let node = reported.node.borrow().clone().unwrap_or_default();
                cx.shell
                    .output()
                    .append(format!("which {node}"), Tone::Normal);
                Ok(())
            })
            .available_when(move |_, _, _| match checked.node.borrow().as_deref() {
                Some("b") => Err("b is not allowed".into()),
                _ => Ok(()),
            }),
        )?;
        cx.command(CommandId::literal("test.row"), "Row", move |cx| {
            let row = selection.row.get().unwrap_or_default();
            cx.shell.output().append(format!("row {row}"), Tone::Normal);
            Ok(())
        })?;
        cx.context_menu_item(
            MenuContext::TreeNode(ViewId::literal("test.items")),
            "which",
            "Which",
            CommandId::literal("test.which"),
            None,
            0,
        )?;
        cx.context_menu_item(
            MenuContext::ListRow(ViewId::literal("test.rows")),
            "row",
            "Row",
            CommandId::literal("test.row"),
            None,
            0,
        )
    }
}

const ITEMS_MENU: &str = "context.tree.test.items";

const WHICH: &str = "context.tree.test.items.which";

const ROWS_MENU: &str = "context.list.test.rows";

/// Opens the menus of the test tree and list by pointer and keyboard,
/// checks that they act on the item under the pointer and that Escape runs
/// nothing.
fn use_context_menus(ui: &mut Ui<'_>) -> Outcome {
    ui.click("view.test.items.node.a")?;
    // The right-click selects `b`, whose command is unavailable.
    ui.right_click("view.test.items.node.b")?;
    ui.expect_selected("view.test.items.node.b", true)?;
    let item = ui.visible(WHICH)?;
    if item.disabled_reason.as_deref() != Some("b is not allowed") {
        return Err(format!("`{WHICH}` is not disabled for `b`: {item:?}"));
    }
    let reason = ui.visible(&format!("{WHICH}.reason"))?;
    assert_eq!(reason.label, "b is not allowed");
    let mark = ui.trace_mark()?;
    ui.press("escape")?;
    ui.expect_absent(ITEMS_MENU)?;
    ui.expect_trace(mark, &[("context_menu.closed", ITEMS_MENU)])?;
    ui.expect_no_trace(mark, "command.executed")?;

    // A right-click on `a` acts on `a`, not on the selected `b`.
    ui.right_click("view.test.items.node.a")?;
    let mark = ui.trace_mark()?;
    ui.click(WHICH)?;
    ui.expect_absent(ITEMS_MENU)?;
    ui.expect_trace(
        mark,
        &[("ui.activate", WHICH), ("command.executed", "test.which")],
    )?;
    ui.click("dock.bottom.tab.output")?;
    ui.expect_output_contains("which a")?;

    // The menu key opens the menu of the selected node; Enter runs the
    // highlighted item.
    ui.click("dock.left.tab.test.items")?;
    let mark = ui.trace_mark()?;
    ui.press("menu")?;
    ui.expect_present(ITEMS_MENU)?;
    ui.press("down")?;
    ui.press("enter")?;
    ui.expect_trace(
        mark,
        &[
            ("ui.activate", "key.menu"),
            ("ui.activate", WHICH),
            ("command.executed", "test.which"),
        ],
    )?;

    ui.click("dock.bottom.tab.test.rows")?;
    ui.right_click("view.test.rows.row.1")?;
    ui.expect_selected("view.test.rows.row.1", true)?;
    let mark = ui.trace_mark()?;
    ui.click("context.list.test.rows.row")?;
    ui.expect_trace(mark, &[("command.executed", "test.row")])?;
    ui.click("dock.bottom.tab.output")?;
    ui.expect_output_contains("row 1")?;
    // Shift+F10 opens the menu of the row clicked last, once it is shown.
    ui.click("dock.bottom.tab.test.rows")?;
    let mark = ui.trace_mark()?;
    ui.press("shift-f10")?;
    ui.expect_present(ROWS_MENU)?;
    ui.press("escape")?;
    ui.expect_absent(ROWS_MENU)?;
    ui.expect_trace(mark, &[("ui.activate", "key.shift-f10")])?;
    ui.expect_no_trace(mark, "command.executed")
}

fn context_window(cx: &mut TestAppContext) -> Headless {
    let platform = Platform::builder().module(ContextPlugin).build();
    assert!(platform.modules().iter().all(|module| module.is_active()));
    platform.shell().output().clear();
    Headless::launch(cx, platform)
}

#[gpui::test]
fn context_menus_act_on_the_item_under_the_pointer(cx: &mut TestAppContext) {
    let mut driver = context_window(cx);
    use_context_menus(&mut Ui::new(&mut driver)).unwrap();
    let inventory = driver.cx.read(|cx| driver.workbench.read(cx).inventory());
    for control in [
        WHICH,
        "context.list.test.rows.row",
        "key.menu",
        "key.shift-f10",
    ] {
        assert!(inventory.iter().any(|item| item == control), "{control}");
    }
}

/// Two panes on the right that link to the line of the caret. Their text is
/// dropped while the first one is hidden, until the caret moves to another line.
#[derive(Clone, Default)]
struct CaretPane(Rc<std::cell::Cell<(usize, bool)>>);

impl Module for CaretPane {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.caret", "Caret", semver::Version::new(0, 1, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.observe_documents(Rc::new(self.clone()));
        let pane = Rc::new(self.clone());
        let view = ViewId::literal("test.caret");
        cx.view(view, "Caret", ViewLocation::Right, 1, pane.clone())?;
        let view = ViewId::literal("test.other");
        cx.view(view, "Other", ViewLocation::Right, 2, pane)
    }
}

impl retrowork_platform::DocumentObserver for CaretPane {
    fn documents_changed(&self, shell: &Shell) {
        let caret = (shell.active_document()).and_then(|document| shell.cursor(document.id));
        let line = caret.map_or(0, |caret| caret.line);
        let (seen, has_text) = self.0.get();
        let has_text = shell.is_view_shown("test.caret") && (has_text || line != seen);
        self.0.set((line, has_text));
    }
}

impl ViewProvider for CaretPane {
    fn content(&self, _: &Shell) -> ViewContent {
        let (line, has_text) = self.0.get();
        let text = format!("[Line {line}](https://example.com/{line})");
        ViewContent::Markdown(MarkdownModel {
            text: if has_text { text } else { String::new() }.into(),
            empty_hint: "Waiting".into(),
            ..MarkdownModel::default()
        })
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let ViewEvent::OpenLink(address) = event {
            cx.shell.ask_desktop(DesktopRequest::Browse(address));
        }
        Ok(())
    }
}

#[gpui::test]
fn a_pane_on_the_right_follows_the_caret_and_opens_its_links(cx: &mut TestAppContext) {
    const TEXT: &str = "view.test.caret.text";
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("note.txt");
    fs::write(&path, "one\ntwo\nthree\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(CaretPane::default())
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    driver
        .cx
        .executor()
        .advance_clock(Duration::from_millis(500));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text(TEXT, "[Line 2](https://example.com/2)")
        .unwrap();
    ui.expect_focused("doc.source").unwrap();

    let text = ui.visible(TEXT).unwrap().bounds;
    ui.click_at(text.x + 20., text.y + 10.).unwrap();
    assert_eq!(
        driver.cx.opened_url().as_deref(),
        Some("https://example.com/2")
    );
    // Its dock hides and comes back with a key.
    let mut ui = Ui::new(&mut driver);
    ui.press("ctrl-shift-b").unwrap();
    ui.expect_absent("dock.right").unwrap();
    ui.press("ctrl-shift-b").unwrap();
    ui.expect_selected("dock.right.tab.test.caret", true)
        .unwrap();
}

#[gpui::test]
fn a_click_on_the_tab_of_formatted_text_never_types_into_the_source(cx: &mut TestAppContext) {
    const TAB: &str = "dock.right.tab.test.caret";
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("note.txt");
    fs::write(&path, "one\ntwo\n").unwrap();
    let mut platform = Platform::builder()
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(retrowork_editor::EditorModule)
        .module(CaretPane::default())
        .build();
    retrowork_editor::open_source_file(platform.shell_mut(), &path);
    platform.flush_requests().unwrap();
    let mut driver = Headless::launch(cx, platform);
    let mut ui = Ui::new(&mut driver);
    ui.click("doc.source").unwrap();
    ui.press("ctrl-home").unwrap();
    ui.press("down").unwrap();
    driver
        .cx
        .executor()
        .advance_clock(Duration::from_millis(500));
    let mut ui = Ui::new(&mut driver);
    ui.expect_text_contains("view.test.caret.text", "Line 2")
        .unwrap();

    // The text takes the keyboard when it is there.
    ui.click(TAB).unwrap();
    ui.type_text("x").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();

    // Coming back, the pane has only its hint.
    ui.click("dock.right.tab.test.other").unwrap();
    ui.click("doc.source").unwrap();
    driver
        .cx
        .executor()
        .advance_clock(Duration::from_millis(500));
    let mut ui = Ui::new(&mut driver);
    ui.click(TAB).unwrap();
    ui.expect_absent("view.test.caret.text").unwrap();
    ui.type_text("y").unwrap();
    ui.press("delete").unwrap();
    ui.expect_text("doc.save-state", "Saved").unwrap();
}

/// Where a renderer panics.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    Render,
    Layout,
    Paint,
    Click,
    Event,
}

/// Draws a view with a renderer that panics.
#[derive(Clone, Copy)]
struct BadRenderer(Fault);

impl BadRenderer {
    fn reach(self, place: Fault) {
        assert!(self.0 != place, "no picture");
    }
}

#[derive(Clone, Debug, PartialEq)]
struct BadModel;

impl retrowork_platform::NativeModel for BadModel {
    type Event = ();
}

impl retrowork_platform::NativeProvider for BadRenderer {
    type Model = BadModel;

    fn model(&self, _: &Shell) -> BadModel {
        BadModel
    }

    fn handle_native(&self, (): &(), _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        Ok(())
    }
}

impl retrowork_workbench::views::ViewRenderer for BadRenderer {
    type Model = BadModel;

    fn controls(&self) -> &'static [&'static str] {
        &[]
    }

    fn render(
        &self,
        _: &BadModel,
        context: &mut retrowork_workbench::views::ViewContext<'_, ()>,
    ) -> gpui::AnyElement {
        use gpui::{
            InteractiveElement as _, IntoElement as _, ParentElement as _,
            StatefulInteractiveElement as _, Styled as _,
        };
        use retrowork_workbench::semantics::{Control, Role};

        let bad = *self;
        bad.reach(Fault::Render);
        let (guard, painted) = (context.guard(), context.guard());
        let picture = gpui::canvas(
            move |_, _, _| drop(guard.call(|| bad.reach(Fault::Layout))),
            move |_, (), _, _| drop(painted.call(|| bad.reach(Fault::Paint))),
        );
        let guard = context.guard();
        let clicked = context.component_listener("picture", move |_: &gpui::ClickEvent| {
            bad.reach(Fault::Event);
            Some(())
        });
        gpui::div()
            .id("picture")
            .size_full()
            .child(picture)
            .child(context.observe(Control::new("picture", Role::Button, "Picture")))
            .on_mouse_down(gpui::MouseButton::Left, move |_, _, _| {
                let _ = guard.call(|| bad.reach(Fault::Click));
            })
            .on_click(clicked)
            .into_any_element()
    }
}

impl Module for BadRenderer {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("test.bad", "Bad Renderer", semver::Version::new(1, 0, 0))
            .depends_on(Dependency::literal("retrowork.workbench", "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<retrowork_workbench::views::ViewRenderers>()?
            .register(cx, *self)?;
        let bottom = ViewLocation::Bottom;
        cx.view(
            ViewId::literal("test.bad"),
            "Bad",
            bottom,
            -1,
            Rc::new(*self),
        )
    }
}

#[gpui::test]
fn a_view_says_that_its_module_panicked_and_the_rest_works_on(cx: &mut TestAppContext) {
    let packages = sample_packages();
    for (item, reason) in [
        ("panic-in-command", "the sample command was asked to panic"),
        ("panic-in-view", "the sample view was asked to panic"),
    ] {
        // The list of all panels fits into this height.
        let platform = demo_platform(packages.path(), None);
        let mut driver = Headless::launch_sized(cx, platform, (1200, 1200));
        let mut ui = Ui::new(&mut driver);
        ui.click("dock.bottom.more").unwrap();
        ui.click("dock.bottom.more.sample.panic").unwrap();
        ui.expect_present("view.sample.panic.line.0").unwrap();
        ui.click("menu.tools").unwrap();
        ui.click(&format!("menu.tools.{item}")).unwrap();
        let failure = format!("The module Panic Sample (sample.panic) failed: {reason}");
        ui.expect_text("view.sample.panic.failure", &failure)
            .unwrap();
        ui.expect_text("status.message", &failure).unwrap();
        ui.expect_text("status.modules", "1 failed").unwrap();

        // Its commands cannot run. Those of other modules can.
        ui.click("menu.tools").unwrap();
        let of_module = ui.visible("menu.tools.panic-in-view").unwrap();
        assert_eq!(of_module.disabled_reason, Some(failure.clone()));
        ui.press("escape").unwrap();
        ui.click(SOURCE_AUTH).unwrap();
        ui.press("enter").unwrap();
        ui.expect_present(TAB_AUTH).unwrap();
        ui.click("status.modules").unwrap();
        ui.expect_output_contains(&format!("FAILED: {reason}"))
            .unwrap();

        ui.click("dock.bottom.tab.sample.panic").unwrap();
        let mark = ui.trace_mark().unwrap();
        ui.click("view.sample.panic.restart").unwrap();
        ui.expect_trace(mark, &[("workbench.quit", "finished")])
            .unwrap();
    }
}

#[gpui::test]
fn a_renderer_that_panics_leaves_the_window_working(cx: &mut TestAppContext) {
    use Fault::{Click, Event, Layout, Paint, Render};
    for fault in [Render, Layout, Paint, Click, Event] {
        let platform = Platform::builder()
            .module(retrowork_workbench::views::WorkbenchModule)
            .module(BadRenderer(fault))
            .build();
        let mut driver = Headless::launch(cx, platform);
        let mut ui = Ui::new(&mut driver);
        ui.click("dock.bottom.tab.test.bad").unwrap();
        if matches!(fault, Click | Event) {
            ui.click("view.test.bad.picture").unwrap();
        }
        let failure = "The module Bad Renderer (test.bad) failed: no picture";
        ui.expect_text("view.test.bad.failure", failure).unwrap();
        ui.click("dock.bottom.tab.output").unwrap();
        ui.expect_output_contains(failure).unwrap();
    }
}
