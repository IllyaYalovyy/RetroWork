//! Searches the files of projects and the texts of open documents, beside the files.
//! A search ends at fixed limits.

use crate::catalog;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, select, tick};
use grep_matcher::{Captures, LineTerminator, Match, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkFinish, SinkMatch};
use ignore::overrides::{Override, OverrideBuilder};
use retrowork_editor::{MAX_SOURCE_BYTES, found::FoundLine};
use retrowork_host::{
    RawPath,
    files::{
        Files, Kind,
        walk::{self, Walk},
    },
    place::Place,
    work::{Link, Lost, Work},
};
use retrowork_platform::{
    CodeMark, EditorText,
    document_file::{FileError, SearchFileVersion},
    text_search::expand_captures,
    workspace_edit::ScannedFile,
};
use retrowork_projects::OpenProject;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread::{self, Scope as Threads},
    time::Duration,
};

/// Most lines that are listed.
pub(crate) const LINE_LIMIT: usize = 1_000;
/// Most matches that are marked in one line.
const MARK_LIMIT: usize = 1_000;
/// Most bytes of files and new texts that wait for a replacement.
const REPLACED_BYTES: usize = 32 * 1024 * 1024;
/// Most bytes in each of the texts that the user types.
pub(crate) const FIELD_BYTES: usize = 4_096;
/// A search begins once nothing else was asked for during this time.
const PAUSE: Duration = Duration::from_millis(80);
/// How often a search that goes on shows what it found. Shorter ones show it at
/// their end.
const PROGRESS: Duration = Duration::from_millis(250);
/// How many threads search the files that another one finds.
const THREADS: usize = 4;
/// Most files that wait for one of them.
const WAITING: usize = 256;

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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Part {
    /// The number of its line, counted from 0.
    pub row: usize,
    pub range: Range<usize>,
    pub text: String,
}

/// What a replacement in a file needs.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Replaced {
    /// The folder of the project that has the file.
    pub root: PathBuf,
    pub path: RawPath,
    pub source: ReplacementSource,
    /// The parts to replace, in their order.
    pub parts: Vec<Part>,
}

/// The text that was searched.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum ReplacementSource {
    /// That of an open document, which the window has, and what is known of its file.
    Open(Result<SearchFileVersion, String>),
    Closed(Box<ScannedFile>),
}

/// The lines of a file that match.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FileHits {
    /// The folder of the project that has the file.
    pub root: PathBuf,
    pub path: RawPath,
    pub is_generated: bool,
    pub lines: Vec<FoundLine>,
    pub matches: usize,
}

/// A project to search.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Job {
    pub options: SearchOptions,
    pub projects: Vec<ProjectScan>,
    /// The files of all open documents, whose texts are searched in their place. Those
    /// texts are here that the work does not have yet.
    pub open: BTreeMap<RawPath, Option<EditorText>>,
    /// The text to replace every match with.
    pub replacement: Option<String>,
}

/// Why a search ended before it was through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Limit {
    /// There are more lines with matches than are listed.
    Lines,
    /// The files with matches are too large to replace all of them at once.
    Memory,
    /// A match starts or ends within a character.
    Utf8,
}

/// How many files were not searched, and why. Binary files are not counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Skipped {
    pub oversized: usize,
    pub unreadable: usize,
}

/// Searches texts as often as the window asks, until it ends this.
///
/// The texts of open documents stay here from one search to the next, and so does what
/// was found to replace.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SearchTexts;

/// What [`SearchTexts`] is asked for. Each of these ends a search that goes on.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Order {
    /// Searches. What comes of it is told with this number.
    Search(u64, Box<Job>),
    /// Does nothing more.
    Stop,
    /// Gives what the last search has to replace, except in these lines.
    Give(BTreeMap<RawPath, Vec<usize>>),
}

/// What [`SearchTexts`] tells about a search.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Update {
    /// More files with matches, in no order. There may be none in the first one of
    /// a search that takes longer.
    Files(Vec<FileHits>),
    Done(Option<Limit>, Skipped),
    /// What is wrong with the texts that the user typed.
    Error(String),
    /// What [`Order::Give`] asked for, by the paths of the files.
    Given(Vec<Replaced>),
}

