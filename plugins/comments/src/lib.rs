//! Comments: a bundled module for remarks on lines of code that are kept
//! outside the code.
//!
//! A comment is about one or more lines of a file. The editor tints them, and
//! the **Comments** pane shows what was said: by the user, or by programs such
//! as an AI assistant. A comment can have replies and can be resolved.
//!
//! # Where comments are kept
//!
//! Comments are not part of the repository and are never committed. They are
//! in a folder of the application's own, with one folder for each repository
//! and one JSON file for each comment. All branches and worktrees of a
//! repository share them. Several windows and other programs can use the files
//! at the same time: changes show up at once, and a change made here is applied
//! to the file as it is then.
//!
//! # How comments find their lines
//!
//! While a file is open, its comments follow every edit, also undo and lines
//! that are cut and pasted. When it is saved, a comment remembers its lines, a
//! few lines around them and the blocks they are in. It is found again by
//! these after another program changed the file, for example with a pull or a
//! switch to another branch. A comment whose lines are not in the file stays
//! listed, with its code, and can be attached to other lines.
//!
//! # Questions
//!
//! If the user chose an assistant, it can be asked in a comment. Its answer
//! becomes a reply there. It can also look through the changes in a review, and
//! what it says becomes comments. It reads the project and changes nothing.
//!
//! The view model of the pane is native. The module of the comments view draws
//! it.

mod anchor;
mod ask;
mod comments;
mod documents;
mod follow;
pub mod pane;
mod review;
mod store;
mod thread;
mod worker;

use std::{path::PathBuf, rc::Rc};

use retrowork_assistant::Assistant;
use retrowork_editor::{MENU_EDIT, MENU_GO};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Dependency, MenuContext, MenuId, Module, ModuleManifest, NativeProvider, Shell, ViewId,
    ViewLocation, core::MENU_VIEW,
};
use retrowork_projects::ProjectWorkspace;
use semver::Version;

pub use comments::Comments;
use pane::{PaneEvent, PaneModel};
pub use thread::ThreadId;

/// Module id.
pub const MODULE_ID: &str = "retrowork.comments";
/// The view that lists comments.
pub const VIEW_COMMENTS: &str = "comments.list";
/// Shows the comments.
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
/// Has the assistant comment on the changes of the review in front.
pub const COMMAND_REVIEW: &str = "comments.review";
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

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let workspace = cx.require_service::<ProjectWorkspace>()?;
        let assistant = cx.require_service::<Assistant>()?;
        let folder = self.folder.clone();
        let comments = Rc::new(Comments::new(workspace, assistant, folder, cx.inbox()));
        cx.provide(Rc::clone(&comments))?;
        cx.manage(comments.clone());
        cx.observe_documents(comments.clone());
        cx.session_state(comments.clone())?;
        let view = ViewId::literal(VIEW_COMMENTS);
        let pane = Rc::new(Pane(Rc::clone(&comments)));
        cx.view(view.clone(), "Comments", ViewLocation::Right, 30, pane)?;
        cx.view_on_demand(&view)?;
        contribute_commands(cx, &comments)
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
        cx.shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    })?;
    let mark = MenuContext::Gutter(documents::MARK.into());
    cx.context_menu_item(mark, "show-comment", "Show Comment", show.clone(), None, 0)?;
    cx.command_keywords(&show, &["notes", "remarks"])?;
    cx.key_binding("ctrl-alt-shift-c", show.clone(), None)?;
    let view = MenuId::literal(MENU_VIEW);
    cx.menu_item(view, "comments", "Comments", show, None, 166)?;
    let add = CommandId::literal(COMMAND_ADD);
    let can_add = Rc::clone(comments);
    cx.register_command(
        CommandDefinition::new(add.clone(), "Add Comment to Lines", handler(Comments::add))
            .available_when(move |shell, _, _| can_add.can_add(shell)),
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
        60,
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
        cx.command(id.clone(), title, handler(run))?;
        cx.key_binding(key, id.clone(), None)?;
        cx.menu_item(MenuId::literal(MENU_GO), item, title, id, None, 60)?;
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
        61,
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
        62,
    )?;
    let review = CommandId::literal(COMMAND_REVIEW);
    let can_review = Rc::clone(comments);
    cx.register_command(
        CommandDefinition::new(
            review.clone(),
            "Have Assistant Review Changes",
            handler(|comments, cx| comments.review(cx.shell)),
        )
        .available_when(move |shell, _, _| can_review.can_review(shell))
        .hide_when_unavailable(),
    )?;
    cx.command_keywords(&review, &["claude", "ai", "diff", "check"])?;
    let view = MenuId::literal(MENU_VIEW);
    cx.menu_item(
        view,
        "review-with-assistant",
        "Have Assistant Review Changes",
        review,
        None,
        165,
    )?;
    let copy = CommandId::literal(COMMAND_COPY);
    cx.command(
        copy.clone(),
        "Copy Listed Comments",
        handler(|comments, cx| comments.copy(cx.shell)),
    )?;
    cx.command_keywords(&copy, &["export", "markdown"])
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
            PaneEvent::Open(id) => return comments.open(id, cx.shell),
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
            PaneEvent::Review => return comments.review(cx.shell),
            PaneEvent::StopReview => comments.stop_review(),
            PaneEvent::Leave(id) => comments.leave(id, cx.shell),
            PaneEvent::Discard(id) => comments.discard(id),
            PaneEvent::Resolve(id, resolved) => comments.resolve(id, *resolved),
            PaneEvent::Delete(id, written) => return comments.delete(id, *written, cx),
            PaneEvent::Attach(id) => return comments.attach(id, cx.shell),
            PaneEvent::Follow(link) => return comments.follow_link(link, cx.shell),
        }
        Ok(())
    }
}
