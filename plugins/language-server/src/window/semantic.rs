//! Full semantic tokens for the active Rust file.

use std::{
    cell::RefCell,
    ops::Range,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use lsp_types::{
    SemanticTokenModifier, SemanticTokenType, SemanticTokensClientCapabilities,
    SemanticTokensClientCapabilitiesRequests, SemanticTokensFullOptions, SemanticTokensLegend,
    SemanticTokensOptions, SemanticTokensParams, SemanticTokensResult,
    SemanticTokensServerCapabilities, ServerCapabilities, TokenFormat,
    request::{Request as _, SemanticTokensFullRequest},
};
use retrowork_platform::{
    ActivationContext, ActivationError, DocumentId, DocumentObserver, Setting, SettingDefinition,
    Shell,
    document_session::{DocumentSession, SemanticColor, SemanticHighlighting, SemanticKind},
};
use ropey::{LineType, Rope, RopeSlice};
use serde_json::{Value, json};

use crate::{
    LanguageServers, RequestError, RequestHandle,
    text::{Encoding, line_content},
    window::servers::{SemanticEpoch, file_session},
};

const METHOD: &str = SemanticTokensFullRequest::METHOD;
const DEBOUNCE: Duration = Duration::from_millis(180);
const MAX_BYTES: usize = 256 * 1024;
const MAX_TOKENS: usize = 16_384;

/// Registers the editor setting and schedules requests after document synchronization.
pub(crate) fn contribute(
    cx: &mut ActivationContext<'_>,
    servers: &Rc<LanguageServers>,
) -> Result<(), ActivationError> {
    let enabled = cx.setting(SettingDefinition::new(
        "editor.semantic-highlighting",
        true,
        "Use language server colors in the active Rust editor. Large files use syntax colors.",
    ))?;
    cx.observe_documents(Rc::new(Highlighting {
        enabled,
        servers: Rc::clone(servers),
        active: Rc::default(),
    }));
    Ok(())
}

pub(crate) fn capabilities() -> SemanticTokensClientCapabilities {
    SemanticTokensClientCapabilities {
        dynamic_registration: Some(false),
        requests: SemanticTokensClientCapabilitiesRequests {
            full: Some(SemanticTokensFullOptions::Bool(true)),
            range: None,
        },
        token_types: [
            "type",
            "class",
            "struct",
            "enum",
            "typeParameter",
            "interface",
            "trait",
            "function",
            "method",
            "macro",
            "variable",
            "parameter",
            "lifetime",
            "keyword",
            "operator",
        ]
        .map(SemanticTokenType::new)
        .to_vec(),
        token_modifiers: ["mutable", "unsafe"]
            .map(SemanticTokenModifier::new)
            .to_vec(),
        formats: vec![TokenFormat::RELATIVE],
        overlapping_token_support: Some(false),
        multiline_token_support: Some(false),
        augments_syntax_tokens: Some(true),
        server_cancel_support: Some(false),
    }
}

/// Accepts a full provider including one that also supports delta updates.
pub(crate) fn full_options(capabilities: &ServerCapabilities) -> Option<&SemanticTokensOptions> {
    let options = match capabilities.semantic_tokens_provider.as_ref()? {
        SemanticTokensServerCapabilities::SemanticTokensOptions(options) => options,
        SemanticTokensServerCapabilities::SemanticTokensRegistrationOptions(registration) => {
            &registration.semantic_tokens_options
        }
    };
    matches!(
        options.full,
        Some(SemanticTokensFullOptions::Bool(true) | SemanticTokensFullOptions::Delta { .. })
    )
    .then_some(options)
}

#[derive(PartialEq, Eq)]
struct Key {
    document: DocumentId,
    path: PathBuf,
    revision: u64,
    epoch: Epoch,
}

#[derive(PartialEq, Eq)]
enum Epoch {
    Ready(SemanticEpoch),
    Large,
}

enum Phase {
    Debounce(Instant),
    Waiting(RequestHandle),
    Done,
}

struct Active {
    key: Key,
    session: DocumentSession,
    phase: Phase,
}

/// Asks for the colours of the source in front, one request at a time. Each
/// document keeps its last colours until newer ones come.
struct Highlighting {
    enabled: Setting<bool>,
    servers: Rc<LanguageServers>,
    active: Rc<RefCell<Option<Active>>>,
}

impl Highlighting {
    fn target(&self, shell: &Shell) -> Option<(Key, DocumentSession)> {
        let document = shell.active_document().filter(|_| self.enabled.get())?;
        let session = file_session(document)?;
        let path = session.path();
        let (spec, _) = self.servers.spec_of(&session)?;
        if !spec.has_semantic_colors() {
            return None;
        }
        let epoch = if session.text().len() > MAX_BYTES {
            Epoch::Large
        } else {
            Epoch::Ready(self.servers.semantic_epoch(document.id).ok()?)
        };
        let key = Key {
            document: document.id,
            path,
            revision: session.revision(),
            epoch,
        };
        Some((key, session))
    }
}

/// Drops the colours of `active` when its document no longer shows that file,
/// and those of all documents when they are switched off.
fn forget_unwanted(active: &Active, enabled: bool, shell: &Shell) {
    let is_open = (shell.document(active.key.document))
        .and_then(file_session)
        .is_some_and(|session| session.path() == active.key.path);
    if !enabled || !is_open {
        (active.session).set_semantic_highlighting(active.key.revision, None);
    }
    if !enabled {
        for session in shell.documents().iter().filter_map(file_session) {
            session.set_semantic_highlighting(session.revision(), None);
        }
    }
}

impl DocumentObserver for Highlighting {
    fn documents_changed(&self, shell: &Shell) {
        let target = self.target(shell);
        let mut slot = self.active.borrow_mut();
        if slot.as_ref().map(|active| &active.key) != target.as_ref().map(|(key, _)| key) {
            if let Some(old) = slot.take() {
                if let Phase::Waiting(request) = &old.phase {
                    self.servers.cancel(request);
                }
                forget_unwanted(&old, self.enabled.get(), shell);
            }
            if let Some((key, session)) = target {
                let phase = if key.epoch == Epoch::Large {
                    session.set_semantic_highlighting(
                        key.revision,
                        Some(SemanticHighlighting::Reduced),
                    );
                    Phase::Done
                } else {
                    Phase::Debounce(Instant::now() + DEBOUNCE)
                };
                *slot = Some(Active {
                    key,
                    session,
                    phase,
                });
            }
        }
        let Some(active) = slot.as_mut() else { return };
        let (Phase::Debounce(deadline), Epoch::Ready(epoch)) = (&active.phase, &active.key.epoch)
        else {
            return;
        };
        let document = active.key.document;
        if Instant::now() < *deadline {
            self.servers.wake_observers_at(document, *deadline);
            return;
        }
        let Some((encoding, legend)) = self.servers.semantic_format(document, *epoch) else {
            return;
        };
        let reply = Rc::downgrade(&self.active);
        let request = self.servers.probe(
            shell,
            document,
            METHOD,
            |text_document| {
                json!(SemanticTokensParams {
                    text_document,
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                })
            },
            move |result, _| {
                let Some(reply) = reply.upgrade() else { return };
                let mut slot = reply.borrow_mut();
                // Cancel removes the reply from the connection before this slot is reused.
                let Some(active) = slot.as_mut() else { return };
                active.phase = match result {
                    Ok(value) => {
                        let styles = decode(value, &active.session.text(), encoding, &legend);
                        active
                            .session
                            .set_semantic_highlighting(active.key.revision, styles);
                        Phase::Done
                    }
                    // The server interrupted its analysis. Retry after synchronization settles.
                    Err(RequestError::Outdated | RequestError::Loading(_)) => {
                        Phase::Debounce(Instant::now() + DEBOUNCE)
                    }
                    Err(_) => Phase::Done,
                };
            },
        );
        active.phase = match request {
            Ok(handle) => Phase::Waiting(handle),
            Err(RequestError::Busy(_)) => {
                let retry = Instant::now() + DEBOUNCE;
                self.servers.wake_observers_at(document, retry);
                Phase::Debounce(retry)
            }
            Err(_) => Phase::Done,
        };
    }
}

/// Decodes relative positions against the text that was sent with the request.
fn decode(
    value: Value,
    text: &Rope,
    encoding: Encoding,
    legend: &SemanticTokensLegend,
) -> Option<SemanticHighlighting> {
    if value.get("data")?.as_array()?.len() > MAX_TOKENS * 5 {
        return Some(SemanticHighlighting::Reduced);
    }
    let SemanticTokensResult::Tokens(tokens) = serde_json::from_value(value).ok()? else {
        return None;
    };
    let mask = |name| {
        legend
            .token_modifiers
            .iter()
            .take(32)
            .position(|modifier| modifier.as_str() == name)
            .map_or(0, |bit| 1 << bit)
    };
    let (mutable, unsafe_) = (mask("mutable"), mask("unsafe"));
    let mut colors = Vec::new();
    let (mut line, mut start) = (0_u32, 0_u32);
    let mut previous_end = 0;
    // Where the last part of a placeholder in a format string ended.
    let mut placeholder = None;
    for token in tokens.data {
        line = line.checked_add(token.delta_line)?;
        if token.delta_line != 0 {
            start = 0;
        }
        start = start.checked_add(token.delta_start)?;
        let end = start.checked_add(token.length)?;
        let Some(name) = legend.token_types.get(token.token_type as usize) else {
            continue;
        };
        let inserted = match name.as_str() {
            "formatSpecifier" => true,
            "variable" | "parameter" | "constParameter" | "const" | "static" => {
                placeholder == Some((line, start))
            }
            _ => false,
        };
        placeholder = inserted.then_some((line, end));
        let known = if inserted {
            Some(SemanticKind::Format)
        } else {
            kind(
                name.as_str(),
                token.token_modifiers_bitset,
                mutable,
                unsafe_,
            )
        };
        let Some(kind) = known else {
            continue;
        };
        let Some(range) = byte_range(text, encoding, line as usize, start as usize..end as usize)
        else {
            continue;
        };
        if range.start >= previous_end && !range.is_empty() {
            previous_end = range.end;
            colors.push(SemanticColor { range, kind });
        }
    }
    Some(SemanticHighlighting::Colors(colors.into()))
}

fn kind(name: &str, bits: u32, mutable: u32, unsafe_: u32) -> Option<SemanticKind> {
    Some(match name {
        _ if bits & unsafe_ != 0 => SemanticKind::Unsafe,
        "type" | "class" | "struct" | "enum" | "typeParameter" | "builtinType" | "typeAlias" => {
            SemanticKind::Type
        }
        "interface" | "trait" => SemanticKind::Interface,
        "function" | "method" => SemanticKind::Function,
        "macro" => SemanticKind::Macro,
        "variable" | "parameter" | "selfKeyword" if bits & mutable != 0 => SemanticKind::Mutable,
        "lifetime" => SemanticKind::Label,
        _ => return None,
    })
}

/// Rejects positions outside a line or inside a surrogate pair.
fn byte_range(
    text: &Rope,
    encoding: Encoding,
    line: usize,
    columns: Range<usize>,
) -> Option<Range<usize>> {
    if line >= text.len_lines(LineType::LF_CR) {
        return None;
    }
    let base = text.line_to_byte_idx(line, LineType::LF_CR);
    let content = line_content(text, line);
    let to_byte = |column| match encoding {
        Encoding::Utf32 if column <= content.len_chars() => Some(content.char_to_byte_idx(column)),
        Encoding::Utf16 => utf16_byte(content, column),
        _ => None,
    };
    Some(base + to_byte(columns.start)?..base + to_byte(columns.end)?)
}

fn utf16_byte(content: RopeSlice<'_>, column: usize) -> Option<usize> {
    if column > content.len_utf16() {
        return None;
    }
    let byte = content.utf16_to_byte_idx(column);
    (content.byte_to_utf16_idx(byte) == column).then_some(byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_server_legend_and_modifier_bits_and_skips_invalid_columns() {
        let legend = SemanticTokensLegend {
            token_types: [
                "lifetime",
                "interface",
                "variable",
                "struct",
                "function",
                "macro",
            ]
            .map(SemanticTokenType::new)
            .to_vec(),
            token_modifiers: ["unsafe", "declaration", "mutable"]
                .map(SemanticTokenModifier::new)
                .to_vec(),
        };
        let text = Rope::from("😀 t a m T f M u\r\nX");
        let data = [
            0, 1, 1, 0, 0, // Starts in a surrogate pair.
            0, 2, 1, 0, 0, // Lifetime.
            0, 2, 1, 1, 0, // Trait.
            0, 2, 1, 2, 4, // Mutable variable.
            0, 2, 1, 3, 0, // Type.
            0, 2, 1, 4, 0, // Function.
            0, 2, 1, 5, 0, // Macro.
            0, 2, 1, 4, 1, // Unsafe call.
            1, 0, 1, 3, 0, // Resets the column after CRLF.
            0, 1, 1, 3, 0, // Past the end of this line.
            1, 0, 1, 3, 0, // Missing line.
        ];
        let Some(SemanticHighlighting::Colors(colors)) = decode(
            json!({ "data": &data[..] }),
            &text,
            Encoding::Utf16,
            &legend,
        ) else {
            panic!("expected colors");
        };
        assert_eq!(
            colors
                .iter()
                .map(|color| (color.range.start, color.kind))
                .collect::<Vec<_>>(),
            [
                (5, SemanticKind::Label),
                (7, SemanticKind::Interface),
                (9, SemanticKind::Mutable),
                (11, SemanticKind::Type),
                (13, SemanticKind::Function),
                (15, SemanticKind::Macro),
                (17, SemanticKind::Unsafe),
                (20, SemanticKind::Type),
            ]
        );
        assert_eq!(byte_range(&text, Encoding::Utf32, 0, 2..3), Some(5..6));
    }

    #[test]
    fn oversized_responses_use_syntax_and_malformed_responses_are_ignored() {
        let text = Rope::from("T");
        let legend = SemanticTokensLegend::default();
        assert!(matches!(
            decode(
                json!({ "data": vec![0; MAX_TOKENS * 5 + 5] }),
                &text,
                Encoding::Utf16,
                &legend
            ),
            Some(SemanticHighlighting::Reduced)
        ));
        for malformed in [Value::Null, json!({ "data": [0, 1] })] {
            assert!(decode(malformed, &text, Encoding::Utf16, &legend).is_none());
        }
    }
}
