//! Decodes document symbols for Navigation and Outline.

use std::path::{Path, PathBuf};

use lsp_types::{
    DocumentSymbol, DocumentSymbolParams, DocumentSymbolResponse, Position, Range, SymbolKind,
    TextDocumentIdentifier,
    request::{DocumentSymbolRequest, Request as _},
};
use serde_json::{Value, json};

use crate::{MAX_RESULTS, servers::path_of};

pub(crate) const METHOD: &str = DocumentSymbolRequest::METHOD;

pub(crate) fn params(text_document: TextDocumentIdentifier) -> Value {
    json!(DocumentSymbolParams {
        text_document,
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    })
}

/// A symbol in server order, with its nesting depth and protocol coordinates.
pub(crate) struct Symbol {
    pub(crate) name: String,
    pub(crate) kind: SymbolKind,
    pub(crate) path: PathBuf,
    pub(crate) depth: usize,
    pub(crate) range: Range,
    pub(crate) selection: Position,
}

/// Returns at most the shared result limit. Legacy flat responses have no
/// reliable hierarchy, so their entries stay at the root.
pub(crate) fn decode(value: Value, origin: &Path) -> serde_json::Result<Vec<Symbol>> {
    Ok(
        match serde_json::from_value::<Option<DocumentSymbolResponse>>(value)? {
            None => Vec::new(),
            Some(DocumentSymbolResponse::Flat(symbols)) => symbols
                .into_iter()
                .filter_map(|symbol| {
                    let location = symbol.location;
                    Some(Symbol {
                        name: symbol.name,
                        kind: symbol.kind,
                        path: path_of(&location.uri)?,
                        depth: 0,
                        range: location.range,
                        selection: location.range.start,
                    })
                })
                .take(MAX_RESULTS)
                .collect(),
            Some(DocumentSymbolResponse::Nested(symbols)) => {
                let mut result = Vec::new();
                flatten(symbols, 0, origin, &mut result);
                result
            }
        },
    )
}

fn flatten(symbols: Vec<DocumentSymbol>, depth: usize, path: &Path, result: &mut Vec<Symbol>) {
    for symbol in symbols {
        if result.len() == MAX_RESULTS {
            break;
        }
        result.push(Symbol {
            name: symbol.name,
            kind: symbol.kind,
            path: path.to_owned(),
            depth,
            range: symbol.range,
            selection: symbol.selection_range.start,
        });
        if let Some(children) = symbol.children {
            flatten(children, depth + 1, path, result);
        }
    }
}
