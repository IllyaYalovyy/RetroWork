//! Reviews by the assistant: of the changes in front, and of other code. The user
//! chooses in a dialog what is reviewed and for which topics. What it finds becomes
//! comments.

use std::collections::VecDeque;

use retrowork_platform::{
    ChooserModel, ChooserRow, FieldInput, FieldValue, FormField, RowKind, Tone, counted,
    review::ReviewModel,
};
use retrowork_projects::OpenProject;

use super::*;
use crate::{
    VIEW_REVIEW,
    code::{ListCode, Listing, ReadCode},
    pane::Reviewed,
    topic::Topic,
    window::{
        aim::{Aim, NO_AIM},
        code::{self, MAX_FILE, Parts, Subject, Told as ToldFile},
        review::{Amount, Finding},
    },
};

/// The fields of the dialog.
const FIELD_TOPICS: &str = "topics";
const FIELD_WISH: &str = "wish";

const NOT_OPEN: &str = "Open the review of your changes first";
const NO_CHANGES: &str = "There are no changes to review";

/// How many questions of one review are answered at the same time.
const AT_ONCE: usize = 3;

/// A review until the user puts away what came of it.
pub(super) enum Review {
    Changes(ChangesReview),
    Code(Box<CodeReview>),
    /// It is over, with this result. It can be repeated if it kept back earlier
    /// remarks.
    Done(String, Option<Repeat>),
}

/// What to review again as if there were no earlier remarks.
pub(super) enum Repeat {
    Changes(PathBuf, Aim),
    Code(Chosen, Aim),
}

impl Review {
    /// Tells the result of a review, which can be repeated in this way.
    fn done(report: &Report, repeat: Repeat, shell: &mut Shell) -> Self {
        let summary = report.summary();
        shell.set_status(summary.clone());
        let Amount {
            earlier, elsewhere, ..
        } = report.read;
        Self::Done(summary, (earlier + elsewhere > 0).then_some(repeat))
    }

    /// How far it is.
    pub(super) fn state(&self) -> Asked {
        match self {
            Self::Changes(review) => review.question.state.clone(),
            Self::Code(review) => review.state(),
            Self::Done(result, repeat) => Asked::Done {
                result: result.clone(),
                held_back: repeat.is_some(),
            },
        }
    }
}

/// How a review is made.
#[derive(Clone)]
struct Terms {
    aim: Aim,
    /// Whether the assistant is told what was remarked before.
    tells_earlier: bool,
}

/// A review of the changes in the worktree at `root`.
pub(super) struct ChangesReview {
    root: PathBuf,
    terms: Terms,
    question: Question,
}

/// Code that the user chose.
#[derive(Clone)]
pub(super) struct Chosen {
    home: Home,
    subject: Subject,
    parts: Parts,
}

/// A review of code. Its files go to the assistant in parts.
pub(super) struct CodeReview {
    chosen: Chosen,
    terms: Terms,
    /// The files of the parts that the assistant did not get yet.
    waiting: VecDeque<Vec<String>>,
    working: Vec<Part>,
    /// Why no more parts are reviewed.
    problem: Option<String>,
    report: Report,
}

/// Files that the assistant reviews now.
struct Part {
    number: u64,
    files: Vec<String>,
    /// The files as the assistant got them, once they were read.
    told: Vec<ToldFile>,
    amount: Amount,
    question: Option<Question>,
    _reading: Running,
}

impl CodeReview {
    fn state(&self) -> Asked {
        let parts = &self.chosen.parts.questions.len();
        let Report { by, subject, .. } = &self.report;
        let done = parts - self.waiting.len() - self.working.len();
        if let (Some(problem), true) = (&self.problem, self.working.is_empty()) {
            return Asked::Failed(match parts {
                1 => problem.clone(),
                _ => format!("{problem} ({done} of {parts} parts are done)"),
            });
        }
        match &self.working[..] {
            [part] if *parts == 1 => (part.question.as_ref()).map_or_else(
                || Asked::Working(format!("{by} reads the code…")),
                |question| question.state.clone(),
            ),
            _ => Asked::Working(format!(
                "{by} reviews {subject}: {done} of {parts} parts are done…"
            )),
        }
    }
}

/// What the assistant got of the changes in front.
struct Sent {
    home: Home,
    /// The changed files.
    files: Vec<Compared>,
    /// The changed files that it does not get, each with the reason.
    left_out: Vec<String>,
    amount: Amount,
}

