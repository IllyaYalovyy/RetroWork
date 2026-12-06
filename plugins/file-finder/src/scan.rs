//! Bounded content scans over the File Finder's project walks.

use crate::{
    catalog,
    project_search::{FIELD_BYTES, FIELD_LIMIT_MESSAGE, SearchOptions},
};
use grep_matcher::{LineTerminator, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkFinish, SinkMatch};
use ignore::{
    DirEntry, WalkState,
    overrides::{Override, OverrideBuilder},
};
use retrowork_editor::MAX_SOURCE_BYTES;
use retrowork_platform::{
    TextPoint,
    document_file::{DocumentFile, FileError},
};
use retrowork_projects::OpenProject;
use ropey::Rope;
use std::{
    collections::HashMap,
    io::{self, Read},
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
    pub point: TextPoint,
    pub preview: String,
}

/// Matches in one file, in source order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHits {
    pub root: PathBuf,
    pub project: String,
    pub path: PathBuf,
    pub hits: Vec<Hit>,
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
            || !self
                .project
                .generated
                .iter()
                .chain(&self.libraries)
                .any(|path| relative.starts_with(path)))
    }
}

/// Input captured when Search was pressed. Ropes share storage with the editor.
pub(super) struct Job {
    pub options: SearchOptions,
    pub projects: Vec<ProjectScan>,
    pub buffers: HashMap<PathBuf, Option<Rope>>,
    pub cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Limit {
    Matches,
    Memory,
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
        })
    }

    fn includes(&self, path: &Path) -> bool {
        !self.include.matched(path, false).is_ignore()
            && !self.exclude.matched(path, false).is_whitelist()
    }
}

enum FileResult {
    Hits(Vec<Hit>),
    Binary,
    Oversized,
    Unreadable,
    Cancelled,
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
    matcher: &RegexMatcher,
    path: &Path,
    buffer: Option<&Rope>,
    cancelled: &dyn Fn() -> bool,
) -> FileResult {
    if path.to_str().is_none() {
        // The editor's document keys require UTF-8 path names.
        return FileResult::Unreadable;
    }
    let snapshot;
    let disk;
    let text = if let Some(text) = buffer {
        if text.len() > MAX_SOURCE_BYTES as usize {
            return FileResult::Oversized;
        }
        snapshot = text.to_string();
        snapshot.as_str()
    } else {
        disk = match DocumentFile::open(path, MAX_SOURCE_BYTES) {
            Ok(file) if file.path() == path => file.text(),
            Err(FileError::TooLarge(_)) => return FileResult::Oversized,
            Err(FileError::InvalidUtf8) => return FileResult::Binary,
            _ => return FileResult::Unreadable,
        };
        disk.as_ref()
    };
    if cancelled() {
        return FileResult::Cancelled;
    }
    let mut lines = Matches {
        matcher,
        hits: Vec::new(),
        binary: false,
        cancelled,
    };
    // The buffered reader detects NUL throughout the file, including after its last match.
    let reader = SearchRead {
        bytes: text.as_bytes(),
        cancelled,
    };
    let searched = searcher.search_reader(matcher, reader, &mut lines);
    if cancelled() {
        FileResult::Cancelled
    } else if searched.is_err() {
        FileResult::Unreadable
    } else if lines.binary {
        FileResult::Binary
    } else {
        FileResult::Hits(lines.hits)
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
    matcher: &'a RegexMatcher,
    hits: Vec<Hit>,
    binary: bool,
    cancelled: &'a dyn Fn() -> bool,
}

impl Sink for Matches<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, line: &SinkMatch<'_>) -> io::Result<bool> {
        if (self.cancelled)() {
            return Ok(false);
        }
        if self.hits.len() > MATCH_LIMIT {
            return Ok(true);
        }
        let text = std::str::from_utf8(line.bytes()).map_err(io::Error::other)?;
        let text = text
            .strip_suffix('\n')
            .map_or(text, |line| line.strip_suffix('\r').unwrap_or(line));
        let line = line.line_number().expect("line numbering is enabled") as usize;
        let mut previous = 0;
        let mut column = 1;
        self.matcher
            .find_iter(text.as_bytes(), |matched| {
                // An editor cursor can only land at the start of a character.
                let start = text.floor_char_boundary(matched.start());
                column += text[previous..start].chars().count();
                previous = start;
                self.hits.push(Hit {
                    point: TextPoint::new(line, column),
                    preview: preview(text, start),
                });
                self.hits.len() <= MATCH_LIMIT
            })
            .map_err(io::Error::other)?;
        Ok(true)
    }

    fn finish(&mut self, _: &Searcher, stats: &SinkFinish) -> io::Result<()> {
        self.binary = stats.binary_byte_offset().is_some();
        Ok(())
    }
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
            FileResult::Hits(hits) if !hits.is_empty() => self.push(project, path, hits),
            FileResult::Binary => self.counts.binary += 1,
            FileResult::Oversized => self.counts.oversized += 1,
            FileResult::Unreadable => self.counts.unreadable += 1,
            FileResult::Hits(_) if self.pending.is_empty() => return self.limit.is_some(),
            FileResult::Hits(_) => {}
            FileResult::Cancelled => return self.limit.is_some(),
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

    fn push(&mut self, project: &OpenProject, path: &Path, mut hits: Vec<Hit>) {
        let file_bytes = size_of::<FileHits>()
            + project.root.as_os_str().len()
            + project.name.len()
            + path.as_os_str().len();
        let mut bytes = self.bytes + file_bytes;
        let mut kept = 0;
        for hit in &hits {
            if self.matches == MATCH_LIMIT {
                self.limit = Some(Limit::Matches);
                break;
            }
            let hit_bytes = size_of::<Hit>() + hit.preview.capacity();
            if bytes + hit_bytes > RESULT_BYTES {
                self.limit = Some(Limit::Memory);
                break;
            }
            bytes += hit_bytes;
            kept += 1;
            self.matches += 1;
        }
        if kept > 0 {
            self.bytes = bytes;
            hits.truncate(kept);
            hits.shrink_to_fit();
            self.pending.push(Arc::new(FileHits {
                root: project.root.clone(),
                project: project.name.clone(),
                path: path.to_owned(),
                hits,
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
                        let result =
                            scan_file(searcher, &pattern.matcher, entry.path(), None, &cancelled);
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
                            &pattern.matcher,
                            path,
                            Some(buffer),
                            &cancelled,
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
            FileResult::Hits(vec![Hit {
                point: TextPoint::default(),
                preview: "a".into()
            }])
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
        };
        output.push(
            &project,
            &root.join("matched"),
            vec![Hit {
                point: TextPoint::default(),
                preview: "match".into(),
            }],
        );
        output.last = Some(Instant::now() - Duration::from_millis(31));
        assert!(!output.file(&project, &root.join("empty"), FileResult::Hits(Vec::new())));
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
