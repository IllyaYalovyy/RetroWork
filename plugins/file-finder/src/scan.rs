//! Searches the files of projects and the texts of open documents. A search ends
//! at fixed limits.

use crate::catalog;
use grep_matcher::{Captures, LineTerminator, Match, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkFinish, SinkMatch};
use ignore::{
    DirEntry, WalkState,
    overrides::{Override, OverrideBuilder},
};
use retrowork_editor::{
    MAX_SOURCE_BYTES,
    found::{FoundLine, SeenText},
};
use retrowork_platform::{
    CodeMark, RowKind,
    document_file::{DocumentFile, FileError, SearchFileVersion},
    text_search::expand_captures,
    workspace_edit::ScannedFile,
};
use retrowork_projects::OpenProject;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

/// Most lines that are listed.
pub(crate) const LINE_LIMIT: usize = 1_000;
/// Most matches that are marked in one line.
const MARK_LIMIT: usize = 1_000;
/// Most bytes of files and new texts that wait for a replacement.
const REPLACED_BYTES: usize = 32 * 1024 * 1024;
/// Most bytes in each of the texts that the user types.
pub(crate) const FIELD_BYTES: usize = 4_096;
/// How often a search that goes on shows what it found. Shorter ones show it at
/// their end.
const PROGRESS: Duration = Duration::from_millis(250);
const THREADS: usize = 4;

/// Where to search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Scope {
    /// In the current project.
    #[default]
    Project,
    /// In every open project.
    Projects,
    /// In the open documents.
    OpenFiles,
}

/// What to search for, and where.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct SearchOptions {
    /// The text or pattern to find.
    pub query: String,
    /// Whether `query` is a regular expression.
    pub regex: bool,
    /// Whether letter case must match.
    pub case_sensitive: bool,
    /// Whether a match must be a whole word.
    pub whole_word: bool,
    /// Which files to search, such as `*.rs, !tests`; empty for all.
    pub files: String,
    pub scope: Scope,
    /// Whether generated files and the libraries inside of a project are
    /// searched, too.
    pub include_generated: bool,
}

/// One part of a text and what replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    /// The number of its line, counted from 0.
    pub row: usize,
    pub range: Range<usize>,
    pub text: String,
}

/// What a replacement in a file needs.
#[derive(Clone, Debug)]
pub(crate) struct Replaced {
    /// The text that was searched.
    pub before: Arc<str>,
    pub source: ReplacementSource,
    /// The parts to replace, in their order.
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug)]
pub(crate) enum ReplacementSource {
    Open(Arc<Result<SearchFileVersion, String>>),
    Closed(Arc<ScannedFile>),
}

/// The lines of a file that match.
#[derive(Clone, Debug)]
pub(crate) struct FileHits {
    /// The folder of the project that has the file.
    pub root: PathBuf,
    pub path: PathBuf,
    /// How the project classifies the file.
    pub kind: RowKind,
    pub lines: Vec<FoundLine>,
    pub matches: usize,
    /// The text of the open document that was searched in place of the file.
    pub seen: Option<SeenText>,
    pub replaced: Option<Replaced>,
}

/// A project to search.
#[derive(Clone)]
pub(crate) struct ProjectScan {
    pub project: OpenProject,
    /// Folders in the project with the sources of libraries.
    pub libraries: Vec<PathBuf>,
}

impl ProjectScan {
    fn permits(&self, relative: &Path, extra: bool) -> bool {
        !relative.components().any(|part| {
            let name = part.as_os_str();
            catalog::excluded(name)
                || (!extra && matches!(name.to_str(), Some("vendor" | "node_modules")))
        }) && (extra
            || (!self.project.is_generated(relative)
                && !self.libraries.iter().any(|path| relative.starts_with(path))))
    }
}

/// A search with everything it needs from the user's session.
pub(crate) struct Job {
    pub options: SearchOptions,
    pub projects: Vec<ProjectScan>,
    /// The texts of open documents, which are searched in place of their files.
    pub open: HashMap<PathBuf, SeenText>,
    pub cancelled: Arc<AtomicBool>,
    /// The text to replace every match with.
    pub replacement: Option<String>,
}

