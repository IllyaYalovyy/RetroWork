//! The comments of the open repositories, and what can be done with them.

mod reviews;
mod unasked;

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use chrono::{DateTime, Utc};
use retrowork_assistant::{Answer, Assistant, Heard, Listener, STOPPED};
use retrowork_editor::{go_to_source_file, open_source, reveal_source};
use retrowork_host::{
    RawPath,
    work::{Never, Told, Work},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandError, CommandId, DesktopRequest,
    DocumentId, DocumentObserver, EditorText, FileCount, FocusTarget, GutterClick, SessionState,
    Shell, TextPoint, Tone, ViewId, counted,
    host::{Host, Running},
    places::FindNamedFiles,
    review::ReviewFile,
    settings::{Setting, Settings},
};
use retrowork_projects::ProjectWorkspace;
use ropey::Rope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::{
    COMMAND_SHOW, VIEW_COMMENTS,
    anchor::{Anchor, Source},
    find::{FindHome, FindInFiles, FindLines, FindMoved, Moved, Wanted},
    follow::Place,
    keep::{self, Keep, KeepThreads, Written},
    pane::{Asked, Card, Draft, FileCards, Lines, PaneModel, Scope, lines, name},
    store::Home,
    thread::{Author, Change, Entry, Remark, Thread, ThreadId},
    topic::Level,
    window::{
        aim::Choices,
        ask,
        documents::{File, ICON, Open},
        review::{self, Compared},
    },
};

/// The most lines one comment can be about.
const MAX_LINES: usize = 500;

const LOADING: &str = "The comments are still being read";
const NO_ASSISTANT: &str = "Choose an assistant in the settings first";
const ASKED: &str = "The assistant works on that already";

use reviews::{Choice, Review};
pub use unasked::Unasked;

/// Service: the comments of the open repositories.
pub struct Comments {
    workspace: Rc<ProjectWorkspace>,
    assistant: Rc<Assistant>,
    /// Where the threads are kept; `None` keeps them only in memory.
    folder: Option<PathBuf>,
    /// Where the files are that the comments are on.
    host: Host,
    /// The computer of the user, who keeps the threads there.
    own_host: Host,
    settings: Rc<Settings>,
    /// How far down the list of topics the assistant comments by itself.
    level: Setting<Level>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    /// Where the comments on the files of a directory belong.
    directories: Directories,
    /// The roots of the open projects. Files outside a repository belong to
    /// the project around them.
    projects: Arc<[PathBuf]>,
    /// Keeps the threads on disk, from the first one on.
    keeper: Option<Running<Keep>>,
    /// The names of the homes whose threads are read.
    read: BTreeSet<String>,
    /// The threads by the name of their home, once they were read.
    kept: BTreeMap<String, Kept>,
    /// Files that have another path now, and the comments on them not yet.
    moves: VecDeque<FindMoved>,
    /// What is done for the file before those.
    moving: Option<Moving>,
    documents: BTreeMap<DocumentId, Open>,
    /// What the user is writing, by thread.
    drafts: BTreeMap<ThreadId, Draft>,
    /// The questions to the assistant that have no answer, by thread.
    questions: BTreeMap<ThreadId, Question>,
    /// The review by the assistant, until it ends.
    review: Option<Review>,
    /// The dialog in which the user chooses what is reviewed.
    choice: Choice,
    /// What reviews look for.
    choices: Choices,
    /// Why the assistant does not comment by itself, if it should.
    notice: Option<String>,
    /// How many questions there were.
    asked: u64,
    /// Drafts of the last session whose threads were not read yet.
    saved_drafts: Vec<SavedDraft>,
    /// Whose comments are listed.
    home: Option<Rc<Home>>,
    scope: Scope,
    show_resolved: bool,
    focus: Option<(ThreadId, u64)>,
    /// The thread to go to once its file is open and its lines are found.
    going: Option<ThreadId>,
    /// Looks for the file that the user wants to go to.
    looking: Option<Running>,
    /// Where threads are in files on disk, for the files that are not open.
    survey: Survey,
    /// How many changes were made to the threads on disk.
    written: u64,
    /// Grows whenever something that is listed changed.
    revision: u64,
    /// The revision when the comments of the files were counted last.
    counted: Option<u64>,
    /// The cards that were built last, and what for.
    cards: RefCell<Option<(Listed, Rc<[FileCards]>)>>,
}

type Directories = HashMap<PathBuf, Directory>;

/// Where the comments on the files of a directory belong.
enum Directory {
    /// That is found out now.
    Asked { _question: Running },
    /// To this home, where the directory has this path.
    Found(Rc<Home>, RawPath),
}

impl Directory {
    fn home(&self) -> Option<&Rc<Home>> {
        match self {
            Self::Asked { .. } => None,
            Self::Found(home, _) => Some(home),
        }
    }
}

/// Comments that go along with a file.
enum Moving {
    /// It is found out which ones do.
    Asked { _question: Running },
    /// These do, once the threads of their home were read.
    Found(Moved),
}

/// A question to the assistant.
struct Question {
    /// Tells it from others in the same thread.
    number: u64,
    /// Who is asked.
    by: String,
    state: Asked,
    /// Withdraws the question when it is dropped.
    _listener: Option<Listener>,
}

impl Question {
    /// A question to `by`, who first reads the `code` or the `changes`, unless it
    /// could not be put.
    fn new(number: u64, by: String, put: Result<Listener, String>, reads: &str) -> Self {
        let (state, listener) = match put {
            Ok(listener) => {
                let step = format!("{by} reads the {reads}…");
                (Asked::Working(step), Some(listener))
            }
            Err(problem) => (Asked::Failed(problem), None),
        };
        Self {
            number,
            by,
            state,
            _listener: listener,
        }
    }

    /// Takes note of what the assistant does, and returns its answer.
    fn hear(&mut self, heard: Heard, root: &Path) -> Option<Result<Answer, String>> {
        let step = match heard {
            Heard::Answer(answer) => return Some(answer),
            Heard::Stopped => return Some(Err(STOPPED.into())),
            Heard::Reads(file) => {
                let file = Path::new(&file);
                let file = file.strip_prefix(root).unwrap_or(file);
                format!("reads {}", file.display())
            }
            Heard::Searches(text) => format!("looks for “{text}”"),
        };
        self.state = Asked::Working(format!("{} {step}…", self.by));
        None
    }
}

/// The threads of one home.
#[derive(Default)]
struct Kept {
    threads: BTreeMap<ThreadId, Thread>,
    problems: Rc<[String]>,
    /// The number of the last change that was made to a thread here. Files
    /// that were read before it are out of date.
    changed: BTreeMap<ThreadId, u64>,
    /// Grows with every change of the threads.
    revision: u64,
}

/// The rows of threads in the files below a root, as they are on disk.
#[derive(Default)]
struct Survey {
    root: PathBuf,
    /// The revision of the threads it was made for.
    revision: u64,
    rows: Option<BTreeMap<ThreadId, Range<usize>>>,
    _question: Option<Running>,
}

/// What a list of cards was built for.
#[derive(Clone, PartialEq)]
struct Listed {
    revision: u64,
    scope: Scope,
    document: Option<DocumentId>,
    /// Ages are told in minutes at the least.
    minute: i64,
}

/// Text that was not submitted when the last session ended.
#[derive(Clone, Serialize, Deserialize)]
struct SavedDraft {
    home: String,
    id: String,
    /// The thread, while nothing was said in it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread: Option<Thread>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rewrites: Option<DateTime<Utc>>,
    text: String,
}