impl Work for SearchTexts {
    const NAME: &'static str = "search texts";
    type Request = Order;
    /// Something about the search with this number.
    type Event = (u64, Update);
    /// Why nothing is searched any more.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Order, (u64, Update)>) -> Self::Answer {
        let mut desk = Desk {
            files: place.files(),
            link,
            wanted: None,
            texts: BTreeMap::new(),
            found: Vec::new(),
            number: 0,
        };
        let mut next = None;
        loop {
            let order = match next.take() {
                Some(order) => Ok(order),
                None if desk.wanted.is_some() => link.requests().recv_timeout(PAUSE),
                None => link.requests().recv().map_err(RecvTimeoutError::from),
            };
            match order {
                Ok(order) => desk.take(order),
                Err(RecvTimeoutError::Timeout) => next = desk.search(),
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// What a [`SearchTexts`] has at hand.
struct Desk<'a> {
    files: &'a Files,
    link: &'a Link<Order, (u64, Update)>,
    /// The search that comes next.
    wanted: Option<(u64, Box<Job>)>,
    texts: Texts,
    /// What the last search has to replace, and its number.
    found: Vec<Replaced>,
    number: u64,
}

/// The texts of the open documents.
type Texts = BTreeMap<RawPath, EditorText>;

impl Desk<'_> {
    fn take(&mut self, order: Order) {
        match order {
            Order::Search(number, mut job) => {
                let open = std::mem::take(&mut job.open);
                self.texts.retain(|path, _| open.contains_key(path));
                let new = open.into_iter();
                (self.texts).extend(new.filter_map(|(path, text)| Some((path, text?))));
                self.wanted = Some((number, job));
            }
            Order::Stop => self.wanted = None,
            Order::Give(without) => {
                let mut files = std::mem::take(&mut self.found);
                for file in &mut files {
                    if let Some(rows) = without.get(&file.path) {
                        file.parts.retain(|part| !rows.contains(&part.row));
                    }
                }
                files.retain(|file| !file.parts.is_empty());
                files.sort_by(|a, b| a.path.cmp(&b.path));
                self.link.tell((self.number, Update::Given(files)));
            }
        }
    }

    /// Does the search that is wanted. Returns the order that ended it, if one did.
    fn search(&mut self) -> Option<Order> {
        let (number, job) = self.wanted.take()?;
        self.number = number;
        self.found.clear();
        let tell = |update| {
            self.link.tell((number, update));
        };
        match job.run(self.files, &self.texts, self.link.requests(), tell) {
            Ok(found) => self.found = found,
            Err(order) => return Some(order),
        }
        None
    }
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
    /// It has no match or is no text, or the search was cancelled.
    Nothing,
    Oversized,
    Unreadable,
    Limit(Limit),
}

#[derive(Default)]
struct Hits {
    lines: Vec<FoundLine>,
    matches: usize,
    /// The parts to replace, and the text with its size in bytes.
    parts: Vec<Part>,
    source: Option<(ReplacementSource, usize)>,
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

/// Searches `text` with a `pattern`. What is found is no longer needed once `cancelled`
/// says so.
fn search_text(
    searcher: &mut Searcher,
    pattern: &Pattern,
    text: &str,
    replacement: Option<&str>,
    cancelled: &dyn Fn() -> bool,
) -> FileResult {
    let mut matches = Matches {
        pattern,
        hits: Hits::default(),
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
    } else if matches.hits.lines.is_empty() {
        FileResult::Nothing
    } else {
        FileResult::Hits(matches.hits)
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
                self.hits.parts.push(Part {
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

/// Something to search.
struct Source<'a> {
    project: &'a OpenProject,
    path: PathBuf,
    /// The text of the open document. The file is read without one.
    text: Option<&'a EditorText>,
}

/// What became of a file or a folder of a project.
struct Searched<'a> {
    project: &'a OpenProject,
    path: PathBuf,
    result: FileResult,
}

/// Collects the files with matches until a limit is reached.
struct Output<F> {
    publish: F,
    pending: Vec<FileHits>,
    /// What is to be replaced in the files that were shown or are pending.
    replaced: Vec<Replaced>,
    skipped: Skipped,
    lines: usize,
    bytes: usize,
    limit: Option<Limit>,
    /// Whether anything was shown.
    has_shown: bool,
}

impl<F: FnMut(Update)> Output<F> {
    fn new(publish: F) -> Self {
        Self {
            publish,
            pending: Vec::new(),
            replaced: Vec::new(),
            skipped: Skipped::default(),
            lines: 0,
            bytes: 0,
            limit: None,
            has_shown: false,
        }
    }

    /// Shows what is new. The first time that is also shown if it is nothing, which says
    /// that a search takes longer.
    fn show(&mut self) {
        if !self.pending.is_empty() || !self.has_shown {
            (self.publish)(Update::Files(std::mem::take(&mut self.pending)));
            self.has_shown = true;
        }
    }

    /// Takes what became of a file, and says whether a limit is reached.
    fn take(&mut self, searched: Searched<'_>) -> bool {
        let Searched {
            project,
            path,
            result,
        } = searched;
        match result {
            FileResult::Hits(hits) => self.push(project, path, hits),
            FileResult::Nothing => {}
            FileResult::Oversized => self.skipped.oversized += 1,
            FileResult::Unreadable => self.skipped.unreadable += 1,
            FileResult::Limit(limit) => self.limit = Some(limit),
        }
        self.limit.is_some()
    }

    fn push(&mut self, project: &OpenProject, path: PathBuf, mut hits: Hits) {
        if let Some((_, size)) = &hits.source {
            let texts: usize = hits.parts.iter().map(|part| part.text.len()).sum();
            self.bytes += size + texts;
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
        let (root, path) = (project.root.clone(), RawPath::from(path));
        if let Some((source, _)) = hits.source {
            self.replaced.push(Replaced {
                root: root.clone(),
                path: path.clone(),
                source,
                parts: hits.parts,
            });
        }
        self.pending.push(FileHits {
            root,
            path,
            is_generated,
            lines: hits.lines,
            matches: hits.matches,
        });
    }

    /// Shows the rest and how the search ended. Returns what is to be replaced.
    fn finish(mut self) -> Vec<Replaced> {
        if !self.pending.is_empty() {
            self.show();
        }
        (self.publish)(Update::Done(self.limit, self.skipped));
        self.replaced
    }
}

impl Hits {
    /// Leaves out what is behind the first `lines` lines.
    fn keep(&mut self, lines: usize) {
        self.lines.truncate(lines);
        let last = self.lines.last().map(FoundLine::row);
        self.parts.retain(|part| Some(part.row) <= last);
    }
}

impl Job {
    /// Searches each project once, and tells `publish` what it found and how it ended.
    /// Returns what is to be replaced. An order ends it at once: that is the error then,
    /// and nothing more is told.
    fn run(
        &self,
        files: &Files,
        texts: &Texts,
        orders: &Receiver<Order>,
        mut publish: impl FnMut(Update),
    ) -> Result<Vec<Replaced>, Order> {
        let pattern = match Pattern::new(&self.options) {
            Ok(pattern) => pattern,
            Err(error) => {
                publish(Update::Error(error));
                return Ok(Vec::new());
            }
        };
        let search = Search {
            files,
            texts,
            job: self,
            pattern,
            is_over: AtomicBool::new(false),
        };
        let mut output = Output::new(&mut publish);
        let ended = thread::scope(|threads| {
            // Threads that still have something to tell go on once nobody takes it.
            let ended = (search.start(threads)).map(|results| output.collect(&results, orders));
            search.is_over.store(true, Relaxed);
            ended
        });
        match ended {
            Ok(None) => Ok(output.finish()),
            Ok(Some(order)) => Err(order),
            Err(error) => {
                drop(output);
                publish(Update::Error(format!("Cannot start the search: {error}")));
                Ok(Vec::new())
            }
        }
    }
}

impl<F: FnMut(Update)> Output<F> {
    /// Takes the results until there are no more, a limit is reached or an order comes,
    /// which it returns.
    fn collect(
        &mut self,
        results: &Receiver<Searched<'_>>,
        orders: &Receiver<Order>,
    ) -> Option<Order> {
        let progress = tick(PROGRESS);
        loop {
            select! {
                recv(results) -> searched => {
                    if searched.map_or(true, |searched| self.take(searched)) {
                        return None;
                    }
                }
                recv(orders) -> order => return order.ok(),
                recv(progress) -> _ => self.show(),
            }
        }
    }
}

/// A search that goes on.
struct Search<'a> {
    files: &'a Files,
    texts: &'a Texts,
    job: &'a Job,
    pattern: Pattern,
    /// Whether nothing more is needed.
    is_over: AtomicBool,
}

impl Search<'_> {
    fn is_over(&self) -> bool {
        self.is_over.load(Relaxed)
    }

    /// Starts the threads that search. The channel closes at their end. They end early
    /// when it is dropped.
    fn start<'scope>(
        &'scope self,
        threads: &'scope Threads<'scope, '_>,
    ) -> io::Result<Receiver<Searched<'scope>>> {
        let (source, sources) = bounded(WAITING);
        let (result, results) = bounded(WAITING);
        let thread = || thread::Builder::new().name(SearchTexts::NAME.into());
        for _ in 0..THREADS {
            let (sources, result) = (sources.clone(), result.clone());
            thread().spawn_scoped(threads, move || self.search(&sources, &result))?;
        }
        let projects = self.job.projects.iter();
        let find = move || {
            let mut projects = projects;
            projects.try_for_each(|project| self.find(project, &source, &result))
        };
        thread().spawn_scoped(threads, find)?;
        Ok(results)
    }

