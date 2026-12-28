//! Files that can be read here but not edited.

use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::Arc,
};

use encoding_rs::{Encoding, UTF_8, WINDOWS_1252};
use retrowork_host::files::Files;
use serde::{Deserialize, Serialize};

use super::{FileError, FileIdentity, read_bytes};

/// How much of a file tells whether it is text: other files have a zero in it.
const SAMPLE: usize = 8000;

/// The text of a file that [`DocumentFile::open`](super::DocumentFile::open) refuses,
/// because it is too large to edit or not UTF-8.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileView {
    /// The resolved path of the file.
    pub path: PathBuf,
    /// Its text. Bytes that are none are `U+FFFD`.
    pub text: Arc<str>,
    /// Which file it is.
    pub identity: FileIdentity,
    /// How its text is written, unless it is UTF-8.
    pub encoding: Option<String>,
}

impl FileView {
    /// Reads a file of at most `limit` bytes. Fails if it is not text.
    pub fn read(files: &Files, path: &Path, limit: u64) -> Result<Self, FileError> {
        let path = files.canonicalize(path)?;
        let (bytes, _, metadata) = read_bytes(files, &path, limit, None)?;
        let (text, encoding) = decode(bytes).ok_or(FileError::NotText)?;
        Ok(Self {
            path,
            text: text.into(),
            identity: metadata.identity,
            encoding: encoding.map(str::to_owned),
        })
    }
}

/// The text of `bytes`, and how it is written there unless that is UTF-8. `None` if
/// they are no text.
fn decode(bytes: Vec<u8>) -> Option<(String, Option<&'static str>)> {
    let marked = Encoding::for_bom(&bytes).map(|(encoding, _)| encoding);
    if let Some(encoding) = marked.filter(|encoding| *encoding != UTF_8) {
        let text = encoding.decode(&bytes).0.into_owned();
        return Some((text, Some(encoding.name())));
    }
    if bytes[..bytes.len().min(SAMPLE)].contains(&0) {
        return None;
    }
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return Some((text, None)),
        Err(error) => error.into_bytes(),
    };
    let lossy = String::from_utf8_lossy(&bytes);
    let foreign = || lossy.chars().filter(|letter| !letter.is_ascii());
    let broken = (foreign().filter(|letter| *letter == char::REPLACEMENT_CHARACTER)).count();
    // Text in another encoding has hardly any letters that are valid UTF-8.
    if foreign().count() > 2 * broken {
        return Some((lossy.into_owned(), Some("damaged UTF-8")));
    }
    let text = WINDOWS_1252.decode_without_bom_handling(&bytes).0;
    Some((Cow::into_owned(text), Some(WINDOWS_1252.name())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_read_in_the_encoding_that_it_has() {
        let read = |bytes: &[u8]| decode(bytes.to_vec());
        let is = |text: &str, encoding| Some((text.to_owned(), encoding));
        assert_eq!(read("naïve\n".as_bytes()), is("naïve\n", None));
        assert_eq!(read(b"na\xefve\n"), is("naïve\n", Some("windows-1252")));
        assert_eq!(read(b"\xff\xfea\0\n\0"), is("a\n", Some("UTF-16LE")));
        let damaged = "one “word” \u{fffd}\n";
        let bytes = ["one “word” ".as_bytes(), b"\xe2\n"].concat();
        assert_eq!(read(&bytes), is(damaged, Some("damaged UTF-8")));
        assert_eq!(read(b"\x89PNG\r\n\x1a\n\0\0\0\r"), None);
        assert_eq!(read(b""), is("", None));
    }
}