/// A document, the caret's row in it, and its open comments by their first rows.
type OpenComments<'a> = (&'a Open, usize, Vec<(usize, &'a ThreadId)>);

/// The lines of the active document that the user points at.
struct Target {
    document: DocumentId,
    file: File,
    rows: Range<usize>,
    selected: bool,
}

impl State {
    /// The home that keeps a thread.
    fn home_of(&self, id: &ThreadId) -> Option<&str> {
        (self.kept.iter())
            .find(|(_, kept)| kept.threads.contains_key(id))
            .map(|(home, _)| home.as_str())
    }

    fn thread(&self, id: &ThreadId) -> Option<&Thread> {
        self.kept.values().find_map(|kept| kept.threads.get(id))
    }

    /// The active document, the caret's row there, and the open comments on it with
    /// their first rows, in order. Fails if there are none.
    fn open_comments(&self, shell: &Shell) -> Result<OpenComments<'_>, &'static str> {
        let (open, session) = (shell.active_document())
            .and_then(|document| {
                let open = self.documents.get(&document.id)?;
                Some((open, document.provider.analysis_session()?))
            })
            .ok_or("Open a file to go to its comments")?;
        let mut places: Vec<_> = (open.places.iter())
            .filter(|(id, _)| self.thread(id).is_some_and(|thread| !thread.resolved))
            .filter_map(|(id, place)| Some((place.rows()?.start, id)))
            .collect();
        if places.is_empty() {
            return Err("This file has no open comments");
        }
        places.sort();
        Ok((open, session.cursor().line - 1, places))
    }

    /// Compares a changed file with its base, by the text that its editor has.
    fn compared(&self, file: &ReviewFile, shell: &Shell) -> Compared {
        let open = (self.documents.iter())
            .find(|(document, open)| open.path == file.file && is_unsaved(**document, shell));
        Compared::new(file, open.map(|(_, open)| open.text.to_string().into()))
    }

    /// The open document in which the lines of a thread are, or could be.
    fn document_of(&self, id: &ThreadId) -> Option<(DocumentId, &Open)> {
        (self.documents.iter())
            .find(|(_, open)| open.places.contains_key(id))
            .map(|(document, open)| (*document, open))
    }

    /// The open threads in all worktrees that are known, with their files.
    fn open_threads(&self) -> impl Iterator<Item = (PathBuf, &ThreadId, &Thread)> {
        let homes: BTreeMap<_, _> = (self.directories.values().filter_map(Directory::home))
            .map(|home| (&home.root, &home.name))
            .collect();
        (homes.into_iter())
            .filter_map(move |(root, name)| Some((root, &self.kept.get(name)?.threads)))
            .flat_map(|(root, threads)| {
                (threads.iter())
                    .filter(|(_, thread)| !thread.resolved && !thread.entries.is_empty())
                    .map(move |(id, thread)| (root.join(&thread.path), id, thread))
            })
    }

    /// How many open comments each file has.
    fn counts(&self) -> BTreeMap<PathBuf, FileCount> {
        let mut files = BTreeMap::new();
        for (file, _, thread) in self.open_threads() {
            let comments = files.entry(file).or_insert_with(|| FileCount {
                count: 0,
                what: "comment",
                icon: ICON,
                tone: Tone::Muted,
                command: CommandId::literal(COMMAND_SHOW),
            });
            comments.count += 1;
            if thread.critical {
                comments.tone = Tone::Error;
            }
        }
        files
    }

    /// The thread at the caret of the active document, if it is listed.
    fn at_caret(&self, shell: &Shell) -> Option<&ThreadId> {
        let document = shell.active_document()?;
        let row = document.provider.analysis_session()?.cursor().line - 1;
        self.documents.get(&document.id)?.at(row, |id| {
            (self.thread(id)).is_some_and(|thread| self.show_resolved || !thread.resolved)
        })
    }

    /// The thread that gets a reply when the user comments on `target`: the
    /// open one at the caret, unless they selected some lines.
    fn answered(&self, target: &Target, shell: &Shell) -> Option<&ThreadId> {
        (self.at_caret(shell))
            .filter(|id| !target.selected && self.thread(id).is_some_and(|thread| !thread.resolved))
    }

    /// Lets the text field of a thread take the keyboard.
    fn focus_field(&mut self, id: &ThreadId) {
        let serial = self.focus.as_ref().map_or(0, |(_, serial)| *serial);
        self.focus = Some((id.clone(), serial + 1));
        self.revision += 1;
    }

    /// Makes a change to a thread here. Returns what to write in which home, unless
    /// nothing was said in the thread yet. Then it has no file.
    fn change(&mut self, id: ThreadId, change: Change) -> Option<(String, Written)> {
        let home = self.home_of(&id)?.to_owned();
        let kept = self.kept.get_mut(&home)?;
        let thread = kept.threads.get_mut(&id)?;
        let is_written = !thread.entries.is_empty() || change.has_text();
        change.apply(thread);
        let after = thread.clone();
        if is_written && after.entries.is_empty() {
            kept.threads.remove(&id);
            self.questions.remove(&id);
        }
        kept.revision += 1;
        self.revision += 1;
        is_written.then(|| {
            self.written += 1;
            kept.changed.insert(id.clone(), self.written);
            (home, Written { id, change, after })
        })
    }

    /// Forgets a thread that was only in memory.
    fn forget(&mut self, id: &ThreadId) {
        for kept in self.kept.values_mut() {
            if kept.threads.remove(id).is_some() {
                kept.revision += 1;
            }
        }
        for open in self.documents.values_mut() {
            open.places.remove(id);
        }
    }
}

impl Comments {
    pub(crate) fn new(
        workspace: Rc<ProjectWorkspace>,
        assistant: Rc<Assistant>,
        folder: Option<PathBuf>,
        cx: &mut ActivationContext<'_>,
    ) -> Result<Self, ActivationError> {
        Ok(Self {
            level: unasked::setting(cx)?,
            settings: cx.require_service()?,
            workspace,
            assistant,
            folder,
            host: cx.host(),
            own_host: cx.own_host(),
            state: RefCell::default(),
        })
    }

    /// Has a request done by the work that keeps the threads. Nobody does it when they
    /// are only in memory.
    fn keep(&self, state: &mut State, request: Keep) {
        if let Some(folder) = &self.folder {
            let start = || {
                let work = KeepThreads(folder.clone());
                self.own_host.start(work, |told, cx| {
                    if let Some(comments) = cx.services.get::<Self>() {
                        comments.hear_keeper(told, cx.shell);
                    }
                })
            };
            state.keeper.get_or_insert_with(start).send(request);
        }
    }

    /// Has the threads of a home read, once.
    fn read_home(&self, state: &mut State, home: &str) {
        if state.read.insert(home.to_owned()) {
            self.keep(state, Keep::Read(home.to_owned()));
            if self.folder.is_none() {
                state.read(home, BTreeMap::new(), Vec::new(), 0);
            }
        }
    }

    /// Makes changes to threads, here and in their files.
    fn change(&self, state: &mut State, changes: Vec<(ThreadId, Change)>) {
        let mut written: BTreeMap<String, Vec<Written>> = BTreeMap::new();
        for (id, change) in changes {
            if let Some((home, change)) = state.change(id, change) {
                written.entry(home).or_default().push(change);
            }
        }
        for (home, changes) in written {
            self.keep(state, Keep::Write(home, changes));
        }
    }

    /// Takes what became of the threads on disk.
    fn hear_keeper(&self, told: Told<keep::Kept, Result<(), String>>, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        match told {
            Told::Event(keep::Kept::Threads {
                home,
                threads,
                problems,
                written,
            }) => {
                state.read(&home, threads, problems, written);
                state.revision += 1;
                self.finish_move(state);
                self.show_listing(state, shell);
            }
            Told::Event(keep::Kept::Failed(problem)) => shell.report_failure(problem),
            Told::Ended(Ok(())) => {}
            Told::Ended(Err(reason)) => {
                shell.report_failure(format!("Comments are not kept any more: {reason}"));
            }
        }
    }

    /// Takes over where the comments on the files of a directory belong.
    fn found_home(
        &self,
        directory: PathBuf,
        found: Result<(Home, RawPath), String>,
        shell: &mut Shell,
    ) {
        let (home, inside) = match found {
            Ok(found) => found,
            Err(problem) => {
                let folder = directory.display();
                shell.report_failure(format!("Cannot find the comments of {folder}: {problem}"));
                return;
            }
        };
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        // Files in one worktree share their home.
        let known = (state.directories.values().filter_map(Directory::home))
            .find(|known| ***known == home)
            .cloned();
        let home = known.unwrap_or_else(|| Rc::new(home));
        self.read_home(state, &home.name);
        (state.directories).insert(directory, Directory::Found(home, inside));
        state.revision += 1;
    }

    /// Takes over where threads are in an earlier `text` of a document.
    fn found_lines(
        &self,
        document: DocumentId,
        text: &EditorText,
        places: Vec<(ThreadId, Place)>,
        shell: &mut Shell,
    ) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(open) = state.documents.get_mut(&document) else {
            return;
        };
        open.found(text, places);
        if let Some(id) = state.going.take_if(|id| open.places.contains_key(id))
            && let Some(point) = start(open, &id)
        {
            reveal_source(shell, &open.path, point);
        }
        state.revision += 1;
    }

    /// Has the comments on files that have another path now go along, one file after the
    /// other.
    fn move_next(&self, state: &mut State) {
        if state.moving.is_none()
            && let Some(question) = state.moves.pop_front()
        {
            let _question = ask_host(&self.host, question, |comments, moved, _| {
                let mut state = comments.state.borrow_mut();
                let state = &mut *state;
                if let Some(moved) = &moved {
                    comments.read_home(state, &moved.home);
                }
                state.moving = moved.map(Moving::Found);
                comments.finish_move(state);
            });
            state.moving = Some(Moving::Asked { _question });
        }
    }

    /// Gives comments their new path if they were read by now.
    fn finish_move(&self, state: &mut State) {
        if let Some(Moving::Found(moved)) = &state.moving {
            let Some(kept) = state.kept.get(&moved.home) else {
                return;
            };
            let Moved { from, to, .. } = moved;
            let changes = (kept.threads.iter()).filter_map(|(id, thread)| {
                let rest = thread.path.strip_prefix(from)?;
                (rest.is_empty() || rest.starts_with('/'))
                    .then(|| (id.clone(), Change::Move(format!("{to}{rest}"))))
            });
            let changes = changes.collect();
            state.moving = None;
            self.change(state, changes);
        }
        self.move_next(state);
    }

    /// Follows the open documents and asks for what is not known about them.
    fn follow_documents(&self, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let State {
            directories,
            projects,
            documents,
            kept,
            moves,
            home,
            revision,
            ..
        } = state;
        documents.retain(|id, _| shell.document(*id).is_some());
        let names = self.workspace.project_names();
        if !names.iter().map(|(root, _)| root).eq(projects.iter()) {
            *projects = names.into_iter().map(|(root, _)| root).collect();
            directories.clear();
            for open in documents.values_mut() {
                open.file = None;
            }
        }
        for document in shell.documents() {
            let Some(session) = document.provider.analysis_session() else {
                continue;
            };
            let Some(path) = session.backing_path() else {
                continue;
            };
            let open =
                (documents.entry(document.id)).or_insert_with(|| Open::new(path.clone(), &session));
            if open.path != path {
                let from = std::mem::replace(open, Open::new(path.clone(), &session)).path;
                moves.push_back(FindMoved {
                    from: from.into(),
                    to: path.clone().into(),
                    projects: Arc::clone(projects),
                    is_saved: true,
                });
            }
            *revision += u64::from(open.follow(&session));
            if open.file.is_none() {
                self.find_home(directories, projects, path.parent());
                open.file = file(directories, &path);
            }
            let Some(file) = &open.file else { continue };
            let Some(kept) = kept.get(&file.home.name) else {
                continue;
            };
            if open.checked == Some(kept.revision) {
                continue;
            }
            open.checked = Some(kept.revision);
            let here = |id: &ThreadId| {
                (kept.threads.get(id)).is_some_and(|thread| thread.path == file.path)
            };
            open.places.retain(|id, _| here(id));
            open.asked.retain(here);
            let wanted: Vec<_> = (kept.threads.keys())
                .filter(|id| {
                    here(id) && !open.places.contains_key(*id) && !open.asked.contains(*id)
                })
                .cloned()
                .collect();
            self.look_for(document.id, open, kept, wanted);
        }
        let active = (shell.active_document())
            .and_then(|document| documents.get(&document.id)?.file.as_ref())
            .map(|file| Rc::clone(&file.home));
        // Without such a file they are those of the review, or of the project.
        let review = review::in_front(shell).map(|(root, _)| root);
        let root = review.or_else(|| Some(self.workspace.project()?.root.clone()));
        self.find_home(directories, projects, root.as_deref());
        let around = || directories.get(&root?)?.home().cloned();
        if let Some(now) = active.or_else(around)
            && home.as_ref() != Some(&now)
        {
            *home = Some(now);
            *revision += 1;
        }
        self.move_next(state);
        self.look_through_files(state, shell);
    }

    /// Asks once where the comments on the files of a directory belong.
    fn find_home(
        &self,
        directories: &mut Directories,
        projects: &Arc<[PathBuf]>,
        directory: Option<&Path>,
    ) {
        if let Some(directory) = directory
            && !directories.contains_key(directory)
        {
            let question = FindHome {
                directory: directory.into(),
                projects: Arc::clone(projects),
            };
            let asked = directory.to_owned();
            let _question = ask_host(&self.host, question, move |comments, found, cx| {
                comments.found_home(asked, found, cx.shell);
            });
            directories.insert(directory.to_owned(), Directory::Asked { _question });
        }
    }

    /// Looks for the lines of these threads in an open document, and for those that an
    /// earlier question has not found yet. The new question takes its place.
    fn look_for(&self, document: DocumentId, open: &mut Open, kept: &Kept, wanted: Vec<ThreadId>) {
        if wanted.is_empty() {
            return;
        }
        open.asked.extend(wanted);
        let wanted = (open.asked.iter())
            .filter_map(|id| {
                Some(Wanted::new(
                    id,
                    kept.threads.get(id)?,
                    open.rows(id).cloned(),
                ))
            })
            .collect();
        let text = EditorText(open.text.clone());
        let question = FindLines {
            text: text.clone(),
            wanted,
        };
        let found = move |comments: &Self, places, cx: &mut CommandContext<'_>| {
            comments.found_lines(document, &text, places, cx.shell);
        };
        open.question = Some(ask_host(&self.own_host, question, found));
    }

    /// Looks for the comments in files that are not open, while they are listed.
    fn look_through_files(&self, state: &mut State, shell: &Shell) {
        let Some(home) = &state.home else { return };
        let Some(kept) = state.kept.get(&home.name) else {
            return;
        };
        let is_same = state.survey.root == home.root;
        if state.scope != Scope::All
            || !shell.is_view_shown(VIEW_COMMENTS)
            || (is_same && state.survey.revision == kept.revision)
        {
            return;
        }
        let mut wanted: BTreeMap<String, Vec<Wanted>> = BTreeMap::new();
        for (id, thread) in &kept.threads {
            let file = wanted.entry(thread.path.clone()).or_default();
            file.push(Wanted::new(id, thread, None));
        }
        let question = FindInFiles {
            root: home.root.clone(),
            wanted,
        };
        let question = ask_host(&self.host, question, |comments, rows, _| {
            let mut state = comments.state.borrow_mut();
            state.survey.rows = Some(rows);
            state.revision += 1;
        });
        state.survey = Survey {
            root: home.root.clone(),
            revision: kept.revision,
            rows: state.survey.rows.take().filter(|_| is_same),
            _question: Some(question),
        };
    }

    /// Tells the editors which lines have comments, and marks the first ones.
    fn tint(&self, cx: &mut CommandContext<'_>) {
        let mut changed = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            let active = (cx.shell.is_view_shown(VIEW_COMMENTS))
                .then(|| state.at_caret(cx.shell).cloned())
                .flatten();
            let State {
                documents, kept, ..
            } = &mut *state;
            for (document, open) in documents {
                let threads = open
                    .file
                    .as_ref()
                    .and_then(|file| kept.get(&file.home.name));
                if let Some(kept) = threads
                    && let Some(shown) = open.show(&kept.threads, active.as_ref())
                {
                    changed.push((*document, shown));
                }
            }
        }
        for (document, shown) in changed {
            // A document that was closed in this turn has no editor to tint.
            let _ = cx.set_line_tints(document, shown.revision, shown.tints);
            let _ = cx.set_gutter_snapshot(document, "comments", shown.revision, shown.marks);
        }
    }

    /// Tells lists of files how many open comments each file has.
    fn count(&self, cx: &mut CommandContext<'_>) {
        let counts = {
            let mut state = self.state.borrow_mut();
            let revision = state.revision;
            if state.counted.replace(revision) == Some(revision) {
                return;
            }
            state.counts()
        };
        self.assistant.show_unread(self.unread());
        // It is this module that runs, so there is an owner.
        let _ = cx.set_file_counts(counts);
    }

    /// The lines the user points at in the active document: the selected ones
    /// or the one with the caret.
    fn target(&self, state: &State, shell: &Shell) -> Result<Target, String> {
        let document = (shell.active_document()).ok_or("Open a file to comment on its lines")?;
        let session = (document.provider.analysis_session())
            .ok_or("Only the lines of a source file can have comments")?;
        let open = state.documents.get(&document.id).ok_or(LOADING)?;
        let file = open.file.clone().ok_or(LOADING)?;
        if !state.kept.contains_key(&file.home.name) || open.revision != session.revision() {
            return Err(LOADING.into());
        }
        let selected = session.selected_rows();
        let is_selected = selected.is_some();
        let rows = selected.unwrap_or_else(|| {
            let row = session.cursor().line - 1;
            row..row + 1
        });
        if rows.len() > MAX_LINES {
            return Err(format!("Select at most {MAX_LINES} lines to comment on"));
        }
        Ok(Target {
            document: document.id,
            file,
            rows,
            selected: is_selected,
        })
    }

    /// Why no comment can be made now.
    pub(crate) fn can_add(&self, shell: &Shell) -> Result<(), String> {
        self.target(&self.state.borrow(), shell).map(|_| ())
    }

    /// Opens a text field for a comment on the lines the user points at.
    /// Without a selection, a comment that is there already gets a reply.
    pub(crate) fn add(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let mut state = self.state.borrow_mut();
        let target = self
            .target(&state, cx.shell)
            .map_err(CommandError::failed)?;
        let there = state.answered(&target, cx.shell).cloned();
        let id = there.unwrap_or_else(|| {
            let id = ThreadId::unique();
            let state = &mut *state;
            if let Some(open) = state.documents.get_mut(&target.document)
                && let Some(kept) = state.kept.get_mut(&target.file.home.name)
            {
                let text = open.text.to_string();
                let lines = Source::new(&text).anchor(target.rows.clone());
                let thread = Thread::new(target.file.path.clone(), lines);
                kept.threads.insert(id.clone(), thread);
                kept.revision += 1;
                open.places
                    .insert(id.clone(), Place::At(target.rows.clone()));
            }
            id
        });
        state.write_in(&id, None);
        cx.shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    }

    /// Comments on `rows` of the file at `path`, which has this `text` and was
    /// open, in the name of a program. Fails while the comments of the file are
    /// still being read.
    pub fn add_remark(
        &self,
        path: &Path,
        text: &Rope,
        rows: Range<usize>,
        remark: Remark,
        shell: &Shell,
    ) -> Result<(), String> {
        self.follow_documents(shell);
        let mut state = self.state.borrow_mut();
        let State {
            directories,
            documents,
            kept,
            ..
        } = &mut *state;
        let file = (file(directories, path))
            .filter(|file| kept.contains_key(&file.home.name))
            .ok_or(LOADING)?;
        let lines = Source::new(&text.to_string()).anchor(rows.clone());
        let id = ThreadId::unique();
        if let Some(open) = documents.values_mut().find(|open| open.path == path) {
            open.places.insert(id.clone(), Place::At(rows));
        }
        self.begin(&mut state, &file.home, (id, file.path, lines), remark);
        Ok(())
    }

    /// What programs commented on `rows` of the file at `path`, without the
    /// replies. Nothing is known of a file that is not open.
    pub fn remarks_on(&self, path: &Path, rows: &Range<usize>) -> Vec<String> {
        let state = self.state.borrow();
        let is_there = |place: &Place| {
            (place.rows()).is_some_and(|at| at.start < rows.end && rows.start < at.end)
        };
        let open = state.documents.values().find(|open| open.path == path);
        (open.into_iter().flat_map(|open| &open.places))
            .filter(|(_, place)| is_there(place))
            .filter_map(|(id, _)| state.thread(id)?.entries.first())
            .filter(|entry| entry.author != Author::User)
            .map(|entry| entry.text.clone())
            .collect()
    }

    /// Starts a thread of a program: its name, the file as comments call it,
    /// and the lines.
    fn begin(
        &self,
        state: &mut State,
        home: &Home,
        (id, path, lines): (ThreadId, String, Anchor),
        remark: Remark,
    ) {
        let mut thread = Thread::new(path, lines);
        thread.critical = remark.critical;
        thread.topic = remark.topic;
        (thread.unasked, thread.unread) = (remark.unasked, remark.unasked);
        let kept = state.kept.entry(home.name.clone()).or_default();
        kept.threads.insert(id.clone(), thread);
        self.change(state, vec![(id, Change::Say(remark.entry(now())))]);
    }

    /// Opens a text field for a reply, or to change what was `written`.
    pub(crate) fn write_in(&self, id: &ThreadId, written: Option<DateTime<Utc>>) {
        self.state.borrow_mut().write_in(id, written);
    }

    /// Keeps what the user typed, so that it is not lost with the pane.
    pub(crate) fn typed(&self, id: &ThreadId, text: &str) {
        let mut state = self.state.borrow_mut();
        if let Some(draft) = state.drafts.get_mut(id) {
            text.clone_into(&mut draft.text);
            state.revision += 1;
        }
    }

    /// Adds the text to the thread, or replaces the text it was opened for.
    pub(crate) fn submit(
        &self,
        id: &ThreadId,
        text: &str,
        shell: &mut Shell,
    ) -> Result<(), CommandError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(CommandError::failed("Write something first"));
        }
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(draft) = state.drafts.remove(id) else {
            return Ok(());
        };
        let now = now();
        let change = match draft.rewrites {
            Some(written) => Change::Rewrite {
                written,
                text: text.to_owned(),
                edited: now,
            },
            None => Change::Say(Entry {
                author: Author::User,
                written: now,
                edited: None,
                text: text.to_owned(),
            }),
        };
        // The lines may have been edited since the field was opened.
        let new = state
            .thread(id)
            .is_some_and(|thread| thread.entries.is_empty());
        if new
            && let Some((_, open)) = state.document_of(id)
            && let Some(rows) = open.rows(id).cloned()
            && let Some(file) = &open.file
        {
            let text = open.text.to_string();
            let thread = Thread::new(file.path.clone(), Source::new(&text).anchor(rows));
            for kept in state.kept.values_mut() {
                if let Some(known) = kept.threads.get_mut(id) {
                    known.clone_from(&thread);
                }
            }
        }
        self.change(state, vec![(id.clone(), change)]);
        shell.request_focus(FocusTarget::DocumentEditor);
        Ok(())
    }

    /// Returns to the editor. An empty text field goes away.
    pub(crate) fn leave(&self, id: &ThreadId, shell: &mut Shell) {
        let empty = (self.state.borrow().drafts.get(id))
            .is_some_and(|draft| draft.rewrites.is_none() && draft.text.trim().is_empty());
        if empty {
            self.discard(id);
        }
        shell.request_focus(FocusTarget::DocumentEditor);
    }

    /// Takes the text field of a thread away with what is in it.
    pub(crate) fn discard(&self, id: &ThreadId) {
        let mut state = self.state.borrow_mut();
        state.drafts.remove(id);
        state.revision += 1;
        if (state.thread(id)).is_some_and(|thread| thread.entries.is_empty()) {
            state.forget(id);
        }
    }

    /// The thread at the caret if the assistant can answer it, or why not.
    pub(crate) fn can_ask(&self, shell: &Shell) -> Result<ThreadId, String> {
        if self.assistant.name(ask::MODEL).is_none() {
            return Err(NO_ASSISTANT.into());
        }
        let id = self.current(shell)?;
        let state = self.state.borrow();
        let last = state.thread(&id).and_then(|thread| thread.entries.last());
        if last.is_none_or(|entry| entry.author != Author::User) {
            return Err("Write what you want to know first".into());
        }
        match state.questions.get(&id).map(|question| &question.state) {
            Some(Asked::Working(_)) => Err(ASKED.into()),
            _ => Ok(id),
        }
    }

    /// Has the assistant answer the thread at the caret.
    pub(crate) fn ask_current(&self, shell: &mut Shell) -> Result<(), CommandError> {
        let id = self.can_ask(shell).map_err(CommandError::failed)?;
        self.ask(&id, shell);
        shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    }

    /// Has the assistant answer the last remark of a thread. What goes wrong
    /// is said there.
    pub(crate) fn ask(&self, id: &ThreadId, shell: &Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let by = (self.assistant.signature(ask::MODEL)).unwrap_or_default();
        state.asked += 1;
        state.revision += 1;
        let number = state.asked;
        let put = self.put_question(state, id, number, shell);
        let question = Question::new(number, by, put, "code");
        state.questions.insert(id.clone(), question);
    }

    /// Sends the last remark of a thread to the assistant, with what belongs
    /// to it.
    fn put_question(
        &self,
        state: &State,
        id: &ThreadId,
        number: u64,
        shell: &Shell,
    ) -> Result<Listener, String> {
        let thread = state.thread(id).ok_or("The comment is gone")?;
        let open = state.document_of(id);
        let home = match open.and_then(|(_, open)| open.file.as_ref()) {
            Some(file) => &file.home,
            None => state.home.as_ref().ok_or(LOADING)?,
        };
        (self.assistant).may_see(home.visible_path(&thread.path))?;
        let shown = open.and_then(|(document, open)| {
            Some(ask::Shown {
                text: &open.text,
                rows: open.rows(id)?.clone(),
                unsaved: is_unsaved(document, shell),
            })
        });
        let others: Vec<_> = (open.into_iter())
            .flat_map(|(_, open)| &open.places)
            .filter(|(other, _)| *other != id)
            .filter_map(|(other, place)| Some((place.rows()?.clone(), state.thread(other)?)))
            .filter(|(_, thread)| !thread.resolved && !thread.entries.is_empty())
            .collect();
        let question = ask::question(thread, shown.as_ref(), &others);
        let topic = ask::topic(home.root.clone());
        let mut listener = self.assistant.listen(&topic, &self.host)?;
        let (id, root) = (id.clone(), home.root.clone());
        listener.ask(&question, move |heard, cx| {
            if let Some(comments) = cx.services.get::<Comments>() {
                comments.hear(&id, number, heard, &root, cx.shell);
            }
        })?;
        Ok(listener)
    }

    /// Takes what the assistant does about a question, and its answer.
    fn hear(&self, id: &ThreadId, number: u64, heard: Heard, root: &Path, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some(question) = (state.questions.get_mut(id)).filter(|asked| asked.number == number)
        else {
            return;
        };
        state.revision += 1;
        if heard == Heard::Stopped {
            state.questions.remove(id);
        } else if let Some(answer) = question.hear(heard, root) {
            self.answer(state, id, answer, shell);
        }
    }

    /// Adds an answer to its thread, or says there why there is none.
    fn answer(
        &self,
        state: &mut State,
        id: &ThreadId,
        answer: Result<Answer, String>,
        shell: &mut Shell,
    ) {
        let Some(question) = state.questions.get_mut(id) else {
            return;
        };
        match answer.and_then(|answer| Ok((ask::text(&answer)?, answer.price))) {
            Err(problem) => question.state = Asked::Failed(problem),
            Ok((text, price)) => {
                let by = std::mem::take(&mut question.by);
                state.questions.remove(id);
                let Some(thread) = state.thread(id) else {
                    return;
                };
                let row = (state.document_of(id)).and_then(|(_, open)| Some(open.rows(id)?.start));
                let line = row.map_or(thread.lines.line, |row| row + 1);
                let place = format!("{}:{line}", thread.path);
                let price = price.map_or(String::new(), |price| format!(", worth ${price:.3}"));
                shell.set_status(format!("{by} answered at {place}{price}"));
                let entry = Entry {
                    author: Author::Assistant(by),
                    written: now(),
                    edited: None,
                    text,
                };
                self.change(state, vec![(id.clone(), Change::Say(entry))]);
            }
        }
    }

    /// Withdraws the question in a thread, or puts away why it has no answer.
    pub(crate) fn stop_asking(&self, id: &ThreadId) {
        let mut state = self.state.borrow_mut();
        state.questions.remove(id);
        state.revision += 1;
    }

    /// Settles a thread, or takes it up again.
    pub(crate) fn resolve(&self, id: &ThreadId, resolved: bool) {
        let change = (id.clone(), Change::Resolve(resolved));
        self.change(&mut self.state.borrow_mut(), vec![change]);
    }

    /// The thread at the caret, or why there is none.
    pub(crate) fn current(&self, shell: &Shell) -> Result<ThreadId, String> {
        (self.state.borrow().at_caret(shell).cloned())
            .ok_or_else(|| "There is no comment at the caret".into())
    }

    /// Settles the thread at the caret, or takes it up again.
    pub(crate) fn resolve_current(&self, shell: &mut Shell) -> Result<(), CommandError> {
        let id = self.current(shell).map_err(CommandError::failed)?;
        let resolved = (self.state.borrow().thread(&id)).is_some_and(|thread| thread.resolved);
        self.resolve(&id, !resolved);
        shell.set_status(if resolved {
            "The comment is open again"
        } else {
            "The comment is resolved"
        });
        Ok(())
    }

    /// Deletes what was `written` in a thread, once the user agrees. The
    /// thread goes with the last of its remarks.
    pub(crate) fn delete(
        self: &Rc<Self>,
        id: &ThreadId,
        written: DateTime<Utc>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let state = self.state.borrow();
        let Some(entry) = (state.thread(id))
            .and_then(|thread| thread.entries.iter().find(|e| e.written == written))
        else {
            return Ok(());
        };
        let first = entry.text.lines().next().unwrap_or_default();
        let question = retrowork_platform::Question {
            kind: "delete-comment",
            title: "Delete the comment?".into(),
            detail: format!("“{first}” by {} cannot be restored.", name(&entry.author)),
            agree: "Delete",
            enter: retrowork_platform::Answer::Cancel,
        };
        let (comments, id) = (Rc::clone(self), id.clone());
        cx.confirm_action(question, move |_| {
            let mut state = comments.state.borrow_mut();
            let state = &mut *state;
            if (state.drafts.get(&id)).is_some_and(|draft| draft.rewrites == Some(written)) {
                state.drafts.remove(&id);
            }
            comments.change(state, vec![(id, Change::Remove(written))]);
            Ok(())
        })
        .map_err(CommandError::failed)
    }

    /// Goes to the lines of a thread, in the review in front if that shows their
    /// file. Otherwise their file opens, if there still is one.
    pub(crate) fn open(&self, id: &ThreadId, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        state.looking = None;
        if let Some((_, open)) = state.document_of(id) {
            go(open, id, shell);
        } else if let Some((thread, home)) = state.thread(id).zip(state.home.as_ref()) {
            let id = id.clone();
            let file = home.root.join(&thread.path);
            let missing = format!("There is no file {} now", thread.path);
            state.looking = Some(self.find_file(file, missing, move |comments, file, shell| {
                comments.state.borrow_mut().going = Some(id);
                go_to_source_file(shell, file);
            }));
        }
    }

    /// Calls `then` if there is such a file, and otherwise says that it is `missing`.
    fn find_file(
        &self,
        file: PathBuf,
        missing: String,
        then: impl FnOnce(&Self, &Path, &mut Shell) + 'static,
    ) -> Running {
        let question = FindNamedFiles {
            folder: RawPath::default(),
            above: 0,
            names: vec![file.into()],
        };
        ask_host(&self.host, question, move |comments, found, cx| {
            for (_, file) in found {
                match file {
                    Some(file) => return then(comments, &file, cx.shell),
                    None => cx.shell.report_failure(missing.clone()),
                }
            }
        })
    }

    /// Goes to the first open comment of the file at `path`.
    pub(crate) fn open_first(&self, path: &Path, shell: &mut Shell) -> Result<(), CommandError> {
        let first = {
            let state = self.state.borrow();
            let line = |id: &ThreadId, thread: &Thread| {
                let rows = state.document_of(id).and_then(|(_, open)| open.rows(id));
                rows.map_or(thread.lines.line, |rows| rows.start + 1)
            };
            (state.open_threads())
                .filter(|(file, ..)| file == path)
                .min_by_key(|(_, id, thread)| line(id, thread))
                .map(|(_, id, _)| id.clone())
        };
        let first = first.ok_or_else(|| CommandError::failed("This file has no open comments"))?;
        self.open(&first, shell);
        Ok(())
    }

    /// Goes to the line whose mark was clicked. The user looks at the comments there.
    pub(crate) fn go_to_mark(&self, click: GutterClick, shell: &mut Shell) {
        let ids = {
            let state = self.state.borrow();
            let Some(open) = state.documents.get(&click.document) else {
                return;
            };
            open_source(shell, &open.path, TextPoint::new(click.line, 1));
            let starts = |place: &Place| place.rows().is_some_and(|it| it.start + 1 == click.line);
            let places = open.places.iter().filter(|(_, place)| starts(place));
            places.map(|(id, _)| id.clone()).collect()
        };
        self.seen(ids);
    }

    /// Follows a link in a comment: to a file of the repository, perhaps with
    /// a line as in `src/main.rs:12`, or to a page in the browser.
    pub fn follow_link(&self, link: &str, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        state.looking = None;
        if let Ok(address) = Url::parse(link)
            && matches!(address.scheme(), "http" | "https")
        {
            shell.ask_desktop(DesktopRequest::Browse(address.into()));
            return;
        }
        let (file, line) = linked_line(link);
        let missing = format!("There is no file {file}");
        let path = (state.home.iter())
            .filter_map(|home| Url::from_directory_path(&home.root).ok()?.join(file).ok())
            .find_map(|address| address.to_file_path().ok());
        match path {
            Some(path) => {
                let looking = self.find_file(path, missing, move |_, file, shell| {
                    open_source(shell, file, TextPoint::new(line, 1));
                });
                state.looking = Some(looking);
            }
            None => shell.report_failure(missing),
        }
    }

    /// Why there is no comment to go to in the active document.
    pub(crate) fn can_step(&self, shell: &Shell) -> Result<(), String> {
        Ok(self.state.borrow().open_comments(shell).map(drop)?)
    }

    /// Goes to the next comment of the active document after the caret, or to
    /// the previous one before it. After the last comes the first.
    pub(crate) fn step(&self, forward: bool, shell: &mut Shell) -> Result<(), CommandError> {
        let state = self.state.borrow();
        let (open, row, places) = state.open_comments(shell).map_err(CommandError::failed)?;
        let found = if forward {
            (places.iter().find(|(start, _)| *start > row)).or(places.first())
        } else {
            (places.iter().rev().find(|(start, _)| *start < row)).or(places.last())
        };
        let (_, id) = found.expect("there is an open comment");
        go(open, id, shell);
        shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    }

    /// Moves a thread to the lines the user points at.
    pub(crate) fn attach(&self, id: &ThreadId, shell: &Shell) -> Result<(), CommandError> {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let target = self.target(state, shell).map_err(CommandError::failed)?;
        if state.home_of(id) != Some(target.file.home.name.as_str()) {
            return Err(CommandError::failed(
                "The comment belongs to another repository",
            ));
        }
        for open in state.documents.values_mut() {
            open.places.remove(id);
        }
        let Some(open) = state.documents.get_mut(&target.document) else {
            return Ok(());
        };
        let text = open.text.to_string();
        let lines = Source::new(&text).anchor(target.rows.clone());
        open.places.insert(id.clone(), Place::At(target.rows));
        // An answer that is still to come does not know of this.
        open.asked.remove(id);
        let mut changes = vec![(id.clone(), Change::Lines(lines))];
        if (state.thread(id)).is_some_and(|thread| thread.path != target.file.path) {
            changes.insert(0, (id.clone(), Change::Move(target.file.path)));
        }
        self.change(state, changes);
        Ok(())
    }

    /// Puts the listed comments on the clipboard, as Markdown.
    pub(crate) fn copy(&self, shell: &mut Shell) -> Result<(), CommandError> {
        let model = self.pane(shell);
        let cards: usize = model.files.iter().map(|file| file.cards.len()).sum();
        if cards == 0 {
            return Err(CommandError::failed("No comments are listed"));
        }
        shell.ask_desktop(DesktopRequest::Copy(markdown(&model.files)));
        shell.set_status(format!("Copied {}", counted(cards, "comment")));
        Ok(())
    }

    /// Lists the comments of the active file or of the whole repository.
    pub(crate) fn show(&self, scope: Scope) {
        let mut state = self.state.borrow_mut();
        state.scope = scope;
        // Files may have changed since they were last looked through.
        state.survey = Survey::default();
        state.revision += 1;
    }

    /// Lists settled comments too, or leaves them out.
    pub(crate) fn show_resolved(&self, show: bool) {
        let mut state = self.state.borrow_mut();
        state.show_resolved = show;
        state.revision += 1;
    }

    /// What the pane shows now.
    pub(crate) fn pane(&self, shell: &Shell) -> PaneModel {
        let state = self.state.borrow();
        let target = self.target(&state, shell);
        let active = state.at_caret(shell).cloned();
        let files = state.files(shell);
        let hidden = if state.show_resolved {
            0
        } else {
            (state.listed(shell).iter())
                .filter(|(_, thread)| thread.resolved)
                .count()
        };
        let hint = match (state.scope, &target) {
            (Scope::All, _) => "There are no comments in this repository.".to_owned(),
            (Scope::File, Ok(_)) => "There are no comments in this file.".to_owned(),
            (Scope::File, Err(reason)) => format!("{reason}."),
        };
        let kept = (state.home.as_ref()).and_then(|home| state.kept.get(&home.name));
        let add = (target.as_ref().ok())
            .and_then(|target| {
                let id = state.answered(target, shell)?;
                let said = !state.thread(id)?.entries.is_empty();
                said.then(|| state.documents.get(&target.document)?.rows(id))?
            })
            .map(lines);
        PaneModel {
            scope: state.scope,
            show_resolved: state.show_resolved,
            hidden,
            target: target.map(|target| lines(&target.rows)),
            add,
            assistant: self.assistant.name(ask::MODEL).map(Rc::from),
            reviews: self.reviewed(shell),
            review: state.review.as_ref().map(Review::state),
            files,
            active,
            focus: state.focus.clone(),
            hint,
            notice: state.notice.clone(),
            problems: kept.map_or_else(Rc::default, |kept| Rc::clone(&kept.problems)),
        }
    }
}

