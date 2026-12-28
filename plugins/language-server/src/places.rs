//! Reads the lines that a server's answer names, beside their files.

use std::collections::{BTreeMap, BTreeSet};

use lsp_types::Range;
use retrowork_editor::{MAX_SOURCE_BYTES, found::FoundLine};
use retrowork_host::{
    RawPath,
    place::Place,
    work::{Link, Lost, Never, Work},
};
use retrowork_platform::{
    CodeMark,
    document_file::{self, DocumentFile},
};
use ropey::{LineType, Rope};
use serde::{Deserialize, Serialize};

use crate::text::{self, Encoding};

/// Something in a file, as a server names it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct At {
    pub(crate) range: Range,
    /// What to say behind its line.
    pub(crate) detail: Option<String>,
}

/// Reads the lines with these places. It stops before the next file when nobody waits
/// for them any more.
#[derive(Serialize, Deserialize)]
pub(crate) struct ReadPlaces {
    pub(crate) files: Vec<(RawPath, Vec<At>)>,
    /// The files whose texts the window has.
    pub(crate) open: BTreeSet<RawPath>,
    pub(crate) encoding: Encoding,
}

/// What was read of a file.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReadFile {
    /// The path as a document names it that shows the file.
    pub(crate) path: RawPath,
    /// The lines, unless the window has the text.
    pub(crate) lines: Option<Vec<FoundLine>>,
}

impl Work for ReadPlaces {
    const NAME: &'static str = "read the lines of places";
    type Request = Never;
    type Event = Never;
    type Answer = Result<Vec<ReadFile>, String>;

    fn run(self, place: &Place, link: &Link<Never, Never>) -> Self::Answer {
        let files = place.files();
        let read = self.files.into_iter().map_while(|(path, places)| {
            if link.is_over() {
                return None;
            }
            let path = document_file::identity(files, &path);
            // A file that cannot be read is listed with empty lines.
            let lines = (!self.open.contains(path.as_path())).then(|| {
                let file = DocumentFile::open(files, &path, MAX_SOURCE_BYTES).ok();
                let text = file.map(|file| file.text()).unwrap_or_default();
                lines(&Rope::from_str(&text), &places, self.encoding)
            });
            Some(ReadFile {
                path: path.into(),
                lines,
            })
        });
        Ok(read.collect())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The lines of `text` with these `places`, in their order.
pub(crate) fn lines(text: &Rope, places: &[At], encoding: Encoding) -> Vec<FoundLine> {
    let count = text.len_lines(LineType::LF_CR);
    let mut lines: BTreeMap<usize, (Vec<CodeMark>, Option<&str>)> = BTreeMap::new();
    for place in places {
        let row = place.range.start.line as usize;
        let (marks, detail) = lines.entry(row).or_default();
        *detail = detail.or(place.detail.as_deref());
        if row < count {
            let start = text.line_to_byte_idx(row, LineType::LF_CR);
            let end = text::line_content(text, row).len();
            let byte = |position| {
                text::offset(text, position, encoding)
                    .map_or(end, |offset| (offset - start).min(end))
            };
            marks.push(CodeMark {
                range: byte(place.range.start)..byte(place.range.end),
                replacement: None,
            });
        }
    }
    let lines = lines.into_iter().map(|(row, (mut marks, detail))| {
        marks.sort_by_key(|mark| mark.range.start);
        let mut end = 0;
        marks.retain(|mark| {
            let is_apart = mark.range.start >= end;
            end = end.max(mark.range.end);
            is_apart
        });
        let line = if row < count {
            text::line_content(text, row).to_string()
        } else {
            String::new()
        };
        let line = FoundLine::new(row, &line, marks);
        match detail {
            Some(detail) => line.with_detail(detail),
            None => line,
        }
    });
    lines.collect()
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use lsp_types::Position;
    use retrowork_host::{
        files::{Access, Guarded},
        work::{Told, Works},
    };

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(20);

    fn at(line: u32, characters: std::ops::Range<u32>) -> At {
        let position = |character| Position { line, character };
        At {
            range: Range::new(position(characters.start), position(characters.end)),
            detail: None,
        }
    }

    fn read(files: &[&Path], open: &[&Path]) -> ReadPlaces {
        ReadPlaces {
            files: (files.iter())
                .map(|path| ((*path).into(), vec![at(0, 3..4)]))
                .collect(),
            open: open.iter().copied().map(Into::into).collect(),
            encoding: Encoding::Utf16,
        }
    }

    #[test]
    fn the_lines_are_read_through_links_unless_the_window_has_the_text() {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let [first, second, link, missing] =
            ["first.rs", "second.rs", "link.rs", "missing.rs"].map(|name| folder.join(name));
        fs::write(&first, "fn a() {}\n").unwrap();
        fs::write(&second, "fn b() {}\n").unwrap();
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let mut works = Works::default();
        works.add::<ReadPlaces>();
        let place = Place::this_computer(works);
        let (told, news) = mpsc::channel();
        let work = read(&[&link, &second, &missing], &[&second]);
        let _handle = place
            .start(work, Arc::new(move |news| told.send(news).is_ok()))
            .unwrap();
        let Told::Ended(answer) = news.recv_timeout(PATIENCE).unwrap();
        let mark = CodeMark {
            range: 3..4,
            replacement: None,
        };
        let expected = |path: &Path, lines| ReadFile {
            path: path.into(),
            lines,
        };
        assert_eq!(
            answer.unwrap(),
            [
                expected(
                    &first,
                    Some(vec![FoundLine::new(0, "fn a() {}", vec![mark])])
                ),
                expected(&second, None),
                expected(
                    &missing,
                    Some(vec![FoundLine::new(
                        0,
                        "",
                        vec![CodeMark {
                            range: 0..0,
                            replacement: None
                        }]
                    )])
                ),
            ]
        );
    }

    #[test]
    fn nothing_more_is_read_when_nobody_waits_for_it() {
        let directory = tempfile::tempdir().unwrap();
        let folder = fs::canonicalize(directory.path()).unwrap();
        let [first, second] = ["first.rs", "second.rs"].map(|name| folder.join(name));
        fs::write(&first, "fn a() {}\n").unwrap();
        fs::write(&second, "fn b() {}\n").unwrap();
        let files = Guarded::disk();
        let held = files.pause({
            let first = first.clone();
            move |access, path| access == Access::Read && path == first
        });
        let mut works = Works::default();
        works.add::<ReadPlaces>();
        let place = Place::with_files(Arc::new(files.clone()), works);
        let work = read(&[&first, &second], &[]);
        let handle = place.start(work, Arc::new(|_| true)).unwrap();
        held.wait(PATIENCE);
        let is_read = Arc::new(AtomicBool::new(false));
        let reads = Arc::clone(&is_read);
        files.set_guard(move |_, path| {
            reads.fetch_or(path == second, Ordering::Relaxed);
            Ok(())
        });
        drop(handle);
        drop(held);
        assert!(place.close(PATIENCE), "the work ends");
        assert!(!is_read.load(Ordering::Relaxed));
    }
}
