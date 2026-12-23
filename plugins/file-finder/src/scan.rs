//! Bounded content scans over the File Finder's project walks.

use crate::{
    catalog,
    project_search::{FIELD_BYTES, FIELD_LIMIT_MESSAGE, SearchOptions},
};
use grep_matcher::{Captures, LineTerminator, Match, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkFinish, SinkMatch};
use ignore::{
    DirEntry, WalkState,
    overrides::{Override, OverrideBuilder},
};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{
    RowKind, TextPoint,
    document_file::{DocumentFile, FileError, SearchFileVersion},
    text_search::expand_captures,
    workspace_edit::ScannedFile,
};
use retrowork_projects::OpenProject;
use ropey::Rope;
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

pub(super) const MATCH_LIMIT: usize = 1_000;
pub(super) const RESULT_BYTES: usize = 2 * 1024 * 1024;
pub(super) const BUFFER_BYTES: usize = 32 * 1024 * 1024;
const PREVIEW_CHARS: usize = 160;
const THREADS: usize = 4;

/// One match location and a bounded excerpt around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Where the match starts.
    pub point: TextPoint,
    /// The matching line, trimmed to a bounded length.
    pub preview: String,
    pub(crate) replacement: Option<Replacement>,
}

/// One exact substitution in the scanned UTF-8 text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replacement {
    pub range: Range<usize>,
    pub text: String,
}

/// Search input retained only while reviewing a replacement.
#[derive(Clone, Debug)]
pub(crate) struct ReplaceFile {
    pub before: Arc<str>,
    pub source: ReplacementSource,
}

#[derive(Clone, Debug)]
pub(crate) enum ReplacementSource {
    Open(Arc<Result<SearchFileVersion, String>>),
    Closed(Arc<ScannedFile>),
}

impl PartialEq for ReplaceFile {
    fn eq(&self, other: &Self) -> bool {
        // Each scan publishes immutable results. Equal text from a later scan
        // has a different baseline even if the display would be identical.
        Arc::ptr_eq(&self.before, &other.before)
    }
}

impl Eq for ReplaceFile {}

/// Matches in one file, in source order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHits {
    /// The root folder of the project's tree the file belongs to.
    pub root: PathBuf,
    /// Name of the project that owns the file.
    pub project: String,
    /// The file's path.
    pub path: PathBuf,
    /// How the project classifies this file.
    pub kind: RowKind,
    /// The matches, in source order.
    pub hits: Vec<Hit>,
    pub(crate) replacement: Option<ReplaceFile>,
}

/// Project policy and a cancellation flag for when its session closes.
pub(super) struct ProjectScan {
    pub project: OpenProject,
    pub libraries: Vec<PathBuf>,
    pub closed: Arc<AtomicBool>,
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

/// Input captured when Search was pressed. Ropes share storage with the editor.
pub(super) struct Job {
    pub options: SearchOptions,
    pub projects: Vec<ProjectScan>,
    pub buffers: HashMap<PathBuf, Option<Rope>>,
    pub cancelled: Arc<AtomicBool>,
    pub replacement: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Limit {
    Matches,
    Memory,
    Utf8,
    Files,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub binary: usize,
    pub oversized: usize,
    pub unreadable: usize,
}

pub(super) enum Update {
    Results(Vec<Arc<FileHits>>, Counts),
    Done(Option<Limit>),
    Error(String),
}

struct Pattern {
    matcher: RegexMatcher,
    include: Override,
    exclude: Override,
    extra: bool,
    expand: bool,
}

impl Pattern {
    fn new(options: &SearchOptions) -> Result<Self, String> {
        if options.query.is_empty() {
            return Err("Enter text to search for".into());
        }
        if [&options.query, &options.include, &options.exclude]
            .iter()
            .any(|text| text.len() > FIELD_BYTES)
        {
            return Err(FIELD_LIMIT_MESSAGE.into());
        }
        let matcher = RegexMatcherBuilder::new()
            .fixed_strings(!options.regex)
            .case_insensitive(!options.case_sensitive)
            .word(options.whole_word)
            .crlf(true)
            .size_limit(2 * 1024 * 1024)
            .dfa_size_limit(1024 * 1024)
            .build(&options.query)
            .map_err(|error| format!("Search pattern: {error}"))?;
        let globs = |text: &str| -> Result<Override, String> {
            let mut builder = OverrideBuilder::new(".");
            for glob in text
                .split([',', '\n'])
                .map(str::trim)
                .filter(|glob| !glob.is_empty())
            {
                if glob.starts_with('!') {
                    return Err("Put exclusion patterns in Exclude files".into());
                }
                builder
                    .add(glob)
                    .map_err(|error| format!("File glob: {error}"))?;
            }
            builder
                .build()
                .map_err(|error| format!("File globs: {error}"))
        };
        Ok(Self {
            matcher,
            include: globs(&options.include)?,
            exclude: globs(&options.exclude)?,
            extra: options.include_generated,
            expand: options.regex,
        })
    }

