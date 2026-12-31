//! What the pane shows, and what its links do.

use std::{cell::Cell, rc::Rc};

use retrowork_assistant::{Assistant, STOPPED};
use retrowork_comments::Comments;
use retrowork_platform::{
    CommandContext, CommandError, FocusTarget, MarkdownModel, SessionState, Shell, TableColumn,
    TableModel, TableRow, Tone, ViewContent, ViewEvent, ViewId, ViewProvider, counted,
    markdown_text,
};
use serde_json::{Value, json};

use crate::{
    VIEW_SUGGESTIONS,
    known::Known,
    window::{
        code::Kind,
        edited,
        needs::{self, Needs, Proposals},
        overlooked,
        remarks::{self, Open, Outcome, Remarks},
        reuse::{self, Function, Progress, Reuse},
    },
};

/// What the links of the pane begin with. The others are those of a model, to
/// files and pages.
const LINK: &str = "suggestions:";
const ASK_AGAIN: &str = "ask-again";
const CHECK: &str = "check";
const GO_ON: &str = "go-on";
const CRITICAL: &str = "critical";
const WRITE_ANYWAY: &str = "write-anyway";
/// These have the number of a remark behind them.
const GO: &str = "go/";
const COMMENT: &str = "comment/";
const DISMISS: &str = "dismiss/";
/// This one has the number of a function of the project behind it.
const KNOWN: &str = "known/";

/// Sets off a part of the text from what is above it.
const RULE: &str = "---";

/// Why nothing is listed where the caret can lack nothing.
const NOWHERE: &str =
    "Nothing to suggest here: the caret is in no struct value, `match` or `impl` of a trait.";
/// Why nothing is listed without a file to look at.
const NO_FILE: &str = "Nothing to suggest here: no Rust file that you can edit is in front.";

const LACKS: &str = "\
This pane tells what the code at the caret still lacks: the fields of a value, the arms of a \
`match`, and the items of an `impl`. While you begin a function, it lists similar ones of the \
project.";
const MODELS_DO: &str = "\
A model can also tell whether a function that you begin is there already, in the project or in \
Rust, and what you may have overlooked in one that you changed. It proposes fields and values for \
structs.";
/// What goes to a model, which the user reads before they choose one.
const MODELS_GET: &str = "\
A model that you choose gets the signature of a new function with up to 20 similar ones, a \
function that you changed when you leave it while this pane is open, and a struct when you pause \
in it, with the code around it up to 12 KB. Before it calls a mistake critical, it may read other \
files of the project.";

/// Shows the suggestions and the remarks, and carries out what the user asks for
/// there.
pub(crate) struct Pane {
    pub(crate) needs: Rc<Needs>,
    pub(crate) reuse: Rc<Reuse>,
    pub(crate) remarks: Rc<Remarks>,
    pub(crate) assistant: Rc<Assistant>,
    pub(crate) comments: Rc<Comments>,
    /// Whether it had something to suggest, now or before a restart. It says no
    /// more what it is for then.
    pub(crate) has_suggested: Cell<bool>,
}

/// The name of [`Pane::has_suggested`] in the saved session.
const HAS_SUGGESTED: &str = "has_suggested";

impl SessionState for Pane {
    fn save(&self) -> Value {
        json!({ HAS_SUGGESTED: self.has_suggested.get() })
    }

    fn restore(&self, saved: &Value, _reopen: bool, _: &mut CommandContext<'_>) {
        if saved[HAS_SUGGESTED] == Value::Bool(true) {
            self.has_suggested.set(true);
        }
    }
}

fn link(title: &str, action: &str) -> String {
    format!("[{title}]({LINK}{action})")
}

/// A name in the code, as Markdown.
fn code(name: &str) -> String {
    format!("`{}`", name.trim_matches('`'))
}

/// What the model that proposes for structs, `by`, did about the code at the
/// caret. `None` if that says nothing about what the pane shows.
fn proposed(shown: &needs::Shown, by: &str) -> Option<String> {
    let name = code(&shown.code.name);
    let is_listed = !shown.listed.is_empty();
    let (what, is_definition) = match shown.code.kind {
        Kind::Definition { .. } => ("field", true),
        _ => ("value", false),
    };
    if !is_listed && !is_definition {
        return None;
    }
    Some(match shown.proposals.as_ref()? {
        Proposals::Expected => format!("{by} is looking for {what}s for {name}…"),
        Proposals::Known(true) if is_listed => format!("{by} proposed {what}s for {name}."),
        Proposals::Known(true) => {
            format!("Nothing to suggest here: {name} has every field that {by} proposed.")
        }
        Proposals::Known(false) => format!("{by} found no {what} to add to {name}."),
        Proposals::Failed(problem) => format!(
            "{by} could not propose {what}s for {name}.\n\n{}",
            markdown_text(problem)
        ),
    })
}