/// What came out of a review.
#[derive(Default)]
struct Report {
    /// Who reviewed.
    by: String,
    /// What was reviewed.
    subject: String,
    aim: Aim,
    /// What the assistant has read of it.
    read: Amount,
    remarks: usize,
    /// The remarks on files outside of the project, which the output has.
    outside: usize,
    /// How many files with code were not sent, because they are too large, or are
    /// gone or have no text.
    too_large: usize,
    unreadable: usize,
    /// The changed files that were not sent, each with the reason.
    left_out: Vec<String>,
    /// What the answers are worth in US dollars, if that is known.
    price: Option<f64>,
}

impl Report {
    /// Tells it in words, the result first.
    fn summary(&self) -> String {
        let Self { by, subject, .. } = self;
        let Amount {
            files,
            lines,
            earlier,
            elsewhere,
        } = self.read;
        let beside = match (earlier, elsewhere) {
            (0, 0) => None,
            (0, elsewhere) => Some(counted(elsewhere, "earlier remark") + " on other files"),
            (earlier, 0) => Some(counted(earlier, "earlier remark")),
            (earlier, elsewhere) => Some(format!(
                "{} and {elsewhere} on other files",
                counted(earlier, "earlier remark")
            )),
        };
        let mut summary = match (self.remarks, beside) {
            _ if files == 0 => format!("Nothing of {subject} was sent to {by}"),
            (0, _) if self.outside > 0 => format!("{by} has no remarks on {subject}"),
            (0, None) => format!("{by} found nothing in {subject}"),
            (0, Some(beside)) => format!("{by} found nothing new in {subject} beside {beside}"),
            (remarks, None) => format!("{by} has {} on {subject}", counted(remarks, "remark")),
            (remarks, Some(beside)) => {
                let remarks = counted(remarks, "new remark");
                format!("{by} has {remarks} on {subject} beside {beside}")
            }
        };
        if self.outside > 0 {
            let outside = counted(self.outside, "remark");
            summary += &format!(". The output has {outside} on files outside of the project");
        }
        if files > 0 {
            let (files, lines) = (counted(files, "file"), counted(lines, "line"));
            summary += &format!(". It read {files} with {lines} for {}", self.aim.words());
        }
        let too_large = format!("of more than {} KB", MAX_FILE / 1024);
        let counts = [
            (self.too_large, &*too_large),
            (self.unreadable, "without readable text"),
        ];
        let left_out: Vec<_> = (counts.iter())
            .filter(|(count, _)| *count > 0)
            .map(|(count, why)| format!("{} {why}", counted(*count, "file")))
            .chain(self.left_out.iter().cloned())
            .collect();
        if !left_out.is_empty() {
            summary += &format!(". Left out: {}", left_out.join(", "));
        }
        if let Some(price) = self.price {
            summary += &format!(". That is worth ${price:.3}");
        }
        summary
    }
}

/// Something that the dialog lists.
enum Entry {
    /// The changes in the worktree with this root.
    Changes(PathBuf),
    Code(Subject),
}

impl Entry {
    fn changes_row(files: usize) -> ChooserRow {
        ChooserRow {
            label: "Changes".into(),
            note: "of the review in front".into(),
            detail: counted(files, "file"),
            kind: Some(RowKind::Folder),
            ..ChooserRow::default()
        }
    }
}

/// The dialog in which the user chooses what is reviewed.
#[derive(Default)]
pub(super) struct Choice {
    /// The root of the review in front and the number of its changed files, if the
    /// user wants to review these.
    changes: Option<(PathBuf, usize)>,
    /// The name of the home of what is listed, once it is known.
    home: Option<String>,
    /// The selected rows of the file that comes first.
    rows: Option<Range<usize>>,
    /// The name of the project, if the user works in one.
    project: Option<String>,
    /// Whether it is known what a review is worth.
    is_priced: bool,
    typed: String,
    /// Looks through the project.
    _looking: Option<Running>,
    /// The code of the project, while the comments on it are still read.
    found: Option<Listing>,
    /// The code of the project after that.
    listing: Option<Listing>,
    /// What is listed.
    entries: Vec<Entry>,
    shown: Rc<Vec<ChooserRow>>,
    /// Whether the user pressed Enter before anything was listed.
    is_submitted: bool,
}

