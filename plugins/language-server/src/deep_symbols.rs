//! Flattens deeply nested document symbols before an owned JSON value is built.

use std::ops::Range as ByteRange;

use lsp_types::{Range, SymbolKind};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// A document symbol and its parent's index in an ordered, flat response.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlatDocumentSymbol {
    /// Index of the parent, if the symbol is nested.
    pub parent: Option<usize>,
    /// The name returned by the server.
    pub name: String,
    /// More about the symbol, such as its signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The server's classification of the symbol.
    pub kind: SymbolKind,
    /// The symbol's declaration range.
    pub range: Range,
    /// The range identifying the symbol within its declaration.
    pub selection_range: Range,
}

/// The transport representation used for deeply nested document symbol replies.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlatDocumentSymbols {
    /// Symbols in traversal order, so parents come before their children.
    pub flat_document_symbols: Vec<FlatDocumentSymbol>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSymbol {
    name: String,
    #[serde(default)]
    detail: Option<String>,
    kind: SymbolKind,
    range: Range,
    selection_range: Range,
}

struct Symbol {
    index: usize,
    start: usize,
    parent: Option<usize>,
    children: Option<ByteRange<usize>>,
}

impl Symbol {
    fn read(self, input: &[u8], end: usize) -> Option<FlatDocumentSymbol> {
        let mut shallow = Vec::new();
        let bytes = if let Some(children) = self.children {
            shallow.extend_from_slice(&input[self.start..children.start]);
            shallow.extend_from_slice(b"null");
            shallow.extend_from_slice(&input[children.end..end]);
            &shallow
        } else {
            &input[self.start..end]
        };
        let WireSymbol {
            name,
            detail,
            kind,
            range,
            selection_range,
        } = serde_json::from_slice(bytes).ok()?;
        Some(FlatDocumentSymbol {
            parent: self.parent,
            name,
            detail,
            kind,
            range,
            selection_range,
        })
    }
}

/// Walks the already validated wire JSON with an explicit stack. Each byte
/// belongs to one shallow record or a list delimiter, so depth does not
/// multiply the work needed to decode a wide branch.
pub(super) fn flatten(raw: &RawValue) -> Option<FlatDocumentSymbols> {
    let mut input = Cursor {
        bytes: raw.get().as_bytes(),
        offset: 0,
    };
    input.expect(b'[')?;
    let mut parents: Vec<Symbol> = Vec::new();
    let mut symbols = Vec::new();
    loop {
        if input.peek()? == b']' {
            input.expect(b']')?;
            let Some(mut symbol) = parents.pop() else {
                break;
            };
            symbol.children.as_mut()?.end = input.offset;
            finish_symbol(&mut input, symbol, &mut parents, &mut symbols)?;
        } else {
            let start = input.offset;
            input.expect(b'{')?;
            let symbol = Symbol {
                index: symbols.len(),
                start,
                parent: parents.last().map(|parent| parent.index),
                children: None,
            };
            symbols.push(None);
            finish_symbol(&mut input, symbol, &mut parents, &mut symbols)?;
        }
    }
    Some(FlatDocumentSymbols {
        flat_document_symbols: symbols.into_iter().collect::<Option<_>>()?,
    })
}

/// Reads the fields on one side of the children array and resumes the list
/// traversal when it encounters that array.
fn finish_symbol(
    input: &mut Cursor<'_>,
    mut symbol: Symbol,
    parents: &mut Vec<Symbol>,
    symbols: &mut [Option<FlatDocumentSymbol>],
) -> Option<()> {
    while input.peek()? != b'}' {
        input.consume_comma();
        let key = input.string()?;
        input.expect(b':')?;
        if key == br#""children""#
            || (key.contains(&b'\\')
                && serde_json::from_slice::<String>(key).ok()?.as_str() == "children")
        {
            match input.peek()? {
                b'[' if symbol.children.is_none() => {
                    let start = input.offset;
                    input.expect(b'[')?;
                    symbol.children = Some(start..start);
                    parents.push(symbol);
                    return Some(());
                }
                b'n' => {}
                _ => return None,
            }
        }
        input.skip_value()?;
    }
    input.expect(b'}')?;
    let index = symbol.index;
    symbols[index] = Some(symbol.read(input.bytes, input.offset)?);
    input.consume_comma();
    Some(())
}

/// Locates field boundaries without allocating nested JSON values. Serde
/// validates the framing and decodes the shallow symbol fields.
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn peek(&mut self) -> Option<u8> {
        while self.bytes.get(self.offset)?.is_ascii_whitespace() {
            self.offset += 1;
        }
        self.bytes.get(self.offset).copied()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.offset += 1)
    }

    fn consume_comma(&mut self) {
        if self.peek() == Some(b',') {
            self.offset += 1;
        }
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        self.peek()?;
        let start = self.offset;
        self.expect(b'"')?;
        loop {
            let byte = *self.bytes.get(self.offset)?;
            self.offset += 1;
            match byte {
                b'"' => return Some(&self.bytes[start..self.offset]),
                b'\\' => self.offset += 1,
                _ => {}
            }
        }
    }

    fn skip_value(&mut self) -> Option<()> {
        match self.peek()? {
            b'"' => {
                self.string()?;
            }
            b'[' | b'{' => {
                self.offset += 1;
                let mut depth = 1;
                while depth > 0 {
                    match self.peek()? {
                        b'"' => {
                            self.string()?;
                            continue;
                        }
                        b'[' | b'{' => depth += 1,
                        b']' | b'}' => depth -= 1,
                        _ => {}
                    }
                    self.offset += 1;
                }
            }
            _ => {
                while let Some(byte) = self.bytes.get(self.offset)
                    && !matches!(byte, b',' | b']' | b'}')
                {
                    self.offset += 1;
                }
            }
        }
        Some(())
    }
}
