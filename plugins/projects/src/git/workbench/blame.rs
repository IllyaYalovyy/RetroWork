//! A pane that tells who last changed the line of the caret, and why.

use chrono::{DateTime, FixedOffset};
use retrowork_platform::{
    CommandDefinition, DesktopRequest, MarkdownModel, core::MENU_VIEW, markdown_text,
};

use super::*;
use crate::git::blame::{Authored, Origin, origin};

pub(super) const VIEW: &str = "git.blame";
const SHOW: &str = "git.show-blame";
const COPY: &str = "git.copy-commit-id";

/// How long the caret rests before the history of its line is read.
const REST: Duration = Duration::from_millis(120);
/// A line of a message this long was broken to fit its paragraph.
const WRAPPED: usize = 50;

/// A line of an editor.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    number: usize,
    /// The state of the worktrees that was read last. A commit changes it.
    worktrees: usize,
}

/// What the pane shows about a line.
struct Shown {
    line: Line,
    text: Rc<str>,
    /// Why there is no text.
    hint: String,
    /// The commit that the text is about.
    commit: Option<String>,
}

#[derive(Default)]
pub(super) struct Blame {
    asked: RefCell<Option<Line>>,
    shown: RefCell<Option<Shown>>,
    /// The newest question for the worker.
    question: Arc<Mutex<Option<(Line, ropey::Rope)>>>,
    worker: RefCell<Option<SyncSender<()>>>,
}

impl Git {
    pub(super) fn contribute_blame(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let view = ViewId::literal(VIEW);
        cx.view(
            view.clone(),
            "Blame",
            ViewLocation::Right,
            20,
            Rc::new(Pane(self.clone())),
        )?;
        cx.view_on_demand(&view)?;
        let show = CommandId::literal(SHOW);
        cx.command(show.clone(), "Git Blame", |cx| {
            cx.shell.show_view(ViewId::literal(VIEW));
            Ok(())
        })?;
        cx.command_keywords(&show, &["annotate", "author", "history", "who"])?;
        cx.menu_item(
            MenuId::literal(MENU_VIEW),
            "git-blame",
            "Git Blame",
            show.clone(),
            None,
            166,
        )?;
        cx.key_binding("ctrl-alt-h", show, None)?;
        let copy = CommandId::literal(COPY);
        let (blame, checked) = (self.clone(), self.clone());
        cx.register_command(
            CommandDefinition::new(copy.clone(), "Copy Commit Id", move |cx| {
                if let Some(id) = blame.blame.commit() {
                    cx.shell.ask_desktop(DesktopRequest::Copy(id));
                }
                Ok(())
            })
            .available_when(move |_, _, _| {
                (checked.blame.commit().map(drop)).ok_or_else(|| "Blame shows no commit".into())
            }),
        )?;
        cx.view_action(view, "copy", copy, None, 0)
    }

    /// Asks about the line of the caret while the pane is on screen.
    pub(super) fn follow_line(&self, cx: &mut CommandContext<'_>) {
        let worktrees = Arc::as_ptr(&self.repositories.borrow()).addr();
        let line = (cx.shell.is_view_shown(VIEW))
            .then(|| active_line(cx.shell, worktrees))
            .flatten();
        let mut asked = self.blame.asked.borrow_mut();
        if *asked == line {
            return;
        }
        asked.clone_from(&line);
        let Some((line, text)) = line.and_then(|line| {
            let session = cx.shell.document(line.document)?.provider.session()?;
            Some((line, session.text()))
        }) else {
            *self.blame.shown.borrow_mut() = None;
            return;
        };
        *self.blame.question.lock().expect("Git blame") = Some((line, text));
        if let Err(error) = self.blame.wake(&self.inbox) {
            cx.shell
                .set_status(format!("Git blame could not start: {error}"));
        }
    }
}

/// The line of the caret in the active editor.
fn active_line(shell: &Shell, worktrees: usize) -> Option<Line> {
    let document = shell.active_document()?;
    let session = document.provider.session()?;
    Some(Line {
        document: document.id,
        path: document.backing_file()?.to_owned(),
        revision: session.revision(),
        number: session.cursor().line,
        worktrees,
    })
}

impl Blame {
    fn commit(&self) -> Option<String> {
        self.shown.borrow().as_ref()?.commit.clone()
    }

    /// Lets the worker answer the newest question.
    fn wake(&self, inbox: &Inbox) -> std::io::Result<()> {
        let mut worker = self.worker.borrow_mut();
        if worker.is_none() {
            let (send, receive) = mpsc::sync_channel(1);
            let (question, inbox) = (self.question.clone(), inbox.clone());
            thread::Builder::new()
                .name("retrowork-git-blame".into())
                .spawn(move || answer(&question, &receive, &inbox))?;
            *worker = Some(send);
        }
        // A queued wake already covers the newest question.
        let _ = (worker.as_ref()).map(|worker| worker.try_send(()));
        Ok(())
    }
}

/// Answers the newest question after each wake, once the caret rests.
fn answer(question: &Mutex<Option<(Line, ropey::Rope)>>, wake: &Receiver<()>, inbox: &Inbox) {
    while wake.recv().is_ok() {
        while wake.recv_timeout(REST).is_ok() {}
        let Some((line, text)) = question.lock().expect("Git blame").take() else {
            continue;
        };
        let result = if text.len() > repository::MAX_TEXT_BYTES {
            Err("The file is larger than 1 MiB".to_owned())
        } else {
            origin(&line.path, &text.to_string(), line.number).map_err(|error| error.to_string())
        };
        let posted = inbox.post_blocking(Box::new(move |cx| {
            if let Some(git) = cx.services.get::<Git>()
                && git.blame.asked.borrow().as_ref() == Some(&line)
            {
                *git.blame.shown.borrow_mut() = Some(Shown::new(line, result));
            }
        }));
        if posted.is_err() {
            return;
        }
    }
}