/// Why nothing is listed for the code at the caret, unless a model says that.
fn unlisted(shown: &needs::Shown) -> String {
    let name = code(&shown.code.name);
    match &shown.is_known {
        _ if matches!(shown.code.kind, Kind::Definition { .. }) => {
            format!("Nothing to suggest here: no code uses a field that {name} lacks.")
        }
        // The server names no arm for some patterns, such as numbers.
        Ok(true) if matches!(shown.code.kind, Kind::Match { .. }) => {
            format!("Nothing to suggest here: rust-analyzer names no arm that {name} lacks.")
        }
        Ok(true) => format!("Nothing is missing in {name}."),
        Ok(false) => {
            let parts = match shown.code.kind {
                Kind::Match { .. } => "arms",
                Kind::Impl { .. } => "items",
                _ => "fields",
            };
            format!("Looking for the missing {parts} of {name}…")
        }
        Err(problem) => markdown_text(problem),
    }
}

/// What the model that reads functions is doing or did last, if anything.
fn read(shown: &remarks::Shown) -> Option<String> {
    let by = shown.by.as_deref()?;
    if !shown.read.is_empty() {
        let names: Vec<_> = shown.read.iter().map(|name| code(name)).collect();
        return Some(format!("{by} is reading {}…", names.join(" and ")));
    }
    Some(match shown.outcome.as_ref()? {
        Outcome::Remarks(name, 0) => format!(
            "{by} read {} and found nothing that you overlooked.",
            code(name)
        ),
        Outcome::Remarks(name, count) => format!(
            "{by} read {} and found {} that you may have overlooked.",
            code(name),
            counted(*count, "thing")
        ),
        Outcome::Commented(name) => format!(
            "{by} read {} and commented on a critical mistake in it.",
            code(name)
        ),
        Outcome::Failed(name, problem, _) => format!(
            "{by} gave no answer about {}.\n\n{}\n\n{}",
            code(name),
            markdown_text(problem),
            link("Go on", GO_ON)
        ),
        Outcome::Unchecked(name, _) => format!(
            "{by} did not finish checking a remark on {} that it called critical, so that \
             remark may be wrong.\n\n{STOPPED}\n\n{}",
            code(name),
            link("Go on", GO_ON)
        ),
    })
}

/// What there is to say about the new function at the caret, in a sentence.
/// The model `by` was asked about it. Without a model, only a reason why nothing
/// is listed is worth a sentence, and only if the caret `is_alone` with the
/// function: in no code that lacks something.
fn begun(shown: &reuse::Shown, by: Option<&str>, is_alone: bool) -> Option<String> {
    let (name, progress) = shown.new.as_ref()?;
    let name = code(name);
    let nothing = "Nothing to suggest here:";
    match progress {
        Progress::Searching => is_alone.then(|| format!("Looking for functions like {name}…")),
        Progress::Alike | Progress::Same => None,
        Progress::AlikeCalled => {
            is_alone.then(|| format!("{nothing} {name} calls what is like it already."))
        }
        Progress::Unlike => {
            is_alone.then(|| format!("{nothing} no function of the project is much like {name}."))
        }
        Progress::Asked => Some(format!(
            "{} is looking for a function that does what {name} does…",
            by?
        )),
        Progress::NoneSame => Some(format!(
            "{} looked for a function that does what {name} does and found none.",
            by?
        )),
        Progress::SameCalled => Some(format!(
            "{} found a function that does what {name} does, and {name} calls it.",
            by?
        )),
        Progress::PutAway => Some(format!("You put away what {} found for {name}.", by?)),
        Progress::Failed(problem) => Some(format!(
            "{} gave no answer about whether {name} is there already.\n\n{}",
            by?,
            markdown_text(problem)
        )),
    }
}

/// The blocks of a Markdown text, one below the other.
fn joined(blocks: impl IntoIterator<Item = String>) -> String {
    let blocks: Vec<_> = (blocks.into_iter())
        .map(|block| block.trim().to_owned())
        .filter(|block| !block.is_empty())
        .collect();
    blocks.join("\n\n") + "\n"
}

/// The function with this `number` among those of the project that are shown,
/// as Markdown.
fn known(function: &Known, number: usize) -> String {
    let Known { path, row, head } = function;
    let title = code(&format!("{}{}", head.name, head.signature));
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    let place = link(&title, &format!("{KNOWN}{number}"));
    format!("{place} in {}:{}\n", markdown_text(&file), row + 1)
}