/// Why a search ended before it was through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    /// There are more lines with matches than are listed.
    Lines,
    /// The files with matches are too large to replace all of them at once.
    Memory,
    /// A match starts or ends within a character.
    Utf8,
}

/// How many files were not searched, and why. Binary files are not counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Skipped {
    pub oversized: usize,
    pub unreadable: usize,
}

pub(crate) enum Update {
    /// More files with matches, in no order. There may be none in the first one of
    /// a search that takes longer.
    Files(Vec<FileHits>),
    Done(Option<Limit>, Skipped),
    /// What is wrong with the texts that the user typed.
    Error(String),
}

struct Pattern {
    matcher: RegexMatcher,
    files: Override,
    extra: bool,
    expand: bool,
}

/// Which files to search. A name or path stands for every file and folder that
/// ends with it, unless it starts with a slash, and a folder for all it holds.
/// Those with an exclamation mark are left out.
fn file_globs(text: &str) -> Result<Override, String> {
    let mut depth = 0;
    let is_between = |c| {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        c == ',' && depth == 0
    };
    let parts = text.split(is_between).map(str::trim);
    let (excluded, included): (Vec<_>, Vec<_>) = parts.partition(|part| part.starts_with('!'));
    let refused = |error: ignore::Error| {
        let error = error.to_string();
        // What comes before the reason is the pattern, but not as it was typed.
        let reason = error
            .split_once("': ")
            .map_or(&*error, |(_, reason)| reason);
        format!("Files to search: {reason}")
    };
    let mut builder = OverrideBuilder::new(".");
    // The last pattern that a path matches decides.
    for part in included.into_iter().chain(excluded) {
        let (sign, path) = match part.strip_prefix('!') {
            Some(path) => ("!", path.trim_start()),
            None => ("", part),
        };
        let path = path
            .strip_prefix('.')
            .filter(|rest| rest.starts_with('/'))
            .unwrap_or(path);
        let path = path.trim_end_matches('/');
        if path.is_empty() {
            continue;
        }
        let anywhere = if path.starts_with('/') { "" } else { "**/" };
        for below in ["", "/**"] {
            let glob = format!("{sign}{anywhere}{path}{below}");
            builder.add(&glob).map_err(refused)?;
        }
    }
    builder.build().map_err(refused)
}

impl Pattern {
    fn new(options: &SearchOptions) -> Result<Self, String> {
        if [&options.query, &options.files]
            .iter()
            .any(|text| text.len() > FIELD_BYTES)
        {
            return Err("The text is too long to search for".into());
        }
        let matcher = RegexMatcherBuilder::new()
            .fixed_strings(!options.regex)
            .case_insensitive(!options.case_sensitive)
            .word(options.whole_word)
            .crlf(true)
            .size_limit(2 * 1024 * 1024)
            .dfa_size_limit(1024 * 1024)
            .build(&options.query)
            .map_err(|error| {
                // The lines before the reason repeat the pattern.
                let error = error.to_string();
                let last = error.lines().next_back().unwrap_or_default().trim();
                let reason = last.strip_prefix("error: ").unwrap_or(last);
                format!("Regular expression: {reason}")
            })?;
        Ok(Self {
            matcher,
            files: file_globs(&options.files)?,
            extra: options.include_generated,
            expand: options.regex,
        })
    }

    fn includes(&self, path: &Path) -> bool {
        !self.files.matched(path, false).is_ignore()
    }
}

/// What became of a file.
enum FileResult {
    Hits(Hits),
    /// It is no text, or the search was cancelled.
    Nothing,
    Oversized,
    Unreadable,
    Limit(Limit),
}

#[derive(Default)]
struct Hits {
    lines: Vec<FoundLine>,
    matches: usize,
    replaced: Option<Replaced>,
}