impl Choice {
    /// Lists what matches the typed text: without any, first the changes.
    fn update(&mut self) {
        let is_typed = !self.typed.trim().is_empty();
        let changes = self.changes.clone().filter(|_| !is_typed);
        let (mut entries, mut rows) = (Vec::new(), Vec::new());
        if let Some((root, files)) = changes {
            rows.push(Entry::changes_row(files));
            entries.push(Entry::Changes(root));
        }
        if let Some(listing) = &self.listing {
            let found: Vec<_> = if is_typed {
                listing.matching(self.typed.trim())
            } else {
                (listing.around(self.rows.clone()).into_iter())
                    .map(|subject| (subject, Vec::new()))
                    .collect()
            };
            let folder = listing.home.root.file_name().unwrap_or_default();
            let folder = folder.to_string_lossy();
            let project = self.project.as_deref().unwrap_or(&folder);
            for (subject, letters) in found {
                rows.push(listing.row(&subject, &letters, project, self.is_priced));
                entries.push(Entry::Code(subject));
            }
        }
        self.shown = Rc::new(rows);
        self.entries = entries;
    }
}

impl Comments {
    /// What the assistant could review from here.
    pub(super) fn reviewed(&self, shell: &Shell) -> Option<Reviewed> {
        let has_changes =
            review::in_front(shell).is_some_and(|(_, changes)| review::changed(&changes) > 0);
        if has_changes {
            return Some(Reviewed::Changes);
        }
        (self.pointed_at(false, shell).ok()).map(|_| Reviewed::Code)
    }

    /// Why no review can start now.
    fn can_start(&self) -> Result<(), String> {
        if self.assistant.name(ask::MODEL).is_none() {
            return Err(NO_ASSISTANT.into());
        }
        match self.state.borrow().review.as_ref().map(Review::state) {
            Some(Asked::Working(_)) => Err(ASKED.into()),
            _ => Ok(()),
        }
    }

    /// Why the assistant cannot review the changes in front.
    pub(crate) fn can_review(&self, shell: &Shell) -> Result<(), String> {
        self.can_start()?;
        let (_, changes) = review::in_front(shell).ok_or(NOT_OPEN)?;
        match review::changed(&changes) {
            0 => Err(NO_CHANGES.into()),
            _ => Ok(()),
        }
    }

    /// Has the assistant comment on the changes in the worktree at `root`. If their
    /// review is closed or empty by now, what came of the last one stays.
    fn review_changes(
        &self,
        state: &mut State,
        root: PathBuf,
        terms: Terms,
        shell: &mut Shell,
    ) -> Result<(), String> {
        let changes = review::open_at(&root, shell).ok_or(NOT_OPEN)?;
        if review::changed(&changes) == 0 {
            return Err(NO_CHANGES.into());
        }
        let by = (self.assistant.signature(ask::MODEL)).unwrap_or_default();
        state.asked += 1;
        state.revision += 1;
        let number = state.asked;
        let put = self.put_changes(state, number, (&root, &changes), &terms, shell);
        let put = put.map_err(|reason| format!("Nothing was sent. {reason}"));
        state.review = Some(Review::Changes(ChangesReview {
            root,
            terms,
            question: Question::new(number, by, put, "changes"),
        }));
        shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    }

    /// Sends the changes to the assistant, with the remarks that were made on
    /// their files before. The old text of a file that was hidden counts, too.
    fn put_changes(
        &self,
        state: &State,
        number: u64,
        (root, changes): (&Path, &ReviewModel),
        terms: &Terms,
        shell: &Shell,
    ) -> Result<Listener, String> {
        let may_see = |file: &ReviewFile| {
            let mut paths = std::iter::once(&file.path).chain(&file.old_path);
            paths.try_for_each(|path| self.assistant.may_see(path))
        };
        let (files, hidden): (Vec<_>, Vec<_>) = (changes.files.iter())
            .map(|file| state.compared(file, shell))
            .filter(Compared::is_changed)
            .partition(|compared| may_see(&compared.file).is_ok());
        if let (true, Some(compared)) = (files.is_empty(), hidden.first()) {
            may_see(&compared.file)?;
        }
        // The user can be in another repository when the answer comes.
        let home = (state.directories.get(root))
            .and_then(|directory| Some(Home::clone(directory.home()?)))
            .ok_or(LOADING)?;
        let kept = state.kept.get(&home.name).ok_or(LOADING)?;
        let threads =
            (kept.threads.values()).filter(|thread| self.assistant.may_see(&thread.path).is_ok());
        let threads = threads.filter(|_| terms.tells_earlier);
        let paths: Vec<_> = files.iter().map(|told| told.file.file.clone()).collect();
        let reported = self.workspace.reported_on(&paths, shell);
        let (question, amount, mut left_out) = review::question(&files, threads, &reported)?;
        if !hidden.is_empty() {
            let hidden = counted(hidden.len(), "file");
            left_out.push(format!("{hidden} that the assistant may not see"));
        }
        if amount.files == 0 {
            return Err(format!("Left out: {}", left_out.join(", ")));
        }
        let topic = review::instructions(root.to_owned(), &review::CHANGES, &terms.aim);
        let mut listener = self.assistant.listen(&topic, &self.host)?;
        let sent = Sent {
            home,
            files,
            left_out,
            amount,
        };
        listener.ask(&question, move |heard, cx| {
            if let Some(comments) = cx.services.get::<Comments>() {
                comments.hear_about_changes(number, heard, &sent, cx.shell);
            }
        })?;
        Ok(listener)
    }