/// What there is already of a function that the user begins, as Markdown. The
/// model `by` told what does the same.
fn reuse(shown: &reuse::Shown, by: &str) -> String {
    let mut text = String::new();
    let mut number = 0;
    let mut heading = "";
    for same in &shown.same {
        let (owner, function) = match &same.function {
            Function::Project(function) => {
                number += 1;
                ("The project", known(function, number - 1))
            }
            Function::Rust(path) => {
                let page = format!("https://doc.rust-lang.org/std/?search={path}");
                ("Rust", format!("[{}]({page})\n", code(path)))
            }
        };
        if heading != owner {
            text += &format!("\n**{owner} has this already**, says {by}\n");
            heading = owner;
        }
        text += &format!("\n{function}\n{}\n", markdown_text(same.how.trim()));
    }
    if !shown.same.is_empty() {
        text += &format!("\n{}\n", link("Write it anyway", WRITE_ANYWAY));
    }
    if !shown.alike.is_empty() {
        text += "\n**Similar in the project**\n";
    }
    for (number, function) in shown.alike.iter().enumerate() {
        text += &format!("\n{}", known(function, number));
        if !function.head.docs.is_empty() {
            text += &format!("\n{}\n", markdown_text(&function.head.docs));
        }
    }
    text
}

/// A remark with what can be done about it, as Markdown.
fn remark(open: &Open) -> String {
    let (name, file, line) = open.place();
    let number = open.number;
    let critical = if open.remark.critical {
        "**Critical** · "
    } else {
        ""
    };
    let place = link(
        &format!("{} in {}:{line}", code(name), markdown_text(&file)),
        &format!("{GO}{number}"),
    );
    let comment = link("Make it a comment", &format!("{COMMENT}{number}"));
    let dismiss = link("Dismiss", &format!("{DISMISS}{number}"));
    format!(
        "{RULE}\n\n{critical}{place}\n\n{}\n\n{comment} · {dismiss}",
        open.remark.text.trim()
    )
}

impl Pane {
    /// Puts the selected suggestion into the text, or shows the pane if it is
    /// hidden.
    pub(crate) fn insert_selected(&self, shell: &mut Shell) -> Result<(), CommandError> {
        if !shell.is_view_shown(VIEW_SUGGESTIONS) {
            shell.show_view(ViewId::literal(VIEW_SUGGESTIONS));
            return Ok(());
        }
        (self.needs.insert_selected(shell)).map_err(CommandError::failed)
    }

    /// Why nothing can be put into the text.
    pub(crate) fn can_insert(&self, shell: &Shell) -> Result<(), String> {
        if shell.is_view_shown(VIEW_SUGGESTIONS) && self.needs.is_empty() {
            Err("There is nothing to insert".into())
        } else {
            Ok(())
        }
    }

    /// What the pane is for, and whom the user can ask to help, as Markdown.
    /// `offers` tells whether the code at the caret is something that a model
    /// helps with.
    fn about(&self, remarks: &remarks::Shown, offers: bool) -> String {
        let is_new = !self.has_suggested.get();
        let mut blocks = Vec::new();
        if is_new {
            blocks.push(LACKS.to_owned());
        }
        if remarks.by.is_none() {
            if offers {
                if is_new {
                    blocks.push(MODELS_DO.to_owned());
                }
                blocks.extend([MODELS_GET.to_owned(), Assistant::offer()]);
            }
        } else if is_new {
            blocks.push(self.explanation(remarks.comments));
        }
        if blocks.is_empty() {
            return String::new();
        }
        blocks.insert(0, RULE.to_owned());
        joined(blocks)
    }

    /// What the model does by itself. `comments` tells whether it comments on
    /// critical mistakes.
    fn explanation(&self, comments: bool) -> String {
        let name = self.assistant.name(overlooked::MODEL).unwrap_or_default();
        let critical = if comments {
            let stop = link("Stop that", CRITICAL);
            format!(
                "It comments on the line when it finds an extremely critical mistake, also while \
                 this pane is closed. {stop}"
            )
        } else {
            let start = link("Turn that on", CRITICAL);
            format!(
                "It can also comment on the line when it finds an extremely critical mistake, \
                 even while this pane is closed. {start}"
            )
        };
        format!(
            "When you leave a function that you changed, {name} reads it and tells here what you \
             may have overlooked. Most functions are right, and then it says so.\n\n{critical}"
        )
    }

    /// What the user can ask for.
    fn actions(needs: Option<&needs::Shown>, remarks: &remarks::Shown) -> String {
        if remarks.by.is_none() {
            return String::new();
        }
        let mut links = Vec::new();
        if let Some(name) = &remarks.here {
            links.push(link(&format!("Check {} now", code(name)), CHECK));
        }
        let proposals = needs.and_then(|needs| needs.proposals.as_ref());
        if matches!(proposals, Some(Proposals::Known(_) | Proposals::Failed(_))) {
            links.push(link("Propose others", ASK_AGAIN));
        }
        if links.is_empty() {
            return String::new();
        }
        format!("{RULE}\n\n{}", links.join(" · "))
    }