impl State {
    /// Takes over the threads of a home as they are on disk after `written`
    /// changes. Threads that were changed here since stay as they are.
    fn read(
        &mut self,
        home: &str,
        mut threads: BTreeMap<ThreadId, Thread>,
        problems: Vec<String>,
        written: u64,
    ) {
        let kept = self.kept.entry(home.to_owned()).or_default();
        kept.changed.retain(|_, change| *change > written);
        threads.retain(|id, _| !kept.changed.contains_key(id));
        let before = std::mem::take(&mut kept.threads);
        for (id, thread) in &before {
            if kept.changed.contains_key(id) || thread.entries.is_empty() {
                threads.insert(id.clone(), thread.clone());
            }
        }
        for draft in self.saved_drafts.extract_if(.., |draft| draft.home == home) {
            let id = ThreadId::named(draft.id);
            if let Some(thread) = draft.thread {
                threads.entry(id.clone()).or_insert(thread);
            }
            if threads.contains_key(&id) {
                let draft = Draft {
                    rewrites: draft.rewrites,
                    text: draft.text,
                };
                self.drafts.insert(id, draft);
            }
        }
        // Lines that were not found may be found now that they are others.
        for open in self.documents.values_mut() {
            open.places.retain(|id, place| {
                let same = || {
                    let lines = |threads: &BTreeMap<ThreadId, Thread>| {
                        threads.get(id).map(|thread| thread.lines.clone())
                    };
                    lines(&before) == lines(&threads)
                };
                place.rows().is_some() || same()
            });
        }
        kept.threads = threads;
        kept.problems = problems.into();
        kept.revision += 1;
    }

