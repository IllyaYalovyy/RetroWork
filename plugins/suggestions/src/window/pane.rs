//! What the pane shows, and what its links do.

use std::rc::Rc;

use retrowork_assistant::Assistant;
use retrowork_comments::Comments;
use retrowork_platform::{
    CommandContext, CommandError, FocusTarget, MarkdownModel, Shell, TableColumn, TableModel,
    TableRow, TextLine, Tone, ViewContent, ViewEvent, ViewId, ViewProvider, counted, markdown_text,
};

use crate::{
    VIEW_SUGGESTIONS,
    known::Known,
    window::{
        code::Kind,
        needs::{self, Needs, Proposals},
        overlooked,
        remarks::{self, Open, Outcome, Remarks},
        reuse::{self, Function, Reuse},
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
const RULE: &str = "\n---\n";

const LACKS: &str = "\
This pane tells what the code at the caret still lacks: the fields of a value, the arms of a \
`match`, and the items of an `impl`. While you begin a function, it lists similar ones of the \
project.";
const ABOUT_MODELS: &str = "\
A model can also tell whether a function that you begin is there already, in the project or in \
Rust, and what you may have overlooked in one that you changed. It proposes fields and values for \
structs. For that it gets the signature of a new function with up to 20 similar ones, a function \
that you changed when you leave it while this pane is open, and a struct when you pause in it, \
with the code around it up to 12 KB. Before it calls a mistake critical, it may read other files \
of the project.";

/// Shows the suggestions and the remarks, and carries out what the user asks for
/// there.
pub(crate) struct Pane {
    pub(crate) needs: Rc<Needs>,
    pub(crate) reuse: Rc<Reuse>,
    pub(crate) remarks: Rc<Remarks>,
    pub(crate) assistant: Rc<Assistant>,
    pub(crate) comments: Rc<Comments>,
}

fn link(title: &str, action: &str) -> String {
    format!("[{title}]({LINK}{action})")
}

/// A name in the code, as Markdown.
fn code(name: &str) -> String {
    format!("`{}`", name.trim_matches('`'))
}

/// One line about what is listed for the code at the caret.
fn summary(shown: &needs::Shown, by: Option<&str>) -> String {
    let name = &shown.code.name;
    let is_definition = matches!(shown.code.kind, Kind::Definition { .. });
    let line = match &shown.is_known {
        _ if is_definition => format!("Fields for {name}"),
        _ if !shown.listed.is_empty() => format!("Missing in {name}"),
        Ok(true) => return format!("Nothing is missing in {name}"),
        Ok(false) => return format!("Looking for the fields of {name}…"),
        Err(problem) => return problem.clone(),
    };
    match (by, &shown.proposals) {
        (Some(by), Some(Proposals::Known)) => format!("{line}, by {by}"),
        (Some(by), Some(Proposals::Failed(_))) => format!("{line}, without {by}"),
        (Some(by), Some(Proposals::Expected)) => format!("{line}, asking {by}…"),
        _ => line,
    }
}

/// One line about the remarks, if there is something to say.
fn state_of(shown: &remarks::Shown) -> Option<String> {
    let by = shown.by.as_deref()?;
    match (&*shown.read, &shown.outcome) {
        ([], Some(Outcome::Remarks(name, count))) => Some(match count {
            0 => format!("No remarks on {name}, by {by}"),
            count => format!("{} on {name}, by {by}", counted(*count, "remark")),
        }),
        ([], Some(Outcome::Failed(..))) => Some(format!("No answer from {by}")),
        ([], None) => None,
        (names, _) => Some(format!("{by} reads {}…", names.join(" and "))),
    }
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
    if let Some(problem) = &shown.problem {
        text += &format!("\n{}\n", markdown_text(problem));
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
        "{RULE}\n{critical}{place}\n\n{}\n\n{comment} · {dismiss}\n",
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

    /// What to say about the model and what it says, as Markdown. `is_begun` tells
    /// whether there is something about a new function above it.
    fn about_model(
        &self,
        needs: Option<&needs::Shown>,
        is_begun: bool,
        remarks: &remarks::Shown,
    ) -> String {
        let is_listed = is_begun || needs.is_some_and(|needs| !needs.listed.is_empty());
        let proposals = needs.and_then(|needs| needs.proposals.as_ref());
        if remarks.by.is_none() {
            let offer = Assistant::offer();
            return match needs {
                None if !is_begun => format!("{LACKS}\n\n{ABOUT_MODELS}\n\n{offer}\n"),
                Some(needs) if !matches!(needs.code.kind, Kind::Definition { .. }) => String::new(),
                _ => format!("{RULE}\n{ABOUT_MODELS}\n\n{offer}\n"),
            };
        }
        let mut text = String::new();
        if let Some(Proposals::Failed(problem)) = proposals {
            text += &format!("\n{}\n", markdown_text(problem));
        }
        if let Some(Outcome::Failed(problem, _)) = &remarks.outcome {
            let again = link("Go on", GO_ON);
            text += &format!("\n{}\n\n{again}\n", markdown_text(problem));
        }
        if !is_listed && remarks.open.is_empty() {
            text += &self.explanation(remarks);
        }
        text.extend(remarks.open.iter().map(remark));
        text + &self.footer(proposals, remarks)
    }

    /// What the model does by itself.
    fn explanation(&self, remarks: &remarks::Shown) -> String {
        let name = self.assistant.name(overlooked::MODEL).unwrap_or_default();
        let critical = if remarks.comments {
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
            "{LACKS}\n\nWhen you leave a function that you changed, {name} reads it and tells \
             here what you may have overlooked. Most functions are right, and then it says \
             nothing.\n\n{critical}\n"
        )
    }

    /// What the user can ask for, and what the questions were worth so far.
    fn footer(&self, proposals: Option<&Proposals>, remarks: &remarks::Shown) -> String {
        let mut parts = Vec::new();
        if let Some(name) = &remarks.here {
            parts.push(link(&format!("Check {} now", code(name)), CHECK));
        }
        if matches!(proposals, Some(Proposals::Known | Proposals::Failed(_))) {
            parts.push(link("Propose others", ASK_AGAIN));
        }
        let asked = [self.needs.spent(), self.reuse.spent(), self.remarks.spent()];
        let questions = asked.iter().map(|(count, _)| count).sum::<usize>();
        if questions > 0 {
            let spent: f64 = asked.iter().map(|(_, spent)| spent).sum();
            let worth = (spent > 0.).then(|| format!(", worth ${spent:.3}"));
            let questions = counted(questions, "question");
            parts.push(format!("{questions} so far{}", worth.unwrap_or_default()));
        }
        if parts.is_empty() {
            return String::new();
        }
        format!("{RULE}\n{}\n", parts.join(" · "))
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
    fn content(&self, _: &Shell) -> ViewContent {
        let needs = self.needs.shown();
        let remarks = self.remarks.shown();
        let by = self.needs.signature();
        let begun = reuse(&self.reuse.shown(), by.as_deref().unwrap_or_default());
        let about = self.about_model(needs.as_ref(), !begun.is_empty(), &remarks);
        let about = begun + &about;
        let summary = needs.as_ref().map(|needs| summary(needs, by.as_deref()));
        let listed = needs.filter(|needs| !needs.listed.is_empty());
        let Some((needs, summary)) = listed.zip(summary.clone()) else {
            let line = state_of(&remarks).or(summary);
            return ViewContent::Markdown(MarkdownModel {
                header: line.map(|line| TextLine::new(line, Tone::Muted)),
                text: about.strip_prefix(RULE).unwrap_or(&about).into(),
                ..MarkdownModel::default()
            });
        };
        let chosen = needs.listed[needs.selected].text(&needs.code);
        let state = state_of(&remarks).map(|line| format!("\n{}\n", markdown_text(&line)));
        let text = MarkdownModel {
            text: (chosen + &state.unwrap_or_default() + &about).into(),
            ..MarkdownModel::default()
        };
        let rows = (needs.listed.iter())
            .map(|suggestion| TableRow {
                cells: vec![needs.code.title(&suggestion.part)],
                tone: Tone::Normal,
                kind: None,
            })
            .collect();
        let table = TableModel {
            columns: vec![TableColumn::new(&summary, None)],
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
