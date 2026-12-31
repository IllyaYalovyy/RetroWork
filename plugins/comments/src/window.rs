//! What only a window needs.

mod aim;
mod ask;
mod code;
mod comments;
mod documents;
pub mod pane;
mod review;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_assistant::{Assistant, MENU_ASSISTANT};
use retrowork_editor::{MENU_EDIT, MENU_GO};
use retrowork_host::work::Works;
use retrowork_platform::{
    ActivationContext, ActivationError, Choice, CommandContext, CommandDefinition, CommandError,
    CommandId, Dependency, MenuContext, MenuId, Module, ModuleManifest, NativeProvider, Shell,
    ViewContent, ViewEvent, ViewId, ViewLocation, ViewProvider,
    core::{MENU_TOOLS, MENU_VIEW},
    review::MENU_REVIEW,
};
use retrowork_projects::{ProjectWorkspace, VIEW_FILES, VIEW_TREE};
use semver::Version;
use serde_json::json;

use crate::Level;
pub use comments::{Comments, Unasked};
use pane::{PaneEvent, PaneModel, Reviewed, Scope};

/// Module id.
pub const MODULE_ID: &str = "retrowork.comments";
/// The view that lists comments.
pub const VIEW_COMMENTS: &str = "comments.list";
/// The dialog in which the user chooses what is reviewed, and for which topics.
pub const VIEW_REVIEW: &str = "comments.review-code";
/// Shows the comments. With `{"file": path}` it goes to the first open one of that
/// file.
pub const COMMAND_SHOW: &str = "comments.show";
/// Opens a text field for a comment on the selected lines or the caret's line.
pub const COMMAND_ADD: &str = "comments.add";
/// Goes to the next comment in the file.
pub const COMMAND_NEXT: &str = "comments.next";
/// Goes to the previous comment in the file.
pub const COMMAND_PREVIOUS: &str = "comments.previous";
/// Resolves the comment at the caret, or opens it again.
pub const COMMAND_RESOLVE: &str = "comments.resolve";
/// Has the assistant answer the comment at the caret.
pub const COMMAND_ASK: &str = "comments.ask";
/// Lets the user choose what the assistant reviews, the changes of the review in front
/// first.
pub const COMMAND_REVIEW: &str = "comments.review";
/// Lets the user choose code that the assistant reviews. With `{"tree": true}`
/// the highlighted row of a project tree is offered first.
pub const COMMAND_REVIEW_CODE: &str = "comments.review-code";
/// Lets the user choose with `{"level": step}` how far down the list of topics the
/// assistant comments by itself.
pub const COMMAND_UNASKED: &str = "comments.unasked";
/// Lists all comments, for those that the user has not looked at.
pub const COMMAND_SHOW_UNREAD: &str = "comments.show-unread";
/// Puts the listed comments on the clipboard.
pub const COMMAND_COPY: &str = "comments.copy";

/// The Comments module. It depends on Assistant, Editor and Projects.
#[derive(Default)]
pub struct CommentsModule {
    folder: Option<PathBuf>,
}

impl CommentsModule {
    /// Keeps the comments in `folder`. Without one they end with the session.
    pub fn with_folder(folder: Option<PathBuf>) -> Self {
        Self { folder }
    }
}

impl Module for CommentsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Comments", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_assistant::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        crate::works(works);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let assistant = cx.require_service::<Assistant>()?;
        let folder = self.folder.clone();
        let comments = Rc::new(Comments::new(workspace, assistant, folder, cx)?);
        cx.provide(Rc::clone(&comments))?;
        cx.observe_documents(comments.clone());
        cx.session_state(comments.clone())?;
        let view = ViewId::literal(VIEW_COMMENTS);
        let pane = Rc::new(Pane(Rc::clone(&comments)));
        cx.view(view.clone(), "Comments", ViewLocation::Right, 30, pane)?;
        cx.view_on_demand(&view)?;
        cx.view(
            ViewId::literal(VIEW_REVIEW),
            "Review",
            ViewLocation::Dialog,
            0,
            Rc::new(Choices(Rc::clone(&comments))),
        )?;
        contribute_commands(cx, &comments)?;
        contribute_unasked(cx, &comments)?;
        contribute_reviews(cx, &comments)
    }
}