    /// Opens a text field in a thread and lets it take the keyboard. A field
    /// that is open for the same purpose keeps its text.
    fn write_in(&mut self, id: &ThreadId, rewrites: Option<DateTime<Utc>>) {
        let text = (rewrites.zip(self.thread(id)))
            .and_then(|(written, thread)| {
                (thread.entries.iter()).find(|entry| entry.written == written)
            })
            .map_or_else(String::new, |entry| entry.text.clone());
        let draft = Draft { rewrites, text };
        if self
            .drafts
            .get(id)
            .is_none_or(|open| open.rewrites != rewrites)
        {
            self.drafts.insert(id.clone(), draft);
        }
        self.focus_field(id);
    }

    /// The threads the pane can list, with settled ones.
    fn listed(&self, shell: &Shell) -> Vec<(&ThreadId, &Thread)> {
        let file = match self.scope {
            Scope::All => None,
            Scope::File => {
                let open = (shell.active_document())
                    .and_then(|document| self.documents.get(&document.id)?.file.as_ref());
                match open {
                    Some(file) => Some(file.path.as_str()),
                    None => return Vec::new(),
                }
            }
        };
        (self.home.iter())
            .filter_map(|home| self.kept.get(&home.name))
            .flat_map(|kept| &kept.threads)
            .filter(|(_, thread)| file.is_none_or(|path| thread.path == path))
            .collect()
    }