    /// Does what a link of the pane stands for.
    fn follow(&self, link: &str, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if let Some(chosen) = self.assistant.follow(link, cx.shell) {
            return chosen.map_err(CommandError::failed);
        }
        let Some(action) = link.strip_prefix(LINK) else {
            self.comments.follow_link(link, cx.shell);
            return Ok(());
        };
        let number = |prefix| action.strip_prefix(prefix)?.parse::<u64>().ok();
        let done = if let Some(number) = number(KNOWN) {
            self.reuse.go_to(number as usize, cx.shell);
            Ok(())
        } else if let Some(number) = number(GO) {
            self.remarks.go_to(number, cx.shell);
            Ok(())
        } else if let Some(number) = number(COMMENT) {
            self.remarks.keep(number, cx.shell)
        } else if let Some(number) = number(DISMISS) {
            self.remarks.dismiss(number);
            Ok(())
        } else {
            match action {
                CRITICAL => self.remarks.switch_critical(cx.shell),
                CHECK => self.remarks.check_here(cx.shell),
                WRITE_ANYWAY => {
                    self.reuse.dismiss();
                    Ok(())
                }
                ASK_AGAIN => {
                    self.needs.ask_again();
                    Ok(())
                }
                GO_ON => {
                    self.remarks.go_on();
                    Ok(())
                }
                _ => Ok(()),
            }
        };
        done.map_err(CommandError::failed)
    }
}

impl ViewProvider for Pane {
    fn content(&self, shell: &Shell) -> ViewContent {
        let needs = self.needs.shown();
        let remarks = self.remarks.shown();
        let by = self.needs.signature();
        let reuse_by = self.assistant.signature(reuse::MODEL);
        let reused = self.reuse.shown();
        let is_begun = !reused.same.is_empty() || !reused.alike.is_empty();
        let is_listed = needs.as_ref().is_some_and(|needs| !needs.listed.is_empty());
        if is_listed || is_begun || !remarks.open.is_empty() {
            self.has_suggested.set(true);
        }
        let read = read(&remarks);
        let proposed =
            (needs.as_ref().zip(by.as_deref())).and_then(|(needs, by)| proposed(needs, by));
        let begun = begun(&reused, reuse_by.as_deref(), needs.is_none());
        // With nothing listed and nothing done, the first line says why.
        let why = match &needs {
            Some(needs) => (!is_listed && proposed.is_none()).then(|| unlisted(needs)),
            None => {
                let is_silent =
                    read.is_none() && begun.is_none() && !is_begun && remarks.open.is_empty();
                let why = if edited(shell).is_some() {
                    NOWHERE
                } else {
                    NO_FILE
                };
                is_silent.then(|| why.to_owned())
            }
        };
        // Where nothing is listed for the caret, there is room to offer a model.
        let offers = !is_listed
            || (needs.as_ref())
                .is_some_and(|needs| matches!(needs.code.kind, Kind::Definition { .. }));
        let rest = [
            reuse(&reused, reuse_by.as_deref().unwrap_or_default()),
            (remarks.open.iter().map(remark).collect::<Vec<_>>()).join("\n\n"),
            Self::actions(needs.as_ref(), &remarks),
            self.about(&remarks, offers),
        ];
        let happened = [read, proposed, begun, why].into_iter().flatten();
        let Some(needs) = needs.filter(|_| is_listed) else {
            return ViewContent::Markdown(MarkdownModel {
                text: joined(happened.chain(rest)).into(),
                ..MarkdownModel::default()
            });
        };
        let chosen = needs.listed[needs.selected].text(&needs.code);
        let text = MarkdownModel {
            text: joined([chosen].into_iter().chain(happened).chain(rest)).into(),
            ..MarkdownModel::default()
        };
        let rows = (needs.listed.iter())
            .map(|suggestion| TableRow {
                cells: vec![needs.code.title(&suggestion.part)],
                tone: Tone::Normal,
                kind: None,
            })
            .collect();
        let title = match needs.code.kind {
            Kind::Definition { .. } => "Fields for",
            _ => "Missing in",
        };
        let table = TableModel {
            columns: vec![TableColumn::new(
                &format!("{title} {}", needs.code.name),
                None,
            )],
            rows: Rc::new(rows),
            selected: Some(needs.selected),
            filter: None,
            summary: String::new(),
        };
        ViewContent::TableText(table, text)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        match event {
            ViewEvent::RowSelect(row) => self.needs.select(row),
            ViewEvent::RowActivate(row) => {
                (self.needs.insert(row, cx.shell)).map_err(CommandError::failed)?;
                cx.shell.request_focus(FocusTarget::DocumentEditor);
            }
            ViewEvent::OpenLink(link) => return self.follow(&link, cx),
            _ => {}
        }
        Ok(())
    }
}