    fn includes(&self, path: &Path) -> bool {
        !self.include.matched(path, false).is_ignore()
            && !self.exclude.matched(path, false).is_whitelist()
    }
}

enum FileResult {
    Hits(Vec<Hit>, Option<ReplaceFile>),
    Binary,
    Oversized,
    Unreadable,
    Cancelled,
    ReplacementLimit(Limit),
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
    buffer: Option<&Rope>,
    cancelled: &dyn Fn() -> bool,
    replacement: Option<&str>,
) -> FileResult {
    if path.to_str().is_none() {
        // The editor's document keys require UTF-8 path names.
        return FileResult::Unreadable;
    }
    let snapshot;
    let disk_text;
    let source;
    let text = if let Some(text) = buffer {
        if text.len() > MAX_SOURCE_BYTES as usize {
            return FileResult::Oversized;
        }
        source = replacement.map(|_| {
            ReplacementSource::Open(Arc::new(
                SearchFileVersion::capture(path).map_err(|error| error.to_string()),
            ))
        });
        snapshot = text.to_string();
        snapshot.as_str()
    } else {
        let opened = if replacement.is_some() {
            ScannedFile::read(path, MAX_SOURCE_BYTES)
                .map(|file| (file.text(), Some(ReplacementSource::Closed(Arc::new(file)))))
        } else {
            DocumentFile::open(path, MAX_SOURCE_BYTES).and_then(|file| {
                if file.path() == path {
                    Ok((file.text(), None))
                } else {
                    Err(FileError::Conflict)
                }
            })
        };
        (disk_text, source) = match opened {
            Ok(snapshot) => snapshot,
            Err(FileError::TooLarge(_)) => return FileResult::Oversized,
            Err(FileError::InvalidUtf8) => return FileResult::Binary,
            _ => return FileResult::Unreadable,
        };
        disk_text.as_ref()
    };
    if cancelled() {
        return FileResult::Cancelled;
    }
    let mut lines = Matches {
        pattern,
        hits: Vec::new(),
        binary: false,
        cancelled,
        replacement,
        remaining: RESULT_BYTES.saturating_sub(text.len()),
        limit: None,
    };
    // The buffered reader detects NUL throughout the file, including after its last match.
    let reader = SearchRead {
        bytes: text.as_bytes(),
        cancelled,
    };
    let searched = searcher.search_reader(&pattern.matcher, reader, &mut lines);
    if cancelled() {
        FileResult::Cancelled
    } else if searched.is_err() {
        FileResult::Unreadable
    } else if lines.binary {
        FileResult::Binary
    } else if let Some(limit) = lines.limit {
        FileResult::ReplacementLimit(limit)
    } else {
        let input = source
            .filter(|_| !lines.hits.is_empty())
            .map(|source| ReplaceFile {
                before: match &source {
                    ReplacementSource::Open(_) => Arc::from(text),
                    ReplacementSource::Closed(file) => file.text(),
                },
                source,
            });
        FileResult::Hits(lines.hits, input)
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
    hits: Vec<Hit>,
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
        if self.hits.len() > MATCH_LIMIT || self.limit.is_some() {
            return Ok(true);
        }
        let text = std::str::from_utf8(line.bytes()).map_err(io::Error::other)?;
        let text = text
            .strip_suffix('\n')
            .map_or(text, |line| line.strip_suffix('\r').unwrap_or(line));
        let offset = line.absolute_byte_offset() as usize;
        let number = line.line_number().expect("line numbering is enabled") as usize;
        let mut previous = 0;
        let mut column = 1;
        let matcher = &self.pattern.matcher;
        let mut record = |matched: Match, change: Result<Option<Replacement>, Limit>| {
            let replacement = match change {
                Ok(change) => change,
                Err(limit) => {
                    self.limit = Some(limit);
                    return false;
                }
            };
            // An editor cursor can only land at the start of a character.
            let start = text.floor_char_boundary(matched.start());
            column += text[previous..start].chars().count();
            previous = start;
            self.hits.push(Hit {
                point: TextPoint::new(number, column),
                preview: preview(text, start),
                replacement,
            });
            self.hits.len() <= MATCH_LIMIT
        };
        if let Some(template) = self.replacement {
            let mut captures = matcher.new_captures().map_err(io::Error::other)?;
            matcher.captures_iter(text.as_bytes(), &mut captures, |captures| {
                let matched = captures.as_match();
                let change = replacement(
                    matcher,
                    captures,
                    self.pattern.expand,
                    text,
                    template,
                    offset,
                    &mut self.remaining,
                );
                record(matched, change.map(Some))
            })
        } else {
            matcher.find_iter(text.as_bytes(), |matched| record(matched, Ok(None)))
        }
        .map_err(io::Error::other)?;
        Ok(true)
    }

    fn finish(&mut self, _: &Searcher, stats: &SinkFinish) -> io::Result<()> {
        self.binary = stats.binary_byte_offset().is_some();
        Ok(())
    }
}

fn replacement(
    matcher: &RegexMatcher,
    captures: &impl Captures,
    expand: bool,
    line: &str,
    template: &str,
    offset: usize,
    remaining: &mut usize,
) -> Result<Replacement, Limit> {
    let matched = captures.as_match();
    let start = matched.start();
    let end = matched.end();
    if !line.is_char_boundary(start) || !line.is_char_boundary(end) {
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
    *remaining -= text.len();
    Ok(Replacement {
        range: offset + start..offset + end,
        text,
    })
}

fn preview(line: &str, start: usize) -> String {
    let from = line[..start]
        .char_indices()
        .nth_back(40)
        .map_or(0, |(index, _)| index);
    let mut chars = line[from..].chars();
    let mut preview = String::new();
    if from != 0 {
        preview.push('…');
    }
    preview.extend(
        chars
            .by_ref()
            .take(PREVIEW_CHARS)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

struct Output<F> {
    publish: F,
    pending: Vec<Arc<FileHits>>,
    counts: Counts,
    matches: usize,
    bytes: usize,
    limit: Option<Limit>,
    files: usize,
    last: Option<Instant>,
}

impl<F: FnMut(Update)> Output<F> {
    fn flush(&mut self) {
        (self.publish)(Update::Results(
            std::mem::take(&mut self.pending),
            self.counts,
        ));
        self.last = Some(Instant::now());
    }

    fn file(&mut self, project: &OpenProject, path: &Path, result: FileResult) -> bool {
        match result {
            FileResult::Hits(hits, replacement) if !hits.is_empty() => {
                self.push(project, path, hits, replacement)
            }
            FileResult::Binary => self.counts.binary += 1,
            FileResult::Oversized => self.counts.oversized += 1,
            FileResult::Unreadable => self.counts.unreadable += 1,
            FileResult::Hits(..) if self.pending.is_empty() => return self.limit.is_some(),
            FileResult::Hits(..) => {}
            FileResult::Cancelled => return self.limit.is_some(),
            FileResult::ReplacementLimit(limit) => self.limit = Some(limit),
        }
        if self.pending.len() >= 32
            || self
                .last
                .is_none_or(|time| time.elapsed() >= Duration::from_millis(30))
        {
            self.flush();
        }
        self.limit.is_some()
    }

    fn push(
        &mut self,
        project: &OpenProject,
        path: &Path,
        mut hits: Vec<Hit>,
        replacement: Option<ReplaceFile>,
    ) {
        if replacement.is_some() && self.files == 128 {
            self.limit = Some(Limit::Files);
            return;
        }
        let file_bytes = size_of::<FileHits>()
            + project.root.as_os_str().len()
            + project.name.len()
            + path.as_os_str().len()
            + replacement.as_ref().map_or(0, |input| input.before.len());
        let mut bytes = self.bytes + file_bytes;
        let mut kept = 0;
        for hit in &hits {
            if self.matches == MATCH_LIMIT {
                self.limit = Some(Limit::Matches);
                break;
            }
            let hit_bytes = size_of::<Hit>()
                + hit.preview.capacity()
                + hit
                    .replacement
                    .as_ref()
                    .map_or(0, |change| change.text.capacity());
            if bytes + hit_bytes > RESULT_BYTES {
                self.limit = Some(Limit::Memory);
                break;
            }
            bytes += hit_bytes;
            kept += 1;
            self.matches += 1;
        }
        if kept > 0 {
            self.files += 1;
            self.bytes = bytes;
            hits.truncate(kept);
            hits.shrink_to_fit();
            self.pending.push(Arc::new(FileHits {
                root: project.root.clone(),
                project: project.name.clone(),
                path: path.to_owned(),
                kind: if path
                    .strip_prefix(&project.root)
                    .is_ok_and(|path| project.is_generated(path))
                {
                    RowKind::GeneratedSource
                } else {
                    RowKind::File
                },
                hits,
                replacement,
            }));
        }
    }
}

impl Job {
    /// Scans each project once, publishing bounded batches and one terminal update.
    pub(super) fn run(self, mut publish: impl FnMut(Update) + Send) {
        if self.cancelled.load(Relaxed) {
            return;
        }
        let pattern = match Pattern::new(&self.options) {
            Ok(pattern) => pattern,
            Err(error) => return publish(Update::Error(error)),
        };
        let limited = AtomicBool::new(false);
        let mut output = Mutex::new(Output {
            publish,
            pending: Vec::new(),
            counts: Counts::default(),
            matches: 0,
            bytes: 0,
            limit: None,
            last: None,
            files: 0,
        });
        for project in &self.projects {
            if self.cancelled.load(Relaxed) || limited.load(Relaxed) {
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
            let allows = |path: &Path| {
                !nested.iter().any(|other| path.starts_with(other))
                    && path
                        .strip_prefix(root)
                        .is_ok_and(|relative| project.permits(relative, pattern.extra))
            };
            let cancelled = || {
                self.cancelled.load(Relaxed)
                    || limited.load(Relaxed)
                    || project.closed.load(Relaxed)
            };
            let mut walker = catalog::walk_builder(root);
            // The filter owns its data because the parallel walker runs scoped threads.
            let nested_filter = nested.clone();
            let root_filter = root.clone();
            let policy = ProjectScan {
                project: project.project.clone(),
                libraries: project.libraries.clone(),
                closed: project.closed.clone(),
            };
            let extra = pattern.extra;
            walker.threads(THREADS).filter_entry(move |entry| {
                entry.depth() == 0
                    || (!nested_filter.iter().any(|other| entry.path() == other)
                        && entry
                            .path()
                            .strip_prefix(&root_filter)
                            .is_ok_and(|relative| policy.permits(relative, extra)))
            });
            let process = |entry: Result<DirEntry, ignore::Error>, searcher: &mut Searcher| {
                if cancelled() {
                    return WalkState::Quit;
                }
                let (path, result) = match entry {
                    Ok(entry)
                        if entry.file_type().is_some_and(|kind| kind.is_file())
                            && !self.buffers.contains_key(entry.path())
                            && entry
                                .path()
                                .strip_prefix(root)
                                .is_ok_and(|path| pattern.includes(path)) =>
                    {
                        let result = scan_file(
                            searcher,
                            &pattern,
                            entry.path(),
                            None,
                            &cancelled,
                            self.replacement.as_deref(),
                        );
                        (entry.into_path(), result)
                    }
                    Err(_) => (root.clone(), FileResult::Unreadable),
                    _ => return WalkState::Continue,
                };
                let mut output = output.lock().expect("search result collector");
                if !cancelled() && output.file(&project.project, &path, result) {
                    limited.store(true, Relaxed);
                }
                WalkState::Continue
            };
            if !cancelled() {
                walker.build_parallel().run(|| {
                    let mut searcher = searcher();
                    let process = &process;
                    Box::new(move |entry| process(entry, &mut searcher))
                });
            }
            // Search captured buffers once, even if a backing file disappeared
            // during the walk. The walker never reads those paths from disk.
            let mut searcher = searcher();
            for (path, buffer) in &self.buffers {
                if cancelled() {
                    break;
                }
                if allows(path)
                    && pattern.includes(path.strip_prefix(root).expect("project file"))
                    && !catalog::hidden(root, path, false)
                {
                    let result = buffer.as_ref().map_or(FileResult::Oversized, |buffer| {
                        scan_file(
                            &mut searcher,
                            &pattern,
                            path,
                            Some(buffer),
                            &cancelled,
                            self.replacement.as_deref(),
                        )
                    });
                    if output.get_mut().expect("search result collector").file(
                        &project.project,
                        path,
                        result,
                    ) {
                        limited.store(true, Relaxed);
                    }
                }
            }
        }
        if !self.cancelled.load(Relaxed) {
            let output = output.get_mut().expect("search result collector");
            output.flush();
            (output.publish)(Update::Done(output.limit));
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
                closed: Arc::default(),
            }],
            buffers: HashMap::new(),
            cancelled: Arc::default(),
            replacement: None,
        }
    }

    fn summaries(job: Job) -> (Vec<Arc<FileHits>>, Counts, Option<Limit>) {
        let mut files = Vec::new();
        let mut counts = Counts::default();
        let mut done = None;
        job.run(|update| match update {
            Update::Results(batch, total) => {
                files.extend(batch);
                counts = total;
            }
            Update::Done(limit) => done = Some(limit),
            Update::Error(error) => panic!("{error}"),
        });
        (files, counts, done.expect("terminal result"))
    }

    #[test]
    fn parallel_walk_applies_ignore_globs_and_counts_skips() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        for (name, content) in [
            (".gitignore", "ignored.rs\n"),
            (".ignore", "ignored-too.rs\n"),
            (
                "src/regular.rs",
                "Name.name name.name name.namex\r\né name.name\n",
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
        fs::File::create(root.join("large.rs"))
            .unwrap()
            .set_len(MAX_SOURCE_BYTES + 1)
            .unwrap();

        let options = SearchOptions {
            query: "name.name".into(),
            include: "*.rs".into(),
            exclude: "**/exclude.rs".into(),
            case_sensitive: true,
            whole_word: true,
            ..SearchOptions::default()
        };
        let (files, counts, limit) = summaries(job(root, options.clone()));
        assert_eq!(
            counts,
            Counts {
                binary: 2,
                oversized: 1,
                unreadable: 0
            }
        );
        assert_eq!(limit, None);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, root.join("src/regular.rs"));
        assert_eq!(files[0].kind, RowKind::File);
        assert_eq!(
            files[0]
                .hits
                .iter()
                .map(|hit| hit.point)
                .collect::<Vec<_>>(),
            [TextPoint::new(1, 11), TextPoint::new(2, 3)]
        );
        assert_eq!(files[0].hits[1].preview, "é name.name");

        let (files, _, _) = summaries(job(
            root,
            SearchOptions {
                include_generated: true,
                ..options
            },
        ));
        let mut paths = files
            .iter()
            .map(|file| file.path.strip_prefix(root).unwrap().to_str().unwrap())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                "custom-deps/library.rs",
                "generated/schema.rs",
                "src/regular.rs",
                "vendor/library.rs"
            ]
        );
        assert!(files.iter().any(|file| {
            file.path.ends_with("generated/schema.rs") && file.kind == RowKind::GeneratedSource
        }));
    }

    #[test]
    fn byte_mode_matches_jump_to_the_containing_character() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("utf8.txt"), "a éc é\n").unwrap();
        let options = SearchOptions {
            query: r"(?-u:\xA9)|c".into(),
            regex: true,
            ..SearchOptions::default()
        };
        let (files, counts, _) = summaries(job(folder.path(), options));
        assert_eq!(counts, Counts::default());
        assert_eq!(
            files[0]
                .hits
                .iter()
                .map(|hit| hit.point)
                .collect::<Vec<_>>(),
            [
                TextPoint::new(1, 3),
                TextPoint::new(1, 4),
                TextPoint::new(1, 6)
            ]
        );
        assert!(files[0].hits.iter().all(|hit| hit.preview == "a éc é"));
    }