fn contribute_commands(
    cx: &mut ActivationContext<'_>,
    comments: &Rc<Comments>,
) -> Result<(), ActivationError> {
    let handler = |run: fn(&Comments, &mut CommandContext<'_>) -> Result<(), CommandError>| {
        let comments = Rc::clone(comments);
        move |cx: &mut CommandContext<'_>| run(&comments, cx)
    };
    let show = CommandId::literal(COMMAND_SHOW);
    let marked = Rc::clone(comments);
    cx.command(show.clone(), "Comments", move |cx| {
        let click = (cx.args).and_then(|args| serde_json::from_value(args.clone()).ok());
        if let Some(click) = click {
            marked.go_to_mark(click, cx.shell);
        }
        if let Some(file) = cx.args.and_then(|args| args["file"].as_str()) {
            marked.open_first(Path::new(file), cx.shell)?;
        }
        cx.shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    })?;
    let mark = MenuContext::Gutter(documents::MARK.into());
    cx.context_menu_item(mark, "show-comment", "Show Comment", show.clone(), None, 0)?;
    cx.command_keywords(&show, &["notes", "remarks"])?;
    cx.key_binding("ctrl-alt-shift-c", show.clone(), None)?;
    let view = MenuId::literal(MENU_VIEW);
    cx.menu_item(view, "comments", "Comments", show, None, 101)?;
    let add = CommandId::literal(COMMAND_ADD);
    let can_add = Rc::clone(comments);
    cx.register_command(
        CommandDefinition::new(add.clone(), "Add Comment to Lines", handler(Comments::add))
            .available_when(move |shell, _, _| can_add.can_add(shell))
            .in_context_when_available(),
    )?;
    cx.command_keywords(&add, &["note", "remark", "annotate", "reply"])?;
    cx.key_binding("ctrl-alt-c", add.clone(), None)?;
    let edit = MenuId::literal(MENU_EDIT);
    cx.menu_item(
        edit,
        "add-comment",
        "Add Comment to Lines",
        add.clone(),
        None,
        400,
    )?;
    cx.context_menu_item(
        MenuContext::Editor,
        "add-comment",
        "Add Comment to Lines",
        add,
        None,
        60,
    )?;
    for (id, item, title, key, run) in [
        (
            COMMAND_NEXT,
            "next-comment",
            "Next Comment",
            "alt-f9",
            (|comments, cx| comments.step(true, cx.shell))
                as fn(&Comments, &mut CommandContext<'_>) -> _,
        ),
        (
            COMMAND_PREVIOUS,
            "previous-comment",
            "Previous Comment",
            "alt-shift-f9",
            |comments, cx| comments.step(false, cx.shell),
        ),
    ] {
        let id = CommandId::literal(id);
        let known = Rc::clone(comments);
        cx.register_command(
            CommandDefinition::new(id.clone(), title, handler(run))
                .available_when(move |shell, _, _| known.can_step(shell)),
        )?;
        cx.key_binding(key, id.clone(), None)?;
        cx.menu_item(MenuId::literal(MENU_GO), item, title, id, None, 400)?;
    }
    let resolve = CommandId::literal(COMMAND_RESOLVE);
    let current = Rc::clone(comments);
    cx.register_command(
        CommandDefinition::new(
            resolve.clone(),
            "Resolve Comment",
            handler(|comments, cx| comments.resolve_current(cx.shell)),
        )
        .available_when(move |shell, _, _| current.current(shell).map(|_| ())),
    )?;
    cx.command_keywords(&resolve, &["settle", "done", "reopen"])?;
    cx.key_binding("ctrl-alt-enter", resolve.clone(), None)?;
    let edit = MenuId::literal(MENU_EDIT);
    cx.menu_item(
        edit,
        "resolve-comment",
        "Resolve Comment",
        resolve,
        None,
        401,
    )?;
    let ask = CommandId::literal(COMMAND_ASK);
    let can_ask = Rc::clone(comments);
    cx.register_command(
        CommandDefinition::new(
            ask.clone(),
            "Ask Assistant about Comment",
            handler(|comments, cx| comments.ask_current(cx.shell)),
        )
        .available_when(move |shell, _, _| can_ask.can_ask(shell).map(|_| ())),
    )?;
    cx.command_keywords(&ask, &["claude", "ai", "answer", "question"])?;
    let edit = MenuId::literal(MENU_EDIT);
    cx.menu_item(
        edit,
        "ask-about-comment",
        "Ask Assistant about Comment",
        ask,
        None,
        402,
    )?;
    let copy = CommandId::literal(COMMAND_COPY);
    cx.command(
        copy.clone(),
        "Copy Listed Comments",
        handler(|comments, cx| comments.copy(cx.shell)),
    )?;
    cx.command_keywords(&copy, &["export", "markdown"])
}

/// The choice of what the assistant comments on by itself, and the way to what it did.
fn contribute_unasked(
    cx: &mut ActivationContext<'_>,
    comments: &Rc<Comments>,
) -> Result<(), ActivationError> {
    let choose = CommandId::literal(COMMAND_UNASKED);
    let (chosen, offered, known) = (
        Rc::clone(comments),
        Rc::clone(comments),
        Rc::clone(comments),
    );
    let title = "Let Assistant Comment by Itself";
    cx.register_command(
        CommandDefinition::new(choose.clone(), title, move |cx| {
            let level = cx.args.map(|args| args["level"].clone());
            let level = serde_json::from_value(level.unwrap_or_default())
                .map_err(|error| CommandError::InvalidArguments(error.to_string()))?;
            (chosen.set_level(level, cx.shell)).map_err(CommandError::failed)
        })
        .requires_arguments()
        .choices(move |_, _| levels(&offered))
        .described_by(move |_, _| {
            let label = known.level().label();
            format!("Unasked comments: {}", label.to_lowercase())
        }),
    )?;
    cx.command_keywords(
        &choose,
        &["claude", "ai", "automatic", "critical", "unasked", "warn"],
    )?;
    let view = ViewId::literal(VIEW_COMMENTS);
    cx.view_action(view.clone(), "sparkles", choose.clone(), None, 0)?;
    cx.view_action_in_words(&view, &choose)?;

    let unread = CommandId::literal(COMMAND_SHOW_UNREAD);
    let (shown, known) = (Rc::clone(comments), Rc::clone(comments));
    let title = "Show Unread Comments";
    cx.register_command(
        CommandDefinition::new(unread.clone(), title, move |cx| {
            shown.show(Scope::All);
            cx.shell.show_view(view.clone());
            Ok(())
        })
        .available_when(move |_, _, _| match known.unread() {
            0 => Err("You have looked at all comments".into()),
            _ => Ok(()),
        }),
    )?;
    let menu = MenuId::literal(MENU_ASSISTANT);
    cx.menu_item(menu, "unread-comments", title, unread, None, 10)
}

/// The steps of the list that the user can choose from.
fn levels(comments: &Comments) -> Vec<Choice> {
    let (now, nobody) = (comments.level(), comments.nobody());
    let choice = |level: Level| Choice {
        id: json!(level).as_str().unwrap_or_default().to_owned(),
        label: level.label().into(),
        args: json!({ "level": level }),
        selected: level == now,
        unavailable: nobody.filter(|_| level != Level::Off).map(str::to_owned),
    };
    Level::ALL.map(choice).into()
}

/// The commands that have the assistant review something.
fn contribute_reviews(
    cx: &mut ActivationContext<'_>,
    comments: &Rc<Comments>,
) -> Result<(), ActivationError> {
    let changes = CommandId::literal(COMMAND_REVIEW);
    let (known, asked) = (Rc::clone(comments), Rc::clone(comments));
    let title = "Have Assistant Review Changes…";
    cx.register_command(
        CommandDefinition::new(changes.clone(), title, move |cx| {
            asked.choose_changes(cx.shell)
        })
        .available_when(move |shell, _, _| known.can_review(shell))
        .hide_when_unavailable(),
    )?;
    cx.command_keywords(&changes, &["claude", "ai", "diff", "check"])?;
    let menu = MenuId::literal(MENU_REVIEW);
    cx.optional_menu_item(menu, "review-with-assistant", title, changes, 300)?;

    let code = CommandId::literal(COMMAND_REVIEW_CODE);
    let (known, asked) = (Rc::clone(comments), Rc::clone(comments));
    let in_tree = |args: Option<&serde_json::Value>| args.is_some_and(|args| args["tree"] == true);
    let title = "Have Assistant Review Code…";
    cx.register_command(
        CommandDefinition::new(code.clone(), title, move |cx| {
            asked.choose_code(in_tree(cx.args), cx.shell)
        })
        .available_when(move |shell, _, args| known.can_choose_code(in_tree(args), shell))
        .in_context_when_available(),
    )?;
    let words = &[
        "claude", "ai", "check", "audit", "file", "module", "folder", "project",
    ];
    cx.command_keywords(&code, words)?;
    let menu = MenuId::literal(MENU_TOOLS);
    cx.menu_item(menu, "review-code", title, code.clone(), None, 50)?;
    for view in [VIEW_TREE, VIEW_FILES] {
        let row = MenuContext::TreeNode(ViewId::literal(view));
        let args = Some(json!({ "tree": true }));
        cx.context_menu_item(row, "review-code", title, code.clone(), args, 400)?;
    }
    cx.context_menu_item(MenuContext::Editor, "review-code", title, code, None, 330)
}

/// Lets the user choose code for a review.
struct Choices(Rc<Comments>);

impl ViewProvider for Choices {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Chooser(self.0.choices())
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::FilterChanged(typed) => self.0.narrow_choices(typed),
            ViewEvent::RowActivate(index) => return self.0.choose(index, cx.shell),
            ViewEvent::FieldChanged(field, input) => self.0.choose_aim(&field, input),
            // Nothing was listed when Enter was pressed.
            ViewEvent::InputSubmitted(_) => return self.0.choose(0, cx.shell),
            _ => {}
        }
        Ok(())
    }
}

