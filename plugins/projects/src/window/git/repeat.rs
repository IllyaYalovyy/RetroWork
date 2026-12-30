//! Does to other code what the user changed in one place.

use std::{path::PathBuf, rc::Rc, sync::Arc};

use retrowork_platform::{EditorText, MenuContext};
use serde_json::json;

use super::*;
use crate::git::rule::{Before, FindRule, NO_CHANGE};

const COMMAND: &str = "git.repeat-change";
const TITLE: &str = "Repeat Change Elsewhere…";
/// Shows a rule, and replaces code by it when the user agrees. The module for
/// language servers has it.
const REPLACE: &str = "language-server.replace";

/// A line of an editor, to make a rule from its change.
struct Example {
    path: PathBuf,
    text: EditorText,
    /// Counted from zero.
    line: usize,
    /// What a review compares the text with. Otherwise it is the staged text.
    base: Option<Arc<str>>,
}

impl Example {
    /// The place of the caret, if a module knows the language.
    fn at_caret(git: &Git, shell: &Shell) -> Option<Self> {
        let document = shell.active_document()?;
        let path = document.backing_file()?;
        let session = document.provider.session()?;
        git.workspace.language(path)?;
        let review = git.front_review(shell);
        Some(Self {
            base: review.and_then(|review| review.base_of(path)),
            line: session.cursor().line.checked_sub(1)?,
            text: session.text().into(),
            path: path.to_owned(),
        })
    }

    /// Asks for the rule that does elsewhere what was changed in the line.
    fn question(self, git: &Git) -> Result<FindRule, String> {
        let lines = git.lines.borrow();
        let before = match (self.base, lines.baseline()) {
            (Some(base), _) => Before::Text(base),
            (None, Some(Ok(Some(baseline)))) => Before::Staged(Arc::clone(baseline)),
            (None, Some(Ok(None))) => return Err(NO_CHANGE.into()),
            (None, Some(Err(problem))) => return Err(problem.clone()),
            (None, None) => return Err("Git is still reading this file".into()),
        };
        Ok(FindRule {
            file: self.path.into(),
            text: self.text,
            before,
            line: self.line,
        })
    }
}

impl Git {
    pub(super) fn contribute_repeat(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<(), ActivationError> {
        let id = CommandId::literal(COMMAND);
        let (git, asked, marked) = (Rc::clone(self), Rc::clone(self), Rc::clone(self));
        let command = CommandDefinition::new(id.clone(), TITLE, move |cx| git.repeat_change(cx))
            .available_when(move |shell, _, _| {
                (Example::at_caret(&asked, shell).map(drop))
                    .ok_or_else(|| "No module can repeat changes in this file".into())
            })
            .in_context_when(move |shell, _, _| marked.may_be_at_change(shell));
        cx.register_command(command.hide_when_unavailable())?;
        cx.command_keywords(&id, &["refactor", "rule", "pattern", "replace"])?;
        cx.context_menu_item(MenuContext::Editor, "repeat-change", TITLE, id, None, 310)
    }

    /// Whether the caret may be in a changed line. The marks beside the text tell,
    /// once they are there for all of it.
    fn may_be_at_change(&self, shell: &Shell) -> bool {
        let example = Example::at_caret(self, shell);
        let document = shell.active_document();
        let session = document.and_then(|document| document.provider.session());
        let (Some(example), Some(document), Some(session)) = (example, document, session) else {
            return false;
        };
        let marks = session.gutter_marks();
        let kinds = [Kind::Added, Kind::Modified].map(review::mark_kind);
        example.base.is_some()
            || !(self.lines.borrow()).are_of(document.id, session.revision())
            || marks.len() >= MAX_GUTTER_MARKS
            || (marks.iter()).any(|placed| {
                placed.mark.line == example.line + 1 && kinds.contains(&placed.mark.kind)
            })
    }

    /// Makes a rule from the change at the caret and lets the user see it.
    fn repeat_change(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let example = Example::at_caret(self, cx.shell);
        let example = example.ok_or_else(|| CommandError::failed(NO_CHANGE))?;
        let document = cx.shell.active_document().map(|document| document.id);
        let show = move |rule: Result<String, String>, cx: &mut CommandContext<'_>| {
            if cx.shell.active_document().map(|document| document.id) != document {
                return;
            }
            match rule {
                Ok(rule) => {
                    let args = json!({ "rule": rule });
                    (cx.shell).run_command(CommandId::literal(REPLACE), Some(args));
                }
                Err(problem) => {
                    (cx.shell).set_status(format!("Repeat Change Elsewhere: {problem}"));
                }
            }
        };
        match example.question(self) {
            Ok(question) => self.own.ask(question, show).detach(),
            Err(problem) => show(Err(problem), cx),
        }
        Ok(())
    }
}