fn searcher() -> Searcher {
    SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(0))
        .bom_sniffing(false)
        .line_terminator(LineTerminator::crlf())
        .line_number(true)
        .heap_limit(Some(MAX_SOURCE_BYTES as usize + 1))
        .build()
}

fn scan_file(
    searcher: &mut Searcher,
    pattern: &Pattern,
    path: &Path,
    open: Option<&SeenText>,
    cancelled: &dyn Fn() -> bool,
    replacement: Option<&str>,
) -> FileResult {
    if path.to_str().is_none() {
        // The editor's document keys require UTF-8 path names.
        return FileResult::Unreadable;
    }
    let here = retrowork_platform::here();
    let (text, source): (Arc<str>, _) = if let Some(open) = open {
        if open.text.len() > MAX_SOURCE_BYTES as usize {
            return FileResult::Oversized;
        }
        let source = replacement.map(|_| {
            let version =
                SearchFileVersion::capture(here.files(), path).map_err(|error| error.to_string());
            ReplacementSource::Open(Arc::new(version))
        });
        (open.text.to_string().into(), source)
    } else {
        let opened = if replacement.is_some() {
            ScannedFile::read(here.files(), path, MAX_SOURCE_BYTES)
                .map(|file| (file.text(), Some(ReplacementSource::Closed(Arc::new(file)))))
        } else {
            DocumentFile::open(here.files(), path, MAX_SOURCE_BYTES).and_then(|file| {
                if file.path() == path {
                    Ok((file.text(), None))
                } else {
                    Err(FileError::Conflict)
                }
            })
        };
        match opened {
            Ok(opened) => opened,
            Err(FileError::TooLarge(_)) => return FileResult::Oversized,
            Err(FileError::InvalidUtf8) => return FileResult::Nothing,
            _ => return FileResult::Unreadable,
        }
    };
    let mut matches = Matches {
        pattern,
        hits: Hits::default(),
        parts: Vec::new(),
        binary: false,
        cancelled,
        replacement,
        remaining: REPLACED_BYTES.saturating_sub(text.len()),
        limit: None,
    };
    // The buffered reader detects NUL throughout the file, including after its last match.
    let reader = SearchRead {
        bytes: text.as_bytes(),
        cancelled,
    };
    let searched = searcher.search_reader(&pattern.matcher, reader, &mut matches);
    if cancelled() || matches.binary {
        FileResult::Nothing
    } else if searched.is_err() {
        FileResult::Unreadable
    } else if let Some(limit) = matches.limit {
        FileResult::Limit(limit)
    } else {
        let mut hits = matches.hits;
        hits.replaced = source.map(|source| Replaced {
            before: text,
            source,
            parts: matches.parts,
        });
        FileResult::Hits(hits)
    }
}

/// Checks cancellation at each reader refill, including when there are no matches.
struct SearchRead<'a> {
    bytes: &'a [u8],
    cancelled: &'a dyn Fn() -> bool,
}

impl Read for SearchRead<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            Ok(0)
        } else {
            self.bytes.read(out)
        }
    }
}

struct Matches<'a> {
    pattern: &'a Pattern,
    hits: Hits,
    parts: Vec<Part>,
    binary: bool,
    cancelled: &'a dyn Fn() -> bool,
    replacement: Option<&'a str>,
    remaining: usize,
    limit: Option<Limit>,
}