    /// Finds what is to be searched in `project`. Returns nothing once that is not needed
    /// any more.
    fn find<'a>(
        &'a self,
        project: &'a ProjectScan,
        find: &Sender<Source<'a>>,
        tell: &Sender<Searched<'a>>,
    ) -> Option<()> {
        let (scan, project) = (project, &project.project);
        let root = &project.root;
        let others = self.job.projects.iter().map(|scan| &scan.project.root);
        let inside: Vec<_> = others
            .filter(|other| *other != root && other.starts_with(root))
            .collect();
        let extra = self.pattern.extra;
        let is_included =
            |path: &Path| (path.strip_prefix(root)).is_ok_and(|path| self.pattern.includes(path));
        let is_permitted =
            |path: &Path| (path.strip_prefix(root)).is_ok_and(|path| scan.permits(path, extra));
        let is_open_only = self.job.options.scope == Scope::OpenFiles;
        if !is_open_only {
            let walk = Walk::new(self.files, root)
                .only(|found| !inside.contains(&&found.path) && is_permitted(&found.path));
            for found in walk {
                if self.is_over() {
                    return None;
                }
                match found {
                    Ok(found) => {
                        let path = found.path.as_path();
                        let is_open = self.texts.contains_key(path);
                        if found.kind == Kind::File && !is_open && is_included(path) {
                            let (path, text) = (found.path, None);
                            find.send(Source {
                                project,
                                path,
                                text,
                            })
                            .ok()?;
                        }
                    }
                    Err(unread) => {
                        let (path, result) = (unread.path, FileResult::Unreadable);
                        tell.send(Searched {
                            project,
                            path,
                            result,
                        })
                        .ok()?;
                    }
                }
            }
        }
        // Open documents are searched as they are, also when their file is gone.
        for (path, text) in self.texts {
            let path: &Path = path;
            let is_wanted = path.starts_with(root)
                && !inside.iter().any(|other| path.starts_with(other))
                && is_included(path)
                && (is_open_only
                    || (is_permitted(path) && !walk::is_left_out(self.files, root, path, false)));
            if is_wanted {
                let (path, text) = (path.to_owned(), Some(text));
                find.send(Source {
                    project,
                    path,
                    text,
                })
                .ok()?;
            }
        }
        Some(())
    }