    /// The cards of the listed threads, by file.
    fn files(&self, shell: &Shell) -> Rc<[FileCards]> {
        let now = now();
        let listed = Listed {
            revision: self.revision,
            scope: self.scope,
            document: shell.active_document().map(|document| document.id),
            minute: now.timestamp() / 60,
        };
        if let Some((built, files)) = &*self.cards.borrow()
            && *built == listed
        {
            return Rc::clone(files);
        }
        // Whether the code is missing, and its lines.
        type Order = (bool, usize, usize);
        let mut files: BTreeMap<&str, Vec<(Order, Card)>> = BTreeMap::new();
        for (id, thread) in self.listed(shell) {
            let draft = self.drafts.get(id);
            if thread.resolved && !self.show_resolved && draft.is_none() {
                continue;
            }
            let text;
            let lines = match self.document_of(id) {
                Some((_, open)) => match open.rows(id) {
                    Some(rows) => {
                        text = rows_of(open, rows);
                        Lines::Open(rows.clone(), &text)
                    }
                    None => Lines::Missing,
                },
                None => match &self.survey.rows {
                    Some(rows) => rows.get(id).cloned().map_or(Lines::Missing, Lines::Closed),
                    None => {
                        let first = thread.lines.line.saturating_sub(1);
                        Lines::Closed(first..first + thread.lines.code.len())
                    }
                },
            };
            let order = match &lines {
                Lines::Open(rows, _) | Lines::Closed(rows) => (false, rows.start, rows.end),
                Lines::Missing => (true, thread.lines.line, 0),
            };
            let asked = self.questions.get(id).map(|question| &question.state);
            let card = Card::new(id, thread, &lines, (draft, asked), now);
            files.entry(&thread.path).or_default().push((order, card));
        }
        let mut files: Vec<_> = (files.into_iter())
            .map(|(path, mut cards)| {
                cards.sort_by_key(|(order, _)| *order);
                FileCards {
                    path: path.to_owned(),
                    cards: cards.into_iter().map(|(_, card)| card).collect(),
                }
            })
            .collect();
        // Files in which great harm is done come first.
        let is_critical = |card: &Card| card.critical && !card.resolved;
        files.sort_by_key(|file| !file.cards.iter().any(is_critical));
        let files: Rc<[FileCards]> = files.into();
        *self.cards.borrow_mut() = Some((listed, Rc::clone(&files)));
        files
    }
}

