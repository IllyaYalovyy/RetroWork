//! Replaces all code of one form with another, by a rule that the user types:
//! `open($path, true) ==>> open_new($path)`.

use ropey::Rope;
use serde_json::json;

use super::*;
use crate::window::servers::Answered;

/// The request for this, an extension of the protocol.
pub(crate) const METHOD: &str = "experimental/ssr";
/// Stands between the old form and the new one.
const TO: &str = "==>>";
const ABOUT: &[&str] = &[
    "Example: open($path, true) ==>> open_new($path)",
    "$path stands for any code. Other names mean what they mean at the caret.",
    "$text.push($letter) finds the method push of any type, \
     String::push($text, $letter) only that of String.",
];

/// The code that has the new form already.
#[derive(Clone, Default)]
pub(super) struct Done {
    edits: Vec<Operation>,
    /// Whether the old form is in the new one, as `load($x)` is in `load($x)?`.
    has_old: bool,
}

impl Done {
    /// Takes the edits out of `files` that would do the same once more.
    pub(super) fn leave_out(&self, files: &mut Vec<Operation>) {
        files.retain_mut(|file| {
            let Operation::Edit(file) = file else {
                return true;
            };
            let done: Vec<_> = (self.edits.iter())
                .filter_map(|done| match done {
                    Operation::Edit(done) if done.path == file.path => Some(&done.edits),
                    _ => None,
                })
                .flatten()
                .map(|edit| edit.range)
                .collect();
            let is_done = |range: Range| {
                done.iter().any(|done| {
                    let is_in = done.start <= range.start && range.end <= done.end;
                    *done == range || self.has_old && is_in
                })
            };
            file.edits.retain(|edit| !is_done(edit.range));
            !file.edits.is_empty()
        });
    }
}

/// The parameters of the request for `rule` at `spot`, whose document has `text`.
pub(super) fn params(
    rule: &str,
    document: &TextDocumentIdentifier,
    text: &Rope,
    spot: &Spot,
) -> Value {
    let position = |at| text::position_at(text, at, spot.encoding);
    let selected = spot.selection.iter().filter(|bytes| !bytes.is_empty());
    let selections: Vec<_> = selected
        .map(|bytes| Range::new(position(bytes.start), position(bytes.end)))
        .collect();
    json!({
        "query": rule,
        "parseOnly": false,
        "textDocument": document,
        "position": text::position(text, spot.point, spot.encoding),
        "selections": selections,
    })
}

impl Assist {
    /// Lets the user type a rule, or change this one.
    pub(super) fn ask_for_rule(&self, spot: Spot, rule: String, shell: &mut Shell) {
        self.presentation.set(self.presentation.get() + 1);
        let shown = Shown {
            summary: "Replace all code of one form: type the rule and press Enter".into(),
            notes: ABOUT,
            input: Some(Input {
                spot,
                text: rule,
                revision: self.presentation.get(),
            }),
            ..Shown::default()
        };
        self.withdraw();
        *self.shown.borrow_mut() = shown;
        let view = ViewId::literal(VIEW_ASSIST);
        shell.show_view(view.clone());
        shell.request_focus(FocusTarget::ViewInput(view));
        shell.set_status("Replace Structurally: enter the rule in the Refactoring view");
    }

    /// Asks the server for all code that `rule` replaces. The rule stays in its
    /// field until there is some, so that the user can correct it.
    pub(super) fn replace_with(
        self: &Rc<Self>,
        rule: &str,
        spot: Spot,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let rule = rule.trim();
        if !rule.contains(TO) {
            return Err(CommandError::failed(format!(
                "A rule has {TO} between the old code and the new code"
            )));
        }
        rule.clone_into(&mut self.rule.borrow_mut());
        self.ask(Action::Replace, spot, rule, cx)
    }

    /// Asks which code has the new form already, then for the code to replace.
    pub(super) fn find_replaced(
        self: &Rc<Self>,
        mut asked: Asked,
        rule: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), RequestError> {
        let (old, new) = rule.split_once(TO).unwrap_or((rule, rule));
        let (old, new) = (old.trim(), new.trim());
        old.clone_into(&mut asked.word);
        asked.done.has_old = new.contains(old);
        let first = asked.clone();
        let (this, rule) = (Rc::clone(self), rule.to_owned());
        let find_old = move |done: Result<Answered, RequestError>, cx: &mut CommandContext<'_>| {
            // The server may not search for the new form. The rule can be fine.
            let edits = done.ok().and_then(|done| answers::rename(done.value).ok()?);
            asked.done.edits = edits.unwrap_or_default();
            let (assist, asking, retry) = (Rc::clone(&this), asked.clone(), rule.clone());
            let reply = move |answer, cx: &mut CommandContext<'_>| {
                assist.rename_reply(asking, Some(&retry), answer, cx);
            };
            if let Err(error) = this.request(&asked, &rule, reply, cx) {
                report(cx.shell, Action::Replace, &error);
            }
        };
        self.request(&first, &format!("{new} {TO} {new}"), find_old, cx)
    }
}
