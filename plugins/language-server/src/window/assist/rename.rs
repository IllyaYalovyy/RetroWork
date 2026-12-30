//! The question for the new name of a symbol.
//!
//! The dialog opens at once, so that what is typed goes into its field. Meanwhile the
//! server is asked what it would rename. It can know the name better than the word at the
//! caret does, or tell that nothing can be renamed there.

use std::rc::Rc;

use lsp_types::{
    PrepareRenameResponse, TextDocumentPositionParams,
    request::{PrepareRenameRequest, Request as _},
};
use retrowork_platform::{
    CommandContext, CommandError, CommandId, NamePart, NameRequest,
    document_session::DocumentSession,
};
use ropey::Rope;

use super::{Assist, Spot};
use crate::{
    COMMAND_RENAME, RequestError,
    text::{self, Encoding},
    window::{navigation::invalid, servers::Answered},
};

/// Asks for a new name for the symbol that is called `word`. The field starts with
/// `name`, which cannot be used if there is a `problem`.
pub(super) fn question(word: &str, name: String, problem: Option<String>) -> NameRequest {
    NameRequest {
        kind: "rename-symbol",
        title: format!("Rename {word}"),
        detail: "The code that refers to it changes, too.".into(),
        confirm: "Rename",
        name,
        selected: NamePart::All,
        problem,
        is_secret: false,
        cancel: None,
        command: CommandId::literal(COMMAND_RENAME),
        args: Default::default(),
    }
}

impl Assist {
    /// Asks for a new name for the symbol at `spot`.
    pub(super) fn ask_for_name(
        self: &Rc<Self>,
        spot: &Spot,
        session: &DocumentSession,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let text = session.text();
        let word = text::word_at(&text, spot.point);
        if word.is_empty() {
            return Err(CommandError::failed("Put the cursor in a name first"));
        }
        self.cancel_requests();
        cx.shell.ask_name(question(&word, word.clone(), None));
        let encoding = self.servers.encoding(spot.document);
        let position = text::position(&text, spot.point, encoding);
        let this = Rc::clone(self);
        let request = self.servers.request_with_loading(
            cx.shell,
            spot.document,
            PrepareRenameRequest::METHOD,
            |document| {
                let place = TextDocumentPositionParams::new(document, position);
                serde_json::to_value(place).expect("protocol parameters serialize")
            },
            move |result, cx| {
                this.pending.take();
                let name = match result {
                    Ok(answer) => renamed(answer, &text, encoding, &word),
                    Err(RequestError::Outdated) => return,
                    Err(reason @ RequestError::Server { .. }) => {
                        Err(format!("`{word}` cannot be renamed: {reason}"))
                    }
                    Err(error) => Err(error.to_string()),
                };
                cx.shell.change_name_request(match name {
                    Ok(name) => question(&name, name.clone(), None),
                    Err(problem) => question(&word, word.clone(), Some(problem)),
                });
            },
        );
        // Not every server can tell. The rename itself says what is wrong then.
        *self.pending.borrow_mut() = request.ok();
        Ok(())
    }
}

/// The name that the server would change in `text`, or why it changes none.
fn renamed(
    answer: Answered,
    text: &Rope,
    encoding: Encoding,
    word: &str,
) -> Result<String, String> {
    let found: Option<PrepareRenameResponse> =
        serde_json::from_value(answer.value).map_err(invalid)?;
    match found {
        Some(PrepareRenameResponse::RangeWithPlaceholder { placeholder, .. }) => Ok(placeholder),
        Some(PrepareRenameResponse::Range(range)) => {
            let start = encoding.offset(text, range.start);
            let range = start.zip(encoding.offset(text, range.end));
            Ok(match range.filter(|(start, end)| start < end) {
                Some((start, end)) => text.slice(start..end).to_string(),
                None => word.to_owned(),
            })
        }
        Some(PrepareRenameResponse::DefaultBehavior { .. }) => Ok(word.to_owned()),
        None => Err(match answer.loading {
            Some(server) => RequestError::Loading(server).to_string(),
            None => format!("`{word}` cannot be renamed"),
        }),
    }
}