impl DocumentObserver for Comments {
    fn update_documents(&self, cx: &mut CommandContext<'_>) {
        self.follow_documents(cx.shell);
        self.tint(cx);
        self.count(cx);
    }

    fn files_moved(&self, source: &Path, destination: &Path, _: &mut CommandContext<'_>) {
        let projects = self.workspace.project_names();
        let mut state = self.state.borrow_mut();
        state.moves.push_back(FindMoved {
            from: source.into(),
            to: destination.into(),
            projects: projects.into_iter().map(|(root, _)| root).collect(),
            is_saved: false,
        });
        self.move_next(&mut state);
    }

    /// Remembers the lines as they are in the file now.
    fn document_saved(&self, path: &Path, cx: &mut CommandContext<'_>) {
        self.follow_documents(cx.shell);
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let mut changes = Vec::new();
        for document in cx.shell.documents() {
            let saved = (document.provider.session())
                .is_some_and(|session| session.path() == path && !session.status().dirty);
            let Some(open) = (state.documents.get(&document.id)).filter(|_| saved) else {
                continue;
            };
            let text = open.text.to_string();
            let source = Source::new(&text);
            for (id, place) in &open.places {
                let Some(thread) = state.thread(id) else {
                    continue;
                };
                let change = match place {
                    Place::At(rows) => Change::Lines(source.anchor(rows.clone())),
                    Place::Gone {
                        lines,
                        deleted: true,
                    } => Change::Delete(lines.clone()),
                    Place::Gone { .. } => continue,
                };
                let mut after = thread.clone();
                change.apply(&mut after);
                if after != *thread {
                    changes.push((id.clone(), change));
                }
            }
        }
        self.change(state, changes);
    }