    /// Takes what the assistant does about the changes that were `sent`, and its
    /// answer.
    fn hear_about_changes(&self, number: u64, heard: Heard, sent: &Sent, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let is_it = |review: &mut Review| matches!(review, Review::Changes(review) if review.question.number == number);
        let Some(Review::Changes(mut review)) = state.review.take_if(is_it) else {
            return;
        };
        state.revision += 1;
        if heard == Heard::Stopped {
            return;
        }
        let Some(answer) = review.question.hear(heard, &sent.home.root) else {
            state.review = Some(Review::Changes(review));
            return;
        };
        let mut report = Report {
            by: review.question.by.clone(),
            subject: "the changes".into(),
            aim: review.terms.aim.clone(),
            read: sent.amount,
            left_out: sent.left_out.clone(),
            ..Report::default()
        };
        // The lines of a file that is gone are those that it had.
        let text = |path: &str| {
            let Compared { file, .. } = sent.files.iter().find(|told| told.file.path == path)?;
            file.working.as_deref().or(file.base.as_deref())
        };
        let taken = answer
            .and_then(|answer| self.take(state, &sent.home, text, answer, &mut report, shell));
        state.review = Some(match taken {
            Ok(()) => {
                let repeat = Repeat::Changes(review.root, review.terms.aim);
                Review::done(&report, repeat, shell)
            }
            Err(problem) => {
                review.question.state = Asked::Failed(problem);
                Review::Changes(review)
            }
        });
    }