impl Sink for Matches<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, line: &SinkMatch<'_>) -> io::Result<bool> {
        if (self.cancelled)() {
            return Ok(false);
        }
        // One line more tells that there are too many.
        if self.hits.lines.len() > LINE_LIMIT || self.limit.is_some() {
            return Ok(true);
        }
        let text = std::str::from_utf8(line.bytes()).map_err(io::Error::other)?;
        let text = text
            .strip_suffix('\n')
            .map_or(text, |line| line.strip_suffix('\r').unwrap_or(line));
        let offset = line.absolute_byte_offset() as usize;
        let row = line.line_number().expect("line numbering is enabled") as usize - 1;
        let mut marks: Vec<CodeMark> = Vec::new();
        let matcher = &self.pattern.matcher;
        let mut record = |matched: Match, replacement: Option<String>| {
            self.hits.matches += 1;
            if let Some(text) = &replacement {
                self.parts.push(Part {
                    row,
                    range: offset + matched.start()..offset + matched.end(),
                    text: text.clone(),
                });
            }
            // A pattern can match a part of a character.
            let range =
                text.floor_char_boundary(matched.start())..text.ceil_char_boundary(matched.end());
            let is_apart = (marks.last()).is_none_or(|last| last.range.end <= range.start);
            if is_apart && marks.len() < MARK_LIMIT {
                marks.push(CodeMark { range, replacement });
            }
        };
        if let Some(template) = self.replacement {
            let mut captures = matcher.new_captures().map_err(io::Error::other)?;
            let (expand, remaining, limit) =
                (self.pattern.expand, &mut self.remaining, &mut self.limit);
            matcher.captures_iter(text.as_bytes(), &mut captures, |captures| {
                match expanded(matcher, captures, expand, text, template, remaining) {
                    Ok(new) => record(captures.as_match(), Some(new)),
                    Err(reached) => *limit = Some(reached),
                }
                limit.is_none()
            })
        } else {
            matcher.find_iter(text.as_bytes(), |matched| {
                record(matched, None);
                true
            })
        }
        .map_err(io::Error::other)?;
        self.hits.lines.push(FoundLine::new(row, text, marks));
        Ok(true)
    }

    fn finish(&mut self, _: &Searcher, stats: &SinkFinish) -> io::Result<()> {
        self.binary = stats.binary_byte_offset().is_some();
        Ok(())
    }
}

/// What replaces a match in `line`: `template`, with the captured groups that it
/// names if `expand` is set. It takes its length from `remaining`.
fn expanded(
    matcher: &RegexMatcher,
    captures: &impl Captures,
    expand: bool,
    line: &str,
    template: &str,
    remaining: &mut usize,
) -> Result<String, Limit> {
    let matched = captures.as_match();
    if !line.is_char_boundary(matched.start()) || !line.is_char_boundary(matched.end()) {
        return Err(Limit::Utf8);
    }
    let text = if expand {
        let split = std::cell::Cell::new(false);
        let text = expand_captures(
            template,
            *remaining,
            |index| {
                let group = captures.get(index)?;
                let piece = line.get(group.start()..group.end());
                if piece.is_none() {
                    split.set(true);
                }
                piece
            },
            |name| matcher.capture_index(name),
        );
        if split.get() {
            return Err(Limit::Utf8);
        }
        text.ok_or(Limit::Memory)?
    } else {
        if template.len() > *remaining {
            return Err(Limit::Memory);
        }
        template.to_owned()
    };
    // Many short parts take room, too.
    *remaining = remaining.saturating_sub(text.len() + size_of::<Part>());
    Ok(text)
}

/// Collects the files with matches until a limit is reached.
struct Output<F> {
    publish: F,
    pending: Vec<FileHits>,
    skipped: Skipped,
    lines: usize,
    bytes: usize,
    limit: Option<Limit>,
    /// Whether anything was shown.
    has_shown: bool,
    last: Instant,
}

impl<F: FnMut(Update)> Output<F> {
    fn new(publish: F) -> Self {
        Self {
            publish,
            pending: Vec::new(),
            skipped: Skipped::default(),
            lines: 0,
            bytes: 0,
            limit: None,
            has_shown: false,
            last: Instant::now(),
        }
    }

    fn show(&mut self) {
        (self.publish)(Update::Files(std::mem::take(&mut self.pending)));
        self.has_shown = true;
        self.last = Instant::now();
    }