    /// Looks for the comments anew after another program changed the file.
    /// Their lines may be back as they once were.
    fn document_reloaded(&self, path: &Path, cx: &mut CommandContext<'_>) {
        self.follow_documents(cx.shell);
        let mut state = self.state.borrow_mut();
        let State {
            documents, kept, ..
        } = &mut *state;
        for (document, open) in documents {
            let Some(file) = open.file.as_ref().filter(|_| open.path == path) else {
                continue;
            };
            let Some(kept) = kept.get(&file.home.name) else {
                continue;
            };
            let wanted = open.places.keys().cloned().collect();
            self.look_for(*document, open, kept, wanted);
        }
    }
}

impl SessionState for Comments {
    fn save(&self) -> Value {
        let state = self.state.borrow();
        let drafts = (state.drafts.iter())
            .filter(|(_, draft)| !draft.text.trim().is_empty())
            .filter_map(|(id, draft)| {
                Some(SavedDraft {
                    home: state.home_of(id)?.to_owned(),
                    id: id.as_str().to_owned(),
                    thread: (state.thread(id))
                        .filter(|thread| thread.entries.is_empty())
                        .cloned(),
                    rewrites: draft.rewrites,
                    text: draft.text.clone(),
                })
            });
        let drafts: Vec<_> = drafts.chain(state.saved_drafts.iter().cloned()).collect();
        serde_json::json!({
            "all_files": state.scope == Scope::All,
            "show_resolved": state.show_resolved,
            "drafts": drafts,
            "review": state.choices,
        })
    }