impl Shown {
    fn new(line: Line, result: Result<Origin, String>) -> Self {
        let (text, hint, commit) = match result {
            Ok(Origin::Commit(commit)) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |now| now.as_secs() as i64);
                (describe(&commit, now), String::new(), Some(commit.id))
            }
            Ok(Origin::Uncommitted) => {
                (String::new(), "This line is not committed yet".into(), None)
            }
            Ok(Origin::Untracked) => (String::new(), "Git does not track this file".into(), None),
            Ok(Origin::OutsideGit) => (
                String::new(),
                "This file is not in a Git worktree".into(),
                None,
            ),
            Err(error) => (String::new(), error, None),
        };
        Self {
            line,
            text: text.into(),
            hint,
            commit,
        }
    }
}

/// The commit as formatted text: its summary, its author, when it was made,
/// its id and the rest of its message.
fn describe(commit: &Authored, now: i64) -> String {
    let mut text = format!(
        "**{}**\n\n{}, {}\n\n",
        markdown_text(&commit.summary),
        markdown_text(&commit.author),
        ago(now - commit.time.seconds)
    );
    let made = DateTime::from_timestamp(commit.time.seconds, 0)
        .zip(FixedOffset::east_opt(commit.time.offset))
        .map(|(time, zone)| time.with_timezone(&zone));
    if let Some(made) = made {
        text.push_str(&format!("{} · ", made.format("%-d %b %Y, %H:%M")));
    }
    let id = commit.id.get(..10).unwrap_or(&commit.id);
    text.push_str(&format!("`{id}`"));
    if !commit.body.is_empty() {
        text.push_str(&format!("\n\n{}", markdown_text(&unwrapped(&commit.body))));
    }
    text
}

/// How long ago something was, in the largest unit that says it well.
fn ago(seconds: i64) -> String {
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    let (count, unit) = match seconds {
        ..MINUTE => return "just now".into(),
        MINUTE..HOUR => (seconds / MINUTE, "minute"),
        HOUR..DAY => (seconds / HOUR, "hour"),
        _ => match seconds / DAY {
            days @ ..14 => (days, "day"),
            days @ 14..61 => (days / 7, "week"),
            days @ 61..730 => (days * 12 / 365, "month"),
            days => (days / 365, "year"),
        },
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// The message without the line breaks that only kept its lines short, so that
/// it fits a pane of any width.
fn unwrapped(message: &str) -> String {
    let mut text = String::with_capacity(message.len());
    let mut before = "";
    for line in message.lines() {
        let continues = before.chars().count() >= WRAPPED
            && line.starts_with(char::is_alphanumeric)
            && !line.split_whitespace().next().is_some_and(|word| {
                // A trailer such as `Reviewed-by:`, or the number of an item.
                word.ends_with(':') || word.starts_with(|first: char| first.is_ascii_digit())
            });
        if !text.is_empty() {
            text.push(if continues { ' ' } else { '\n' });
        }
        text.push_str(line);
        before = line;
    }
    text
}

/// The view of [`Git`]'s [`Blame`].
struct Pane(Rc<Git>);

impl ViewProvider for Pane {
    fn content(&self, shell: &Shell) -> ViewContent {
        let shown = self.0.blame.shown.borrow();
        let hint = |hint: &str| MarkdownModel {
            header: None,
            text: "".into(),
            empty_hint: hint.to_owned(),
        };
        // The last answer stays until the next one is there.
        ViewContent::Markdown(match (&*shown, active_line(shell, 0)) {
            (_, None) => hint("Open a file to see who changed its lines"),
            (Some(shown), Some(line)) if shown.line.document == line.document => MarkdownModel {
                header: Some(TextLine {
                    text: format!("Line {}", shown.line.number),
                    tone: Tone::Muted,
                }),
                text: shown.text.clone(),
                empty_hint: shown.hint.clone(),
            },
            _ => hint("Reading the history…"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_is_described_with_its_text_as_written() {
        let commit = Authored {
            id: "0123456789abcdef".into(),
            author: "Ada *L*".into(),
            time: gix::date::Time {
                seconds: 1_700_000_000,
                offset: 3_600,
            },
            summary: "Use <T>".into(),
            body: "A line that is long enough to be broken by the editor\nof messages. End.\n\nReviewed-by: Bob".into(),
        };
        assert_eq!(
            describe(&commit, 1_700_000_000 + 3 * 86_400),
            "**Use \\<T\\>**\n\nAda \\*L\\*, 3 days ago\n\n14 Nov 2023, 23:13 · `0123456789`\n\n\
             A line that is long enough to be broken by the editor of messages\\. End\\.\n\n\
             Reviewed\\-by\\: Bob"
        );
    }

    #[test]
    fn times_are_told_in_the_unit_that_fits() {
        const DAY: i64 = 86_400;
        let told = [-5, 59, 60, 7_300, DAY, 20 * DAY, 100 * DAY, 800 * DAY].map(ago);
        assert_eq!(
            told,
            [
                "just now",
                "just now",
                "1 minute ago",
                "2 hours ago",
                "1 day ago",
                "2 weeks ago",
                "3 months ago",
                "2 years ago",
            ]
        );
    }

    #[test]
    fn only_the_breaks_that_kept_lines_short_are_removed() {
        let long = "This line of a message was broken because of its length";
        let message = format!("{long}\ngoes on.\nShort.\n{long}\n- An item\n{long}\n2. Second");
        assert_eq!(
            unwrapped(&message),
            format!("{long} goes on.\nShort.\n{long}\n- An item\n{long}\n2. Second")
        );
    }
}