    /// Takes what became of the file at `path`, and says whether a limit is
    /// reached.
    fn file(
        &mut self,
        project: &OpenProject,
        path: &Path,
        seen: Option<&SeenText>,
        result: FileResult,
    ) -> bool {
        match result {
            FileResult::Hits(hits) if !hits.lines.is_empty() => {
                self.push(project, path, seen, hits);
            }
            FileResult::Hits(_) | FileResult::Nothing => {}
            FileResult::Oversized => self.skipped.oversized += 1,
            FileResult::Unreadable => self.skipped.unreadable += 1,
            FileResult::Limit(limit) => self.limit = Some(limit),
        }
        // A search that takes longer says so also when it has found nothing.
        let is_news = !self.pending.is_empty() || !self.has_shown;
        if is_news && self.last.elapsed() >= PROGRESS {
            self.show();
        }
        self.limit.is_some()
    }

    fn push(
        &mut self,
        project: &OpenProject,
        path: &Path,
        seen: Option<&SeenText>,
        mut hits: Hits,
    ) {
        if self.limit.is_some() {
            return;
        }
        if let Some(replaced) = &hits.replaced {
            let texts: usize = replaced.parts.iter().map(|part| part.text.len()).sum();
            self.bytes += replaced.before.len() + texts;
            if self.bytes > REPLACED_BYTES {
                self.limit = Some(Limit::Memory);
                return;
            }
        }
        let room = LINE_LIMIT - self.lines;
        if hits.lines.len() > room {
            self.limit = Some(Limit::Lines);
            hits.keep(room);
            if room == 0 {
                return;
            }
        }
        self.lines += hits.lines.len();
        let relative = path.strip_prefix(&project.root);
        let is_generated = relative.is_ok_and(|path| project.is_generated(path));
        self.pending.push(FileHits {
            root: project.root.clone(),
            path: path.to_owned(),
            kind: if is_generated {
                RowKind::GeneratedSource
            } else {
                RowKind::File
            },
            lines: hits.lines,
            matches: hits.matches,
            seen: seen.cloned(),
            replaced: hits.replaced,
        });
    }
}

impl Hits {
    /// Leaves out what is behind the first `lines` lines.
    fn keep(&mut self, lines: usize) {
        self.lines.truncate(lines);
        let last = self.lines.last().map(FoundLine::row);
        if let Some(replaced) = &mut self.replaced {
            replaced.parts.retain(|part| Some(part.row) <= last);
        }
    }
}