    fn restore(&self, saved: &Value, _reopen: bool, _cx: &mut CommandContext<'_>) {
        let mut state = self.state.borrow_mut();
        if saved["all_files"] == Value::Bool(true) {
            state.scope = Scope::All;
        }
        state.show_resolved = saved["show_resolved"] == Value::Bool(true);
        state.choices = serde_json::from_value(saved["review"].clone()).unwrap_or_default();
        state.saved_drafts = serde_json::from_value(saved["drafts"].clone()).unwrap_or_default();
        state.revision += 1;
    }
}

/// Asks a question and passes the answer on, unless the question is dropped before.
fn ask_host<W: Work<Request = Never, Event = Never>>(
    host: &Host,
    question: W,
    then: impl FnOnce(&Comments, W::Answer, &mut CommandContext<'_>) + 'static,
) -> Running {
    host.ask(question, move |answer, cx| {
        if let Some(comments) = cx.services.get::<Comments>() {
            then(&comments, answer, cx);
        }
    })
}

/// Whether the editor of a document has changes that are not on disk.
fn is_unsaved(document: DocumentId, shell: &Shell) -> bool {
    (shell.document(document))
        .and_then(|document| document.provider.session())
        .is_some_and(|session| session.status().dirty)
}

/// The time now, to the millisecond, which is precise enough to tell remarks
/// apart and short to read in a file.
fn now() -> DateTime<Utc> {
    let now = DateTime::<Utc>::from(std::time::SystemTime::now());
    DateTime::from_timestamp_millis(now.timestamp_millis()).unwrap_or(now)
}

/// The file at `path` as its comments name it, once that is known.
fn file(directories: &Directories, path: &Path) -> Option<File> {
    let Directory::Found(home, inside) = directories.get(path.parent()?)? else {
        return None;
    };
    let parts: Vec<_> = (inside.join(path.file_name()?).iter())
        .map(|part| part.to_string_lossy().into_owned())
        .collect();
    Some(File {
        home: Rc::clone(home),
        path: parts.join("/"),
    })
}

/// Goes to the first line of a thread in an open document.
fn go(open: &Open, id: &ThreadId, shell: &mut Shell) {
    if let Some(point) = start(open, id) {
        open_source(shell, &open.path, point);
    }
}

/// The first line of a thread in an open document. A thread whose lines are not
/// there leads to where they were.
fn start(open: &Open, id: &ThreadId) -> Option<TextPoint> {
    let line = match open.places.get(id)? {
        Place::At(rows) => rows.start + 1,
        Place::Gone { lines, .. } => {
            let last = open.text.len_lines(ropey::LineType::LF);
            lines.line.clamp(1, last)
        }
    };
    Some(TextPoint::new(line, 1))
}

/// The file and the line that a link such as `src/main.rs:12` or
/// `src/main.rs#L12-L20` names. Without a line it is the first one.
fn linked_line(link: &str) -> (&str, usize) {
    let name = link.rfind('/').map_or(0, |slash| slash + 1);
    (["#L", ":"].into_iter())
        .find_map(|mark| {
            let at = name + link[name..].find(mark)?;
            let digits = link[at + mark.len()..].split(|c: char| !c.is_ascii_digit());
            Some((&link[..at], digits.into_iter().next()?.parse().ok()?))
        })
        .unwrap_or((link, 1))
}

/// The text of `rows` of an open document.
fn rows_of(open: &Open, rows: &Range<usize>) -> Vec<String> {
    (open.text.lines_at(rows.start, ropey::LineType::LF))
        .take(rows.len())
        .map(|line| line.to_string().trim_end_matches(['\r', '\n']).to_owned())
        .collect()
}

/// The comments as text for people and for other programs.
fn markdown(files: &[FileCards]) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    for file in files {
        for card in &file.cards {
            let (first, last) = (card.rows.start + 1, card.rows.end);
            let _ = write!(text, "## {}:{first}", file.path);
            if last > first {
                let _ = write!(text, "-{last}");
            }
            text.push_str(if card.resolved {
                " (resolved)\n\n"
            } else {
                "\n\n"
            });
            let more = if card.more == 0 { "" } else { "…\n" };
            // The fence has to be longer than any in the code.
            let ticks = (card.code.iter())
                .map(|line| line.trim_start().chars().take_while(|c| *c == '`').count());
            let fence = "`".repeat(ticks.max().map_or(3, |most| 3.max(most + 1)));
            let _ = write!(text, "{fence}\n{}\n{more}{fence}\n\n", card.code.join("\n"));
            for said in &card.entries {
                let _ = write!(text, "**{}**: {}\n\n", said.author, said.text.trim());
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane::{Code, Said};

    #[test]
    fn exported_code_keeps_its_own_fences() {
        let card = Card {
            id: ThreadId::named("a"),
            rows: 2..5,
            state: Code::Same,
            code: vec!["/// ```".into(), "````text".into()],
            more: 1,
            resolved: true,
            critical: false,
            topic: None,
            unasked: false,
            unread: false,
            entries: vec![Said {
                written: now(),
                author: "You".into(),
                own: true,
                when: String::new(),
                text: "Why?\n".into(),
            }],
            asked: None,
            draft: None,
        };
        let files = [FileCards {
            path: "src/a.rs".into(),
            cards: vec![card],
        }];
        assert_eq!(
            markdown(&files),
            "## src/a.rs:3-5 (resolved)\n\n`````\n/// ```\n````text\n…\n`````\n\n**You**: Why?\n\n"
        );
    }

    #[test]
    fn links_name_files_and_lines() {
        for (link, place) in [
            ("src/main.rs", ("src/main.rs", 1)),
            ("src/main.rs:12", ("src/main.rs", 12)),
            ("main.rs:12:5", ("main.rs", 12)),
            ("src/main.rs#L3-L9", ("src/main.rs", 3)),
            ("a:1/README.md#top", ("a:1/README.md#top", 1)),
        ] {
            assert_eq!(linked_line(link), place, "{link}");
        }
    }
}