/// Shows the comments and carries out what the user asks for there.
struct Pane(Rc<Comments>);

impl NativeProvider for Pane {
    type Model = PaneModel;

    fn model(&self, shell: &Shell) -> PaneModel {
        self.0.pane(shell)
    }

    fn handle_native(
        &self,
        event: &PaneEvent,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let comments = &self.0;
        match event {
            PaneEvent::Show(scope) => comments.show(*scope),
            PaneEvent::ShowResolved(show) => comments.show_resolved(*show),
            PaneEvent::Add => return comments.add(cx),
            PaneEvent::Open(id) => comments.open(id, cx.shell),
            PaneEvent::Reply(id) => comments.write_in(id, None),
            PaneEvent::Rewrite(id, written) => comments.write_in(id, Some(*written)),
            PaneEvent::Typed(id, text) => comments.typed(id, text),
            PaneEvent::Submit(id, text) => return comments.submit(id, text, cx.shell),
            PaneEvent::SubmitAndAsk(id, text) => {
                comments.submit(id, text, cx.shell)?;
                comments.ask(id, cx.shell);
            }
            PaneEvent::Ask(id) => comments.ask(id, cx.shell),
            PaneEvent::StopAsking(id) => comments.stop_asking(id),
            PaneEvent::Review(Reviewed::Changes) => return comments.choose_changes(cx.shell),
            PaneEvent::Review(Reviewed::Code) => return comments.choose_code(false, cx.shell),
            PaneEvent::ReviewAgain => return comments.review_again(cx.shell),
            PaneEvent::StopReview => comments.stop_review(),
            PaneEvent::Leave(id) => comments.leave(id, cx.shell),
            PaneEvent::Discard(id) => comments.discard(id),
            PaneEvent::Resolve(id, resolved) => comments.resolve(id, *resolved),
            PaneEvent::Seen(id) => comments.seen(vec![id.clone()]),
            PaneEvent::Dismiss(id) => comments.dismiss(id),
            PaneEvent::Delete(id, written) => return comments.delete(id, *written, cx),
            PaneEvent::Attach(id) => return comments.attach(id, cx.shell),
            PaneEvent::Follow(link) => comments.follow_link(link, cx.shell),
        }
        Ok(())
    }
}