impl Job {
    /// Searches each project once, and tells `publish` what it found and how it
    /// ended. A cancelled search says nothing more.
    pub(crate) fn run(self, mut publish: impl FnMut(Update) + Send) {
        if self.cancelled.load(Relaxed) {
            return;
        }
        let pattern = match Pattern::new(&self.options) {
            Ok(pattern) => pattern,
            Err(error) => return publish(Update::Error(error)),
        };
        let limited = AtomicBool::new(false);
        let mut output = Mutex::new(Output::new(publish));
        let cancelled = || self.cancelled.load(Relaxed) || limited.load(Relaxed);
        for project in &self.projects {
            if cancelled() {
                break;
            }
            let root = &project.project.root;
            let nested: Vec<_> = self
                .projects
                .iter()
                .map(|scan| &scan.project.root)
                .filter(|other| *other != root && other.starts_with(root))
                .cloned()
                .collect();
            if self.options.scope != Scope::OpenFiles {
                let process = |entry: Result<DirEntry, ignore::Error>, searcher: &mut Searcher| {
                    if cancelled() {
                        return WalkState::Quit;
                    }
                    let (path, result) = match entry {
                        Ok(entry)
                            if entry.file_type().is_some_and(|kind| kind.is_file())
                                && !self.open.contains_key(entry.path())
                                && entry
                                    .path()
                                    .strip_prefix(root)
                                    .is_ok_and(|path| pattern.includes(path)) =>
                        {
                            let replacement = self.replacement.as_deref();
                            let result = scan_file(
                                searcher,
                                &pattern,
                                entry.path(),
                                None,
                                &cancelled,
                                replacement,
                            );
                            (entry.into_path(), result)
                        }
                        Err(_) => (root.clone(), FileResult::Unreadable),
                        _ => return WalkState::Continue,
                    };
                    let mut output = output.lock().expect("search result collector");
                    if !cancelled() && output.file(&project.project, &path, None, result) {
                        limited.store(true, Relaxed);
                    }
                    WalkState::Continue
                };
                let mut walker = catalog::walk_builder(root);
                // The filter owns its data because the parallel walker runs scoped threads.
                let (policy, nested, extra) = (project.clone(), nested.clone(), pattern.extra);
                walker.threads(THREADS).filter_entry(move |entry| {
                    entry.depth() == 0
                        || (!nested.iter().any(|other| entry.path() == other)
                            && entry
                                .path()
                                .strip_prefix(&policy.project.root)
                                .is_ok_and(|relative| policy.permits(relative, extra)))
                });
                walker.build_parallel().run(|| {
                    let mut searcher = searcher();
                    let process = &process;
                    Box::new(move |entry| process(entry, &mut searcher))
                });
            }
            // Open documents are searched as they are, also when their file is gone.
            let is_searched = |path: &Path| {
                let Ok(relative) = path.strip_prefix(root) else {
                    return false;
                };
                !nested.iter().any(|other| path.starts_with(other))
                    && pattern.includes(relative)
                    && (self.options.scope == Scope::OpenFiles
                        || (project.permits(relative, pattern.extra)
                            && !catalog::hidden(root, path, false)))
            };
            let mut searcher = searcher();
            for (path, open) in &self.open {
                if cancelled() {
                    break;
                }
                if !is_searched(path) {
                    continue;
                }
                let replacement = self.replacement.as_deref();
                let result = scan_file(
                    &mut searcher,
                    &pattern,
                    path,
                    Some(open),
                    &cancelled,
                    replacement,
                );
                let output = output.get_mut().expect("search result collector");
                if output.file(&project.project, path, Some(open), result) {
                    limited.store(true, Relaxed);
                }
            }
        }
        if !self.cancelled.load(Relaxed) {
            let output = output.get_mut().expect("search result collector");
            if !output.pending.is_empty() {
                output.show();
            }
            (output.publish)(Update::Done(output.limit, output.skipped));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn job(root: &Path, options: SearchOptions) -> Job {
        Job {
            options,
            projects: vec![ProjectScan {
                project: OpenProject {
                    dependencies: Vec::new(),
                    name: "project".into(),
                    root: root.into(),
                    generated: vec!["generated".into()],
                },
                libraries: vec!["custom-deps".into()],
            }],
            open: HashMap::new(),
            cancelled: Arc::default(),
            replacement: None,
        }
    }

    fn replacing(root: &Path, query: &str, replacement: String) -> Job {
        let options = SearchOptions {
            query: query.into(),
            regex: true,
            ..SearchOptions::default()
        };
        Job {
            replacement: Some(replacement),
            ..job(root, options)
        }
    }

    /// What `job` finds, by path, and how it ends.
    fn run(job: Job) -> (Vec<FileHits>, Option<Limit>, Skipped) {
        let (mut files, mut done) = (Vec::new(), None);
        job.run(|update| match update {
            Update::Files(more) => files.extend(more),
            Update::Done(limit, skipped) => done = Some((limit, skipped)),
            Update::Error(error) => panic!("{error}"),
        });
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let (limit, skipped) = done.expect("the search ends");
        (files, limit, skipped)
    }

    /// The number and text of each line, and what is marked in it.
    fn lines(file: &FileHits) -> Vec<(usize, &str, Vec<&str>)> {
        let lines = file.lines.iter().map(|line| {
            let marked = line
                .marks()
                .iter()
                .map(|mark| &line.text()[mark.range.clone()]);
            (line.row() + 1, line.text(), marked.collect())
        });
        lines.collect()
    }

    #[test]
    fn a_search_honours_ignore_rules_and_leaves_out_what_is_no_source() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        for (name, content) in [
            (".gitignore", "ignored.rs\n"),
            (".ignore", "ignored-too.rs\n"),
            (
                "src/regular.rs",
                "Name.name name.name name.namex\r\n\n\t\u{e9} name.name\n",
            ),
            ("src/no.txt", "name.name\n"),
            ("src/exclude.rs", "name.name\n"),
            ("ignored.rs", "name.name\n"),
            ("ignored-too.rs", "name.name\n"),
            ("generated/schema.rs", "name.name\n"),
            ("target/output.rs", "name.name\n"),
            ("vendor/library.rs", "name.name\n"),
            ("custom-deps/library.rs", "name.name\n"),
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let mut binary = b"name.name\n".to_vec();
        binary.extend(b"unmatched\n".repeat(20_000));
        binary.push(0);
        fs::write(root.join("bin.rs"), binary).unwrap();
        fs::write(root.join("bad-encoding.rs"), [0xff]).unwrap();
        let large = fs::File::create(root.join("large.rs")).unwrap();
        large.set_len(MAX_SOURCE_BYTES + 1).unwrap();

        let options = SearchOptions {
            query: "name.name".into(),
            files: "*.rs, !exclude.rs".into(),
            case_sensitive: true,
            whole_word: true,
            ..SearchOptions::default()
        };
        let (files, limit, skipped) = run(job(root, options.clone()));
        assert_eq!((limit, skipped.oversized, skipped.unreadable), (None, 1, 0));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, root.join("src/regular.rs"));
        assert_eq!((files[0].kind, files[0].matches), (RowKind::File, 2));
        assert_eq!(
            lines(&files[0]),
            [
                (1, "Name.name name.name name.namex", vec!["name.name"]),
                (3, "\u{e9} name.name", vec!["name.name"]),
            ]
        );

        let options = SearchOptions {
            include_generated: true,
            ..options
        };
        let (files, ..) = run(job(root, options));
        let found = files.iter().map(|file| {
            let path = file.path.strip_prefix(root).unwrap();
            (path.to_str().unwrap(), file.kind)
        });
        assert_eq!(
            found.collect::<Vec<_>>(),
            [
                ("custom-deps/library.rs", RowKind::File),
                ("generated/schema.rs", RowKind::GeneratedSource),
                ("src/regular.rs", RowKind::File),
                ("vendor/library.rs", RowKind::File),
            ]
        );
    }

    #[test]
    fn files_are_chosen_by_name_folder_and_path() {
        let includes = |text: &str, path: &str| {
            let globs = file_globs(text).unwrap();
            !globs.matched(path, false).is_ignore()
        };
        for (text, path, expected) in [
            ("", "a/b.rs", true),
            (" , ", "a/b.rs", true),
            ("*.rs", "a/b.rs", true),
            ("*.rs", "a/b.md", false),
            ("*.rs, *.md", "a/b.md", true),
            ("b.rs", "a/b.rs", true),
            ("src", "a/src/b/c.rs", true),
            ("src/", "a/src/b/c.rs", true),
            ("src", "a/other/c.rs", false),
            ("a/src", "one/a/src/b.rs", true),
            ("/src", "a/src/b.rs", false),
            ("./src", "src/b.rs", true),
            ("!tests", "a/tests/b.rs", false),
            ("!tests", "a/src/b.rs", true),
            ("! tests, *.rs", "tests/b.rs", false),
            ("*.{rs,md}, !c.md", "a/b.md", true),
        ] {
            assert_eq!(includes(text, path), expected, "{text:?} for {path}");
        }
    }

    #[test]
    fn marks_cover_whole_characters() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("utf8.txt"), "a \u{e9}c \u{e9}\n").unwrap();
        let options = SearchOptions {
            query: r"(?-u:\xA9)|c".into(),
            regex: true,
            ..SearchOptions::default()
        };
        let (files, ..) = run(job(folder.path(), options));
        assert_eq!(files[0].matches, 3);
        assert_eq!(
            lines(&files[0]),
            [(1, "a \u{e9}c \u{e9}", vec!["\u{e9}", "c", "\u{e9}"])]
        );
    }

    #[test]
    fn a_replacement_expands_the_groups_of_every_match() {
        let folder = tempfile::tempdir().unwrap();
        let source = "\u{c9}10 outside\u{c9}12\r\n\u{e9}20 \u{c9}30\r\n";
        fs::write(folder.path().join("source"), source).unwrap();
        let query = "(?<letter>\u{e9})([0-9]+)";
        let mut job = replacing(folder.path(), query, "$2-${letter}".into());
        job.options.whole_word = true;
        let (files, limit, _) = run(job);
        assert_eq!((limit, files[0].matches), (None, 3));
        let replaced = files[0].replaced.as_ref().unwrap();
        assert_eq!(&*replaced.before, source);
        let parts = replaced.parts.iter();
        let parts: Vec<_> = parts
            .map(|part| (part.row, &source[part.range.clone()], &*part.text))
            .collect();
        assert_eq!(
            parts,
            [
                (0, "\u{c9}10", "10-\u{c9}"),
                (1, "\u{e9}20", "20-\u{e9}"),
                (1, "\u{c9}30", "30-\u{c9}"),
            ]
        );
        let marks = files[0].lines[1].marks();
        assert_eq!(marks[1].replacement.as_deref(), Some("30-\u{c9}"));
    }

    #[test]
    fn a_replacement_refuses_parts_of_characters_and_too_much_text() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("source");
        fs::write(&path, "\u{e9}").unwrap();
        let (files, limit, _) = run(replacing(folder.path(), r"(?-u:\xA9)", "x".into()));
        assert_eq!((files.len(), limit), (0, Some(Limit::Utf8)));

        fs::write(path, "x".repeat(64 * 1024)).unwrap();
        let (files, limit, _) = run(replacing(folder.path(), "(.+)", "$1".repeat(1_024)));
        assert_eq!((files.len(), limit), (0, Some(Limit::Memory)));
    }

    #[test]
    fn a_search_ends_at_the_line_that_is_one_too_many() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("lines"), "a a\n".repeat(LINE_LIMIT + 2)).unwrap();
        let (files, limit, _) = run(replacing(folder.path(), "a", "b".into()));
        assert_eq!(limit, Some(Limit::Lines));
        assert_eq!(files[0].lines.len(), LINE_LIMIT);
        let replaced = files[0].replaced.as_ref().unwrap();
        assert_eq!(replaced.parts.len(), 2 * LINE_LIMIT);
    }

    #[test]
    fn a_longer_search_shows_its_progress() {
        let project = job(Path::new("/project"), SearchOptions::default())
            .projects
            .remove(0)
            .project;
        let mut shown = Vec::new();
        let mut output = Output::new(|update| {
            if let Update::Files(files) = update {
                shown.push(files.len());
            }
        });
        let path = Path::new("/project/file");
        for with_match in [false, false, true, false] {
            let line = FoundLine::new(0, "text", Vec::new());
            let hits = Hits {
                lines: Vec::from_iter(with_match.then_some(line)),
                ..Hits::default()
            };
            output.last = Instant::now() - PROGRESS;
            assert!(!output.file(&project, path, None, FileResult::Hits(hits)));
        }
        assert_eq!(shown, [0, 1]);
    }

    #[test]
    fn cancelled_searches_are_silent_and_wrong_patterns_say_why() {
        let folder = tempfile::tempdir().unwrap();
        let options = |query: &str, files: &str| SearchOptions {
            query: query.into(),
            files: files.into(),
            regex: true,
            ..SearchOptions::default()
        };
        let cancelled = job(folder.path(), options("match", ""));
        cancelled.cancelled.store(true, Relaxed);
        cancelled.run(|_| panic!("a cancelled search says nothing"));
        for (query, files, expected) in [
            ("(a", "", "Regular expression: unclosed group"),
            ("a", "*.{rs", "Files to search: unclosed alternate group"),
            (&*"a".repeat(FIELD_BYTES + 1), "", "The text is too long"),
        ] {
            let mut messages = Vec::new();
            job(folder.path(), options(query, files)).run(|update| match update {
                Update::Error(error) => messages.push(error),
                _ => panic!("nothing is searched"),
            });
            assert!(messages[0].starts_with(expected), "{messages:?}");
            assert!(!messages[0].contains('\n'));
        }
    }
}