    /// Searches one source after the other, and tells what is worth it.
    fn search<'a>(&'a self, sources: &Receiver<Source<'a>>, tell: &Sender<Searched<'a>>) {
        let mut searcher = searcher();
        let mut bytes = Vec::new();
        for Source {
            project,
            path,
            text,
        } in sources
        {
            let result = self.search_source(&mut searcher, &mut bytes, &path, text);
            if self.is_over() {
                return;
            }
            let is_nothing = matches!(result, FileResult::Nothing);
            if !is_nothing
                && tell
                    .send(Searched {
                        project,
                        path,
                        result,
                    })
                    .is_err()
            {
                return;
            }
        }
    }

    /// Searches the open `text` or the file at `path`, for which there is room in `bytes`.
    fn search_source(
        &self,
        searcher: &mut Searcher,
        bytes: &mut Vec<u8>,
        path: &Path,
        text: Option<&EditorText>,
    ) -> FileResult {
        if path.to_str().is_none() {
            // The editor's document keys require UTF-8 path names.
            return FileResult::Unreadable;
        }
        let replacement = self.job.replacement.as_deref();
        let is_over = || self.is_over();
        let mut search = |text: &str, source: Option<ReplacementSource>| match search_text(
            searcher,
            &self.pattern,
            text,
            replacement,
            &is_over,
        ) {
            FileResult::Hits(hits) => FileResult::Hits(Hits {
                source: source.map(|source| (source, text.len())),
                ..hits
            }),
            result => result,
        };
        if let Some(text) = text {
            if text.len() > MAX_SOURCE_BYTES as usize {
                return FileResult::Oversized;
            }
            let source = replacement.map(|_| {
                let version = SearchFileVersion::capture(self.files, path);
                ReplacementSource::Open(version.map_err(|error| error.to_string()))
            });
            return search(&text.to_string(), source);
        }
        if replacement.is_none() {
            // Most of the time goes into thousands of files, so nothing else is asked of them.
            let read = self.files.read_into(path, MAX_SOURCE_BYTES, bytes);
            return match read.map(|()| str::from_utf8(bytes)) {
                Ok(Ok(text)) => search(text, None),
                Ok(Err(_)) => FileResult::Nothing,
                Err(error) if error.kind() == io::ErrorKind::FileTooLarge => FileResult::Oversized,
                Err(_) => FileResult::Unreadable,
            };
        }
        match ScannedFile::read(self.files, path, MAX_SOURCE_BYTES) {
            Ok(file) => search(
                &file.text(),
                Some(ReplacementSource::Closed(Box::new(file))),
            ),
            Err(FileError::TooLarge(_)) => FileResult::Oversized,
            Err(FileError::InvalidUtf8) => FileResult::Nothing,
            Err(_) => FileResult::Unreadable,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::never;
    use retrowork_host::{
        files::{Access, Guarded, Memory},
        work::{Told, Works},
    };
    use std::sync::{Arc, mpsc};

    const ROOT: &str = "/project";

    /// The path of a file of the project.
    fn path(name: &str) -> PathBuf {
        Path::new(ROOT).join(name)
    }

    /// A project with these files.
    fn project(texts: &[(&str, &str)]) -> Files {
        let files: Files = Arc::new(Memory::new());
        for (name, text) in texts {
            let path = path(name);
            files.create_dir_all(path.parent().unwrap()).unwrap();
            files.write(&path, text.as_bytes()).unwrap();
        }
        files
    }

    fn job(options: SearchOptions) -> Job {
        Job {
            options,
            projects: vec![ProjectScan {
                project: OpenProject {
                    dependencies: Vec::new(),
                    name: "project".into(),
                    root: ROOT.into(),
                    generated: vec!["generated".into()],
                },
                libraries: vec!["custom-deps".into()],
            }],
            open: BTreeMap::new(),
            replacement: None,
        }
    }

    fn finding(query: &str) -> Job {
        job(SearchOptions {
            query: query.into(),
            regex: true,
            ..SearchOptions::default()
        })
    }

    fn replacing(query: &str, replacement: String) -> Job {
        Job {
            replacement: Some(replacement),
            ..finding(query)
        }
    }

    /// What came of a job.
    #[derive(Default)]
    struct Outcome {
        /// By path.
        files: Vec<FileHits>,
        replaced: Vec<Replaced>,
        limit: Option<Limit>,
        skipped: Skipped,
    }

    fn run(files: &Files, job: &Job) -> Outcome {
        let mut outcome = Outcome::default();
        let mut ends = 0;
        let replaced = job.run(files, &Texts::new(), &never(), |update| match update {
            Update::Files(more) => outcome.files.extend(more),
            Update::Done(limit, skipped) => {
                (outcome.limit, outcome.skipped) = (limit, skipped);
                ends += 1;
            }
            update => panic!("not expected: {update:?}"),
        });
        assert_eq!(ends, 1);
        outcome.replaced = replaced.unwrap();
        outcome.files.sort_by(|a, b| a.path.cmp(&b.path));
        outcome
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
        let files = project(&[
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
        ]);
        let mut binary = b"name.name\n".to_vec();
        binary.extend(b"unmatched\n".repeat(20_000));
        binary.push(0);
        files.write(&path("bin.rs"), &binary).unwrap();
        files.write(&path("bad-encoding.rs"), &[0xff]).unwrap();
        let large = vec![b' '; MAX_SOURCE_BYTES as usize + 1];
        files.write(&path("large.rs"), &large).unwrap();

        let options = SearchOptions {
            query: "name.name".into(),
            files: "*.rs, !exclude.rs".into(),
            case_sensitive: true,
            whole_word: true,
            ..SearchOptions::default()
        };
        let found = run(&files, &job(options.clone()));
        let skipped = Skipped {
            oversized: 1,
            unreadable: 0,
        };
        assert_eq!((found.limit, found.skipped), (None, skipped));
        assert_eq!(found.files.len(), 1);
        let file = &found.files[0];
        assert_eq!(*file.path, *path("src/regular.rs"));
        assert_eq!((file.is_generated, file.matches), (false, 2));
        assert_eq!(
            lines(file),
            [
                (1, "Name.name name.name name.namex", vec!["name.name"]),
                (3, "\u{e9} name.name", vec!["name.name"]),
            ]
        );

        let options = SearchOptions {
            include_generated: true,
            ..options
        };
        let found = run(&files, &job(options));
        let files = found.files.iter().map(|file| {
            let path = file.path.strip_prefix(ROOT).unwrap();
            (path.to_str().unwrap(), file.is_generated)
        });
        assert_eq!(
            files.collect::<Vec<_>>(),
            [
                ("custom-deps/library.rs", false),
                ("generated/schema.rs", true),
                ("src/regular.rs", false),
                ("vendor/library.rs", false),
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
        let files = project(&[("utf8.txt", "a \u{e9}c \u{e9}\n")]);
        let found = run(&files, &finding(r"(?-u:\xA9)|c"));
        assert_eq!(found.files[0].matches, 3);
        assert_eq!(
            lines(&found.files[0]),
            [(1, "a \u{e9}c \u{e9}", vec!["\u{e9}", "c", "\u{e9}"])]
        );
    }

    #[test]
    fn a_replacement_expands_the_groups_of_every_match() {
        let source = "\u{c9}10 outside\u{c9}12\r\n\u{e9}20 \u{c9}30\r\n";
        let query = "(?<letter>\u{e9})([0-9]+)";
        let mut job = replacing(query, "$2-${letter}".into());
        job.options.whole_word = true;
        let found = run(&project(&[("source", source)]), &job);
        assert_eq!((found.limit, found.files[0].matches), (None, 3));
        let ReplacementSource::Closed(file) = &found.replaced[0].source else {
            panic!("the file is not open");
        };
        assert_eq!(&*file.text(), source);
        let parts = found.replaced[0].parts.iter();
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
        let marks = found.files[0].lines[1].marks();
        assert_eq!(marks[1].replacement.as_deref(), Some("30-\u{c9}"));
    }

    #[test]
    fn a_replacement_refuses_parts_of_characters_and_too_much_text() {
        let files = project(&[("source", "\u{e9}")]);
        let found = run(&files, &replacing(r"(?-u:\xA9)", "x".into()));
        assert_eq!((found.files.len(), found.limit), (0, Some(Limit::Utf8)));

        let files = project(&[("source", &"x".repeat(64 * 1024))]);
        let found = run(&files, &replacing("(.+)", "$1".repeat(1_024)));
        assert_eq!((found.files.len(), found.limit), (0, Some(Limit::Memory)));
    }

    #[test]
    fn a_search_ends_at_the_line_that_is_one_too_many() {
        let files = project(&[("lines", &"a a\n".repeat(LINE_LIMIT + 2))]);
        let found = run(&files, &replacing("a", "b".into()));
        assert_eq!(found.limit, Some(Limit::Lines));
        assert_eq!(found.files[0].lines.len(), LINE_LIMIT);
        assert_eq!(found.replaced[0].parts.len(), 2 * LINE_LIMIT);
    }

    #[test]
    fn a_longer_search_shows_its_progress() {
        let project = job(SearchOptions::default()).projects.remove(0).project;
        let mut shown = Vec::new();
        let mut output = Output::new(|update| match update {
            Update::Files(files) => shown.push(Some(files.len())),
            _ => shown.push(None),
        });
        for with_match in [false, false, true, false, true] {
            if with_match {
                let hits = Hits {
                    lines: vec![FoundLine::new(0, "text", Vec::new())],
                    ..Hits::default()
                };
                assert!(!output.take(Searched {
                    project: &project,
                    path: path("file"),
                    result: FileResult::Hits(hits),
                }));
            }
            output.show();
        }
        assert!(output.finish().is_empty());
        assert_eq!(shown, [Some(0), Some(1), Some(1), None]);
    }

    #[test]
    fn a_folder_that_cannot_be_read_counts_as_a_file_that_cannot() {
        let files = project(&[("a/one.rs", "text"), ("b/two.rs", "text")]);
        let closed = path("b");
        let guard = Guarded::new(files, move |access, path| {
            let is_closed = access == Access::Read && path == closed;
            (!is_closed)
                .then_some(())
                .ok_or(io::ErrorKind::PermissionDenied.into())
        });
        let found = run(&(Arc::new(guard) as Files), &finding("text"));
        assert_eq!((found.files.len(), found.skipped.unreadable), (1, 1));
    }

    #[test]
    fn wrong_patterns_say_why() {
        let files = project(&[]);
        for (query, chosen, expected) in [
            ("(a", "", "Regular expression: unclosed group"),
            ("a", "*.{rs", "Files to search: unclosed alternate group"),
            (&*"a".repeat(FIELD_BYTES + 1), "", "The text is too long"),
        ] {
            let mut job = finding(query);
            job.options.files = chosen.into();
            let mut messages = Vec::new();
            let run = job.run(&files, &Texts::new(), &never(), |update| match update {
                Update::Error(error) => messages.push(error),
                _ => panic!("nothing is searched"),
            });
            assert!(run.is_ok_and(|replaced| replaced.is_empty()));
            assert_eq!(messages.len(), 1);
            assert!(messages[0].starts_with(expected), "{messages:?}");
            assert!(!messages[0].contains('\n'));
        }
    }

    /// The work as a window has it.
    struct Started {
        place: Place,
        send: Box<dyn Fn(Order) -> bool>,
        told: mpsc::Receiver<Told<(u64, Update), Result<(), String>>>,
    }

    impl Started {
        fn new(files: Files) -> Self {
            let mut works = Works::default();
            works.add::<SearchTexts>();
            let place = Place::without_programs(files, works);
            let (tell, told) = mpsc::channel();
            let tell = move |news| tell.send(news).is_ok();
            let handle = place.start(SearchTexts, Arc::new(tell)).unwrap();
            Self {
                place,
                send: Box::new(move |order| handle.send(order)),
                told,
            }
        }

        fn search(&self, number: u64, job: Job) {
            assert!((self.send)(Order::Search(number, Box::new(job))));
        }

        fn next(&self) -> (u64, Update) {
            match self.told.recv_timeout(Duration::from_secs(20)).unwrap() {
                Told::Event(event) => event,
                Told::Ended(ended) => panic!("ended with {ended:?}"),
            }
        }

        /// The files of the next search to end and its number, with how many lines
        /// each of them has.
        fn found(&self) -> (u64, BTreeMap<PathBuf, usize>) {
            let mut found = BTreeMap::new();
            loop {
                match self.next() {
                    (_, Update::Files(files)) => {
                        let files = files.into_iter();
                        found.extend(files.map(|file| (file.path.into(), file.lines.len())));
                    }
                    (number, Update::Done(..)) => return (number, found),
                    (_, update) => panic!("not expected: {update:?}"),
                }
            }
        }
    }

    #[test]
    fn only_the_last_of_quick_searches_is_done_and_open_texts_arrive_once() {
        let search = Started::new(project(&[("open.rs", "old"), ("closed.rs", "old")]));
        let open = |text: Option<&str>| {
            let text = text.map(|text| EditorText(text.into()));
            BTreeMap::from([(path("open.rs").into(), text)])
        };
        let with = |query: &str, open| Job {
            open,
            ..finding(query)
        };
        search.search(1, with("old", open(Some("new\nnew\n"))));
        search.search(2, with("new", open(None)));
        let changed = BTreeMap::from([(path("open.rs"), 2)]);
        assert_eq!(search.found(), (2, changed));
        // The file counts again once its document is closed.
        search.search(3, with("old", BTreeMap::new()));
        let files = ["closed.rs", "open.rs"].map(|name| (path(name), 1));
        assert_eq!(search.found(), (3, files.into()));
    }

    #[test]
    fn a_search_that_was_stopped_says_nothing_more() {
        let guard = Guarded::new(project(&[("one.rs", "text")]), |_, _| Ok(()));
        let held = guard.pause(|_, held| held == path("one.rs"));
        let search = Started::new(Arc::new(guard));
        search.search(1, finding("text"));
        held.wait(Duration::from_secs(20));
        assert!((search.send)(Order::Stop));
        // It says that it takes longer until it knows.
        let mut told = Vec::new();
        while let Ok(news) = search.told.recv_timeout(4 * PROGRESS) {
            told.push(news);
        }
        assert!(told.len() <= 1, "{told:?}");
        drop(held);
        search.search(2, finding("text"));
        let file = BTreeMap::from([(path("one.rs"), 1)]);
        assert_eq!(search.found(), (2, file));
    }

    #[test]
    fn what_is_given_leaves_out_lines_and_is_given_once() {
        let files = project(&[("one.rs", "a\na\n"), ("two.rs", "a\n"), ("three.rs", "a")]);
        let search = Started::new(files);
        let mut job = replacing("a", "b".into());
        let text = EditorText("a\n\na\n".into());
        job.open = BTreeMap::from([(path("three.rs").into(), Some(text))]);
        search.search(7, job);
        assert_eq!(search.found().0, 7);
        let give = || {
            let without = [("one.rs", vec![0]), ("two.rs", vec![0])];
            let without = without.map(|(name, rows)| (path(name).into(), rows));
            assert!((search.send)(Order::Give(without.into())));
            match search.next() {
                (7, Update::Given(files)) => files,
                other => panic!("not given: {other:?}"),
            }
        };
        let given = give();
        let rows = given.iter().map(|file| {
            let is_open = matches!(file.source, ReplacementSource::Open(Ok(_)));
            let rows: Vec<_> = file.parts.iter().map(|part| part.row).collect();
            (&*file.path, is_open, rows)
        });
        let expected = [
            (&*path("one.rs"), false, vec![1]),
            (&*path("three.rs"), true, vec![0, 2]),
        ];
        assert_eq!(rows.collect::<Vec<_>>(), expected);
        assert!(give().is_empty());
    }

    #[test]
    fn a_search_ends_when_the_window_lets_go_of_it() {
        let files: Vec<_> = (0..2_000).map(|n| format!("{n}.rs")).collect();
        let files: Vec<_> = files.iter().map(|name| (name.as_str(), "text")).collect();
        let search = Started::new(project(&files));
        search.search(1, finding("text"));
        let Started { place, send, .. } = search;
        drop(send);
        assert!(place.close(Duration::from_secs(20)));
    }
}
