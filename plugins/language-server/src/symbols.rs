//! Decodes document symbols for Navigation, Outline and source trees.

use std::path::{Path, PathBuf};

use lsp_types::{
    DocumentSymbol, DocumentSymbolParams, DocumentSymbolResponse, Position, Range, SymbolKind,
    TextDocumentIdentifier,
    request::{DocumentSymbolRequest, Request as _},
};
use serde_json::{Value, json};

use crate::{
    MAX_RESULTS,
    deep_symbols::{FlatDocumentSymbol, FlatDocumentSymbols},
    servers::path_of,
};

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
    /// More about it, such as its signature.
    pub(crate) detail: Option<String>,
    pub(crate) kind: SymbolKind,
    pub(crate) path: PathBuf,
    pub(crate) depth: usize,
    pub(crate) range: Range,
    pub(crate) selection: Position,
}

/// A parameter list that is written over several lines, as if it was on one.
fn on_one_line(signature: &str) -> String {
    signature.replace("( ", "(").replace(", )", ")")
}

/// Returns at most the shared result limit. Legacy flat responses have no
/// reliable hierarchy, so their entries stay at the root.
pub(crate) fn decode(value: Value, origin: &Path) -> serde_json::Result<Vec<Symbol>> {
    if value.is_object() {
        let mut result: Vec<Symbol> = Vec::new();
        for symbol in recovered(value)?.into_iter().take(MAX_RESULTS) {
            let depth = symbol.parent.map_or(0, |parent| result[parent].depth + 1);
            result.push(Symbol {
                name: symbol.name,
                detail: symbol.detail.map(|detail| on_one_line(&detail)),
                kind: symbol.kind,
                path: origin.to_owned(),
                depth,
                range: symbol.range,
                selection: symbol.selection_range.start,
            });
        }
        return Ok(result);
    }
    Ok(
        match serde_json::from_value::<Option<DocumentSymbolResponse>>(value)? {
            None => Vec::new(),
            Some(DocumentSymbolResponse::Flat(symbols)) => symbols
                .into_iter()
                .filter_map(|symbol| {
                    let location = symbol.location;
                    Some(Symbol {
                        name: symbol.name,
                        detail: None,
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

/// Decodes hierarchical document symbols for a source tree. An anchor selects
/// the direct children of the named declaration at that position. Recovered
/// deep replies are materialized only to the requested number of levels.
pub fn document_symbol_page(
    value: Value,
    anchor: Option<(Position, &str)>,
    levels: usize,
) -> serde_json::Result<Vec<DocumentSymbol>> {
    if value.is_object() {
        let symbols = recovered(value)?;
        let mut children = vec![Vec::new(); symbols.len()];
        let mut roots = Vec::new();
        let mut found = None;
        for (index, symbol) in symbols.iter().enumerate() {
            match symbol.parent {
                Some(parent) => children[parent].push(index),
                None => roots.push(index),
            }
            if anchor == Some((symbol.selection_range.start, &symbol.name)) {
                found = Some(index);
            }
        }
        let indices = match (anchor, found) {
            (None, _) => &roots,
            (Some(_), Some(index)) => &children[index],
            (Some(_), None) => return Ok(Vec::new()),
        };
        return Ok(nested(&symbols, &children, indices, levels));
    }
    let mut symbols =
        serde_json::from_value::<Option<Vec<DocumentSymbol>>>(value)?.unwrap_or_default();
    let Some((position, name)) = anchor else {
        return Ok(symbols);
    };
    while let Some(symbol) = symbols.pop() {
        let children = symbol.children.unwrap_or_default();
        if symbol.selection_range.start == position && symbol.name == name {
            return Ok(children);
        }
        if symbol.range.start <= position && position < symbol.range.end {
            symbols.extend(children);
        }
    }
    Ok(Vec::new())
}

fn recovered(value: Value) -> serde_json::Result<Vec<FlatDocumentSymbol>> {
    let FlatDocumentSymbols {
        flat_document_symbols,
    } = serde_json::from_value(value)?;
    if flat_document_symbols
        .iter()
        .enumerate()
        .any(|(index, symbol)| symbol.parent.is_some_and(|parent| parent >= index))
    {
        return Err(serde::de::Error::custom("invalid document symbol parent"));
    }
    Ok(flat_document_symbols)
}

fn nested(
    symbols: &[FlatDocumentSymbol],
    children: &[Vec<usize>],
    indices: &[usize],
    remaining: usize,
) -> Vec<DocumentSymbol> {
    if remaining == 0 {
        return Vec::new();
    }
    indices
        .iter()
        .map(|&index| {
            let symbol = &symbols[index];
            #[allow(deprecated)]
            DocumentSymbol {
                name: symbol.name.clone(),
                detail: symbol.detail.clone(),
                kind: symbol.kind,
                tags: None,
                deprecated: None,
                range: symbol.range,
                selection_range: symbol.selection_range,
                children: Some(nested(symbols, children, &children[index], remaining - 1)),
            }
        })
        .collect()
}

fn flatten(symbols: Vec<DocumentSymbol>, depth: usize, path: &Path, result: &mut Vec<Symbol>) {
    for symbol in symbols {
        if result.len() == MAX_RESULTS {
            break;
        }
        result.push(Symbol {
            name: symbol.name,
            detail: symbol.detail,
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