    /// Makes comments of what the assistant found, on the lines of the texts that
    /// it was `told`. What is about files outside of the project goes to the
    /// output. Counts them in the `report`.
    fn take<'a>(
        &self,
        state: &mut State,
        home: &Home,
        told: impl Fn(&str) -> Option<&'a str>,
        answer: Answer,
        report: &mut Report,
        shell: &Shell,
    ) -> Result<(), String> {
        let price = answer.price;
        let findings = review::findings(answer, &report.aim)?;
        if let Some(price) = price {
            *report.price.get_or_insert_default() += price;
        }
        let in_front = (shell.active_document())
            .and_then(|document| state.documents.get(&document.id)?.file.as_ref())
            .filter(|file| file.home.name == home.name)
            .map(|file| file.path.clone());
        let mut unread = Vec::new();
        for finding in findings {
            if let Some(path) = finding.path_below(&home.root) {
                if in_front.as_ref() != Some(&path) {
                    state.scope = Scope::All;
                }
                match told(&path) {
                    Some(text) => self.place(state, home, &report.by, text, path, finding),
                    None => unread.push((path, finding)),
                }
                report.remarks += 1;
            } else {
                let line = format!("{} on {}: {}", report.by, finding.file, finding.text);
                shell.output().append(&line, Tone::Warning);
                report.outside += 1;
            }
        }
        if !unread.is_empty() {
            self.place_in_files(home, &report.by, unread);
        }
        Ok(())
    }

    /// Starts threads with what the assistant found in files that it was not told.
    fn place_in_files(&self, home: &Home, by: &str, findings: Vec<(String, Finding)>) {
        let question = ReadCode {
            root: home.root.clone(),
            files: findings.iter().map(|(path, _)| path.clone()).collect(),
        };
        let (home, by) = (home.clone(), by.to_owned());
        ask_host(&self.host, question, move |comments, texts, _| {
            let mut state = comments.state.borrow_mut();
            for (path, finding) in findings {
                // Without any text the remark still counts, and is listed with the name.
                let text = texts.get(&path).map_or("", String::as_str);
                comments.place(&mut state, &home, &by, text, path, finding);
            }
        })
        .detach();
    }

    /// Starts a thread with what the assistant found in lines of the file at
    /// `path` that has this `text`.
    fn place(
        &self,
        state: &mut State,
        home: &Home,
        by: &str,
        text: &str,
        path: String,
        finding: Finding,
    ) {
        let source = Source::new(text);
        let lines = source.anchor(finding.rows(source.len()));
        let remark = Remark {
            by: by.to_owned(),
            topic: finding.topic(),
            text: finding.text,
            critical: finding.critical,
            unasked: false,
        };
        self.begin(state, home, (ThreadId::unique(), path, lines), remark);
    }

    /// Goes on with a review that ended without a result. One that kept back earlier
    /// remarks is made again as if there were none. If that cannot start, nothing
    /// changes.
    pub(crate) fn review_again(&self, shell: &mut Shell) -> Result<(), CommandError> {
        self.can_start().map_err(CommandError::failed)?;
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let afresh = |aim| Terms {
            aim,
            tells_earlier: false,
        };
        let changes = match &state.review {
            Some(Review::Changes(review)) => Some((review.root.clone(), review.terms.clone())),
            Some(Review::Done(_, Some(Repeat::Changes(root, aim)))) => {
                Some((root.clone(), afresh(aim.clone())))
            }
            _ => None,
        };
        if let Some((root, terms)) = changes {
            return self
                .review_changes(state, root, terms, shell)
                .map_err(CommandError::failed);
        }
        match state.review.take() {
            Some(Review::Code(mut review)) => {
                review.problem = None;
                // The user may have chosen another model meanwhile.
                review.report.by = (self.assistant.signature(ask::MODEL)).unwrap_or_default();
                state.revision += 1;
                self.go_on(state, *review, shell);
            }
            Some(Review::Done(_, Some(Repeat::Code(chosen, aim)))) => {
                self.review_code(state, chosen, afresh(aim), shell);
            }
            other => state.review = other,
        }
        Ok(())
    }

    /// Ends the review, or puts away what came of it. Its remarks stay.
    pub(crate) fn stop_review(&self) {
        let mut state = self.state.borrow_mut();
        state.review = None;
        state.revision += 1;
    }

    /// What the user points at: the item of the highlighted row if they are in a
    /// project tree, else the file in front with its selected rows, or else the
    /// project.
    fn pointed_at(
        &self,
        in_tree: bool,
        shell: &Shell,
    ) -> Result<(PathBuf, Option<Range<usize>>), String> {
        if in_tree {
            let path = self.workspace.highlighted_path();
            return path
                .map(|path| (path, None))
                .ok_or_else(|| "Select a file, a folder, a module or a package".into());
        }
        let project = || Some((self.workspace.project()?.root.clone(), None));
        (source_in_front(shell).or_else(project))
            .ok_or_else(|| "Open a project or a file first".into())
    }

    /// Why the user cannot choose code for a review now.
    pub(crate) fn can_choose_code(&self, in_tree: bool, shell: &Shell) -> Result<(), String> {
        self.can_start()?;
        self.pointed_at(in_tree, shell).map(|_| ())
    }

    /// Opens the dialog in which the user chooses code for a review. What they
    /// point at comes first.
    pub(crate) fn choose_code(&self, in_tree: bool, shell: &mut Shell) -> Result<(), CommandError> {
        let at = (self.can_choose_code(in_tree, shell))
            .and_then(|()| self.pointed_at(in_tree, shell))
            .map_err(CommandError::failed)?;
        self.open_choice(at, None, shell);
        Ok(())
    }

    /// Opens the same dialog with the changes in front as the first choice.
    pub(crate) fn choose_changes(&self, shell: &mut Shell) -> Result<(), CommandError> {
        self.can_review(shell).map_err(CommandError::failed)?;
        let Some((root, changes)) = review::in_front(shell) else {
            return Ok(());
        };
        let files = review::changed(&changes);
        let at = source_in_front(shell).unwrap_or_else(|| (root.clone(), None));
        self.open_choice(at, Some((root, files)), shell);
        Ok(())
    }

    fn open_choice(
        &self,
        (at, rows): (PathBuf, Option<Range<usize>>),
        changes: Option<(PathBuf, usize)>,
        shell: &mut Shell,
    ) {
        let project = (self.workspace.open_projects().into_iter())
            .filter(|project| at.starts_with(&project.root))
            .max_by_key(|project| project.root.components().count());
        let mut state = self.state.borrow_mut();
        let not_own = |project: &OpenProject| {
            (project.generated.iter().chain(&project.dependencies))
                .map(|path| project.root.join(path))
                .collect()
        };
        let question = ListCode {
            at: at.into(),
            skipped: project.as_ref().map(not_own).unwrap_or_default(),
            project: project.as_ref().map(|project| project.root.clone()),
            projects: Arc::clone(&state.projects),
        };
        let looking = ask_host(&self.host, question, |comments, listing, cx| {
            comments.listed(listing, cx.shell);
        });
        let home = (changes.as_ref())
            .and_then(|(root, _)| state.directories.get(root)?.home())
            .map(|home| home.name.clone());
        state.choice = Choice {
            changes,
            home,
            rows,
            project: project.map(|project| project.name),
            is_priced: self.assistant.signature(ask::MODEL).as_deref() == Some(code::PRICED),
            _looking: Some(looking),
            ..Choice::default()
        };
        state.choice.update();
        shell.show_view(ViewId::literal(VIEW_REVIEW));
    }

    /// What the dialog shows.
    pub(crate) fn choices(&self) -> ChooserModel {
        let state = self.state.borrow();
        let State {
            choice, choices, ..
        } = &*state;
        let (empty_hint, mut summary) = match &choice.listing {
            None => ("Looking for code…".to_owned(), String::new()),
            Some(listing) => (
                "No file with code matches".to_owned(),
                listing.summary(choice.is_priced),
            ),
        };
        let topics = Topic::OFFERED.map(|topic| {
            let name = topic.sought();
            let label = name[..1].to_uppercase() + &name[1..];
            (label, choices.topics.contains(&topic))
        });
        let topics = FormField::new(FIELD_TOPICS, "Look for", FieldValue::AnyOf(topics.into()));
        // The words belong to the project, which has to be known first.
        let wish = choice.home.as_ref().map(|home| {
            let hint = "What else matters to you in this project";
            let value = FieldValue::text(choices.wish(home), hint);
            FormField::new(FIELD_WISH, "Also look for", value)
        });
        if (choice.home.as_ref()).is_some_and(|home| choices.aim(home).is_err()) {
            summary = NO_AIM.into();
        }
        ChooserModel {
            placeholder: "Part of the name of a file or a folder".into(),
            rows: Rc::clone(&choice.shown),
            busy: choice.listing.is_none(),
            empty_hint,
            fields: [topics].into_iter().chain(wish).collect(),
            summary,
            action: Some("Review"),
            ..ChooserModel::default()
        }
    }

    /// Takes over what the user wants reviews to look for.
    pub(crate) fn choose_aim(&self, field: &str, input: FieldInput) {
        let mut state = self.state.borrow_mut();
        let State {
            choice, choices, ..
        } = &mut *state;
        match (field, input) {
            (FIELD_TOPICS, FieldInput::Option(index)) => {
                if let Some(topic) = Topic::OFFERED.get(index)
                    && !choices.topics.remove(topic)
                {
                    choices.topics.insert(*topic);
                }
            }
            (FIELD_WISH, FieldInput::Text(text)) => {
                if let Some(home) = &choice.home {
                    choices.wishes.insert(home.clone(), text);
                    choices.wishes.retain(|_, wish| !wish.trim().is_empty());
                }
            }
            _ => {}
        }
    }

    /// Lists what matches the `typed` text in the dialog.
    pub(crate) fn narrow_choices(&self, typed: String) {
        let choice = &mut self.state.borrow_mut().choice;
        choice.typed = typed;
        choice.is_submitted = false;
        choice.update();
    }

    /// Takes over which code a project has.
    fn listed(&self, listing: Result<Listing, String>, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        match listing {
            Ok(listing) => {
                self.read_home(state, &listing.home.name);
                state.choice.found = Some(listing);
                self.show_listing(state, shell);
            }
            Err(problem) => {
                if shell.is_view_shown(VIEW_REVIEW) {
                    shell.close_dialog();
                }
                shell.report_failure(format!("Cannot look for code: {problem}"));
            }
        }
    }

    /// Shows the code that was found once the comments on it were read, which the
    /// assistant gets with it.
    pub(super) fn show_listing(&self, state: &mut State, shell: &mut Shell) {
        let kept = &state.kept;
        let is_read = |listing: &mut Listing| kept.contains_key(&listing.home.name);
        let Some(listing) = state.choice.found.take_if(is_read) else {
            return;
        };
        state.choice.home = Some(listing.home.name.clone());
        state.choice.listing = Some(listing);
        state.choice.update();
        if std::mem::take(&mut state.choice.is_submitted)
            && shell.is_view_shown(VIEW_REVIEW)
            && let Err(problem) = self.start(state, 0, shell)
        {
            shell.report_failure(problem);
        }
    }

    /// Has the assistant review the entry `index` of the dialog. If nothing is
    /// listed yet, that waits.
    pub(crate) fn choose(&self, index: usize, shell: &mut Shell) -> Result<(), CommandError> {
        let mut state = self.state.borrow_mut();
        self.start(&mut state, index, shell)
            .map_err(CommandError::failed)
    }

    fn start(&self, state: &mut State, index: usize, shell: &mut Shell) -> Result<(), String> {
        let choice = &mut state.choice;
        let Some(entry) = choice.entries.get(index) else {
            if choice.listing.is_none() {
                choice.is_submitted = true;
                return Ok(());
            }
            return Err("No file with code matches".into());
        };
        let aim = |home: &str| {
            let aim = state.choices.aim(home)?;
            Ok::<_, String>(Terms {
                aim,
                tells_earlier: true,
            })
        };
        match entry {
            Entry::Changes(root) => {
                let (root, home) = (root.clone(), choice.home.as_ref().ok_or(LOADING)?);
                let terms = aim(home)?;
                shell.close_dialog();
                self.review_changes(state, root, terms, shell)
            }
            Entry::Code(subject) => {
                let listing = choice.listing.as_ref().ok_or(LOADING)?;
                let terms = aim(&listing.home.name)?;
                let chosen = Chosen {
                    home: listing.home.clone(),
                    parts: listing.parts(subject),
                    subject: subject.clone(),
                };
                shell.close_dialog();
                self.review_code(state, chosen, terms, shell);
                Ok(())
            }
        }
    }

    /// Has the assistant comment on code.
    fn review_code(&self, state: &mut State, chosen: Chosen, terms: Terms, shell: &mut Shell) {
        let review = CodeReview {
            waiting: chosen.parts.questions.clone().into(),
            working: Vec::new(),
            problem: None,
            report: Report {
                by: (self.assistant.signature(ask::MODEL)).unwrap_or_default(),
                subject: chosen.subject.name(),
                aim: terms.aim.clone(),
                too_large: chosen.parts.too_large,
                ..Report::default()
            },
            chosen,
            terms,
        };
        shell.show_view(ViewId::literal(VIEW_COMMENTS));
        state.revision += 1;
        self.go_on(state, review, shell);
    }

    /// Has the next parts of a review read, as many as are answered at the same
    /// time. After the last one the review is over.
    fn go_on(&self, state: &mut State, mut review: CodeReview, shell: &mut Shell) {
        while review.problem.is_none()
            && review.working.len() < AT_ONCE
            && let Some(files) = review.waiting.pop_front()
        {
            state.asked += 1;
            let number = state.asked;
            let root = &review.chosen.home.root;
            let unsaved = |path: &String| {
                let file = root.join(path);
                let (_, open) = (state.documents.iter())
                    .find(|(document, open)| open.path == file && is_unsaved(**document, shell))?;
                Some((path.clone(), open.text.clone()))
            };
            let unsaved: BTreeMap<_, _> = files.iter().filter_map(unsaved).collect();
            let on_disk = files.iter().filter(|path| !unsaved.contains_key(*path));
            let question = ReadCode {
                root: root.clone(),
                files: on_disk.cloned().collect(),
            };
            let wanted = files.clone();
            let read = move |comments: &Self, on_disk, cx: &mut CommandContext<'_>| {
                let told = ToldFile::new(wanted, unsaved, on_disk);
                comments.put_part(&mut comments.state.borrow_mut(), number, told, cx.shell);
            };
            review.working.push(Part {
                number,
                files,
                told: Vec::new(),
                amount: Amount::default(),
                question: None,
                _reading: ask_host(&self.host, question, read),
            });
        }
        let is_over = review.working.is_empty() && review.waiting.is_empty();
        state.review = Some(if is_over {
            let repeat = Repeat::Code(review.chosen, review.terms.aim);
            Review::done(&review.report, repeat, shell)
        } else {
            Review::Code(Box::new(review))
        });
    }

    /// Takes the review out of the state together with its part `number`, if the
    /// assistant still works on that.
    fn part(state: &mut State, number: u64) -> Option<(CodeReview, Part)> {
        let is_there = |review: &mut Review| match review {
            Review::Code(review) => review.working.iter().any(|part| part.number == number),
            Review::Changes(_) | Review::Done(..) => false,
        };
        let Some(Review::Code(mut review)) = state.review.take_if(is_there) else {
            return None;
        };
        let index = review
            .working
            .iter()
            .position(|part| part.number == number)?;
        let part = review.working.remove(index);
        Some((*review, part))
    }

    /// Puts the question about a part once its files were read.
    fn put_part(&self, state: &mut State, number: u64, told: Vec<ToldFile>, shell: &mut Shell) {
        let Some((mut review, mut part)) = Self::part(state, number) else {
            return;
        };
        let unread = part.files.len() - told.len();
        if told.is_empty() {
            review.report.unreadable += unread;
            return self.go_on(state, review, shell);
        }
        match self.ask_about(state, &review, number, &told, shell) {
            Ok((listener, amount)) => {
                review.report.unreadable += unread;
                let by = review.report.by.clone();
                part.question = Some(Question::new(number, by, Ok(listener), "code"));
                part.told = told;
                part.amount = amount;
                review.working.push(part);
            }
            Err(reason) => {
                review.waiting.push_front(part.files);
                (review.problem).get_or_insert_with(|| format!("Nothing was sent. {reason}"));
            }
        }
        self.go_on(state, review, shell);
    }

    /// Sends files to the assistant, with the remarks that were made on them
    /// before.
    fn ask_about(
        &self,
        state: &State,
        review: &CodeReview,
        number: u64,
        files: &[ToldFile],
        shell: &Shell,
    ) -> Result<(Listener, Amount), String> {
        let CodeReview { chosen, terms, .. } = review;
        let Home { root, name, .. } = &chosen.home;
        (self.assistant).may_see(chosen.home.visible_path(chosen.subject.as_ref()))?;
        let threads =
            (state.kept.get(name).ok_or(LOADING)?.threads.values()).filter(|_| terms.tells_earlier);
        let rows = match &chosen.subject {
            Subject::Rows(_, rows) => Some(rows),
            Subject::File(_) | Subject::Folder(_) => None,
        };
        let paths: Vec<_> = files.iter().map(|file| root.join(&file.path)).collect();
        let reported = self.workspace.reported_on(&paths, shell);
        let (question, amount) = code::question(files, rows, threads, (root, &reported));
        let topic = review::instructions(root.clone(), &review::CODE, &terms.aim);
        let mut listener = self.assistant.listen(&topic, &self.host)?;
        listener.ask(&question, move |heard, cx| {
            if let Some(comments) = cx.services.get::<Comments>() {
                comments.hear_about_part(number, heard, cx.shell);
            }
        })?;
        Ok((listener, amount))
    }

    /// Takes what the assistant does about a part, and its answer. A part without
    /// one can be tried again.
    fn hear_about_part(&self, number: u64, heard: Heard, shell: &mut Shell) {
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let Some((mut review, mut part)) = Self::part(state, number) else {
            return;
        };
        state.revision += 1;
        if heard == Heard::Stopped {
            // The other parts end with the review.
            return;
        }
        let root = &review.chosen.home.root;
        let answer = (part.question.as_mut()).and_then(|question| question.hear(heard, root));
        match answer {
            None => review.working.push(part),
            Some(answer) => {
                let CodeReview { chosen, report, .. } = &mut review;
                let told = |path: &str| {
                    let file = part.told.iter().find(|file| file.path == path)?;
                    Some(file.text.as_str())
                };
                let taken = answer
                    .and_then(|answer| self.take(state, &chosen.home, told, answer, report, shell));
                match taken {
                    Ok(()) => report.read += part.amount,
                    Err(problem) => {
                        review.waiting.push_front(part.files);
                        review.problem.get_or_insert(problem);
                    }
                }
            }
        }
        self.go_on(state, review, shell);
    }
}

/// The source file in front, with its selected rows.
fn source_in_front(shell: &Shell) -> Option<(PathBuf, Option<Range<usize>>)> {
    let session = shell.active_document()?.provider.analysis_session()?;
    Some((session.backing_path()?, session.selected_rows()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_without_remarks_says_why() {
        let mut aim = Aim::default();
        aim.topics.insert(Topic::Mistake);
        let mut report = Report {
            by: "Claude".into(),
            subject: "a.rs".into(),
            aim,
            read: Amount {
                files: 1,
                lines: 9,
                ..Amount::default()
            },
            ..Report::default()
        };
        let read = "It read 1 file with 9 lines for mistakes";
        let nothing = format!("Claude found nothing in a.rs. {read}");
        assert_eq!(report.summary(), nothing);
        report.read.earlier = 3;
        let nothing_new =
            format!("Claude found nothing new in a.rs beside 3 earlier remarks. {read}");
        assert_eq!(report.summary(), nothing_new);
    }
}