    #[test]
    fn replacement_preserves_crlf_and_expands_the_same_matches_as_find() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        fs::write(root.join("source"), "É10 outsideÉ12\r\né20 É30\r\n").unwrap();
        let options = SearchOptions {
            query: r"(?<letter>é)([0-9]+)".into(),
            regex: true,
            whole_word: true,
            ..SearchOptions::default()
        };
        let (found, _, _) = summaries(job(root, options.clone()));
        let mut replace = job(root, options);
        replace.replacement = Some(concat!("$2-$", "{letter}").into());
        let (preview, _, limit) = summaries(replace);
        assert_eq!(limit, None);
        let file = &preview[0];
        let points = |file: &FileHits| file.hits.iter().map(|hit| hit.point).collect::<Vec<_>>();
        assert_eq!(points(file), points(&found[0]));
        assert_eq!(file.substitution(0), Some(("É10", "10-É")));
        assert_eq!(file.substitution(1), Some(("é20", "20-é")));
        let diff = crate::project_search::Review::default().diff(file).unwrap();
        assert_eq!(
            diff.after.as_deref(),
            Some("10-É outsideÉ12\r\n20-é 30-É\r\n")
        );
    }

    #[test]
    fn replacement_limits_refuse_partial_utf8_and_excessive_expansion() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let path = root.join("source");
        fs::write(&path, "é").unwrap();
        let mut replace = job(
            root,
            SearchOptions {
                query: r"(?-u:\xA9)".into(),
                regex: true,
                ..SearchOptions::default()
            },
        );
        replace.replacement = Some("x".into());
        let (files, _, limit) = summaries(replace);
        assert!(files.is_empty());
        assert_eq!(limit, Some(Limit::Utf8));

        fs::write(path, "x".repeat(8_192)).unwrap();
        let mut replace = job(
            root,
            SearchOptions {
                query: r"(.+)".into(),
                regex: true,
                ..SearchOptions::default()
            },
        );
        replace.replacement = Some("$1".repeat(512));
        let (files, _, limit) = summaries(replace);
        assert!(files.is_empty());
        assert_eq!(limit, Some(Limit::Memory));
    }

    #[test]
    fn caps_matches_and_result_bytes() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        fs::write(root.join("matches"), "a\n".repeat(MATCH_LIMIT + 2)).unwrap();
        let options = SearchOptions {
            query: "a".into(),
            ..SearchOptions::default()
        };
        let (files, _, limit) = summaries(job(root, options));
        assert_eq!(limit, Some(Limit::Matches));
        assert_eq!(files[0].hits.len(), MATCH_LIMIT);

        let mut output = Output {
            publish: |_| {},
            pending: Vec::new(),
            counts: Counts::default(),
            matches: 0,
            bytes: RESULT_BYTES - 1,
            limit: None,
            last: None,
            files: 0,
        };
        let project = OpenProject {
            dependencies: Vec::new(),
            name: "project".into(),
            root: root.into(),
            generated: vec![],
        };
        assert!(output.file(
            &project,
            &root.join("matches"),
            FileResult::Hits(
                vec![Hit {
                    point: TextPoint::default(),
                    preview: "a".into(),
                    replacement: None,
                }],
                None
            )
        ));
        assert_eq!(output.limit, Some(Limit::Memory));
        assert!(output.pending.is_empty());
    }

    #[test]
    fn pending_matches_stream_during_a_run_of_nonmatching_files() {
        let root = PathBuf::from("/project");
        let project = OpenProject {
            dependencies: Vec::new(),
            name: "project".into(),
            root: root.clone(),
            generated: vec![],
        };
        let mut batches = Vec::new();
        let mut output = Output {
            publish: |update| {
                if let Update::Results(batch, _) = update {
                    batches.push(batch);
                }
            },
            pending: Vec::new(),
            counts: Counts::default(),
            matches: 0,
            bytes: 0,
            limit: None,
            last: Some(Instant::now()),
            files: 0,
        };
        output.push(
            &project,
            &root.join("matched"),
            vec![Hit {
                point: TextPoint::default(),
                preview: "match".into(),
                replacement: None,
            }],
            None,
        );
        output.last = Some(Instant::now() - Duration::from_millis(31));
        assert!(!output.file(
            &project,
            &root.join("empty"),
            FileResult::Hits(Vec::new(), None)
        ));
        assert!(output.pending.is_empty());
        assert_eq!(batches[0][0].path, root.join("matched"));
    }

    #[test]
    fn cancellation_and_invalid_patterns_do_not_emit_results() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        fs::write(root.join("exists"), "match").unwrap();
        let cancelled = job(
            root,
            SearchOptions {
                query: "match".into(),
                ..SearchOptions::default()
            },
        );
        cancelled.cancelled.store(true, Relaxed);
        cancelled.run(|_| panic!("a cancelled job must not publish"));
        for options in [
            SearchOptions::default(),
            SearchOptions {
                query: "[".into(),
                regex: true,
                ..SearchOptions::default()
            },
            SearchOptions {
                query: "a".into(),
                exclude: "!x".into(),
                ..SearchOptions::default()
            },
            SearchOptions {
                query: "a".repeat(FIELD_BYTES + 1),
                ..SearchOptions::default()
            },
        ] {
            let mut message = None;
            job(root, options).run(|update| match update {
                Update::Error(error) => message = Some(error),
                _ => panic!("invalid inputs must produce an error only"),
            });
            assert!(message.is_some());
        }
    }
}
