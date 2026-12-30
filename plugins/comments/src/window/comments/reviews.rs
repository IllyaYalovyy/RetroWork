//! Reviews by the assistant: of the changes in front, and of code that the user
//! chooses in a dialog. What it finds becomes comments.

use std::collections::VecDeque;

use retrowork_platform::{ChooserModel, ChooserRow, Tone, counted, review::ReviewModel};
use retrowork_projects::OpenProject;

use super::*;
use crate::{
    VIEW_REVIEW,
    code::{ListCode, Listing, ReadCode},
    pane::Reviewed,
    window::{
        code::{self, Subject, Told as ToldFile},
        review::Finding,
    },
};

/// How many questions of one review are answered at the same time.
const AT_ONCE: usize = 3;

/// A review until the user puts away what came of it.
pub(super) enum Review {
    Changes(Question),
    Code(CodeReview),
    /// It is over, with this result.
    Done(String),
}

impl Review {
    /// Tells the result of a review.
    fn done(report: &Report, shell: &mut Shell) -> Self {
        let summary = report.summary();
        shell.set_status(summary.clone());
        Self::Done(summary)
    }

    /// How far it is.
    pub(super) fn state(&self) -> Asked {
        match self {
            Self::Changes(question) => question.state.clone(),
            Self::Code(review) => review.state(),
            Self::Done(summary) => Asked::Done(summary.clone()),
        }
    }
}

/// A review of code. Its files go to the assistant in parts.
pub(super) struct CodeReview {
    home: Home,
    /// The only rows that count in the only file.
    rows: Option<Range<usize>>,
    /// How many parts there are.
    parts: usize,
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
    question: Option<Question>,
    _reading: Running,
}

impl CodeReview {
    fn state(&self) -> Asked {
        let Self { parts, report, .. } = self;
        let Report { by, subject, .. } = report;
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
    /// The changed files, each with a flag that tells whether it is older on disk.
    files: Vec<(ReviewFile, bool)>,
    /// How many more changed, which it does not get because they are hidden.
    hidden: usize,
}

/// What came out of a review.
#[derive(Default)]
struct Report {
    /// Who reviewed.
    by: String,
    /// What was reviewed.
    subject: String,
    remarks: usize,
    /// The remarks on files outside of the project, which the output has.
    outside: usize,
    /// How many files were not reviewed.
    left_out: usize,
    /// How many more were not, because they are hidden.
    hidden: usize,
    /// What the answers are worth in US dollars, if that is known.
    price: Option<f64>,
}

impl Report {
    /// Tells it in words.
    fn summary(&self) -> String {
        let remarks = match self.remarks {
            0 => "no remarks".to_owned(),
            remarks => counted(remarks, "remark"),
        };
        let price = (self.price).map_or(String::new(), |price| format!(", worth ${price:.3}"));
        let mut summary = format!("{} has {remarks} on {}{price}", self.by, self.subject);
        if self.outside > 0 {
            let outside = counted(self.outside, "remark");
            summary += &format!(". The output has {outside} on files outside of the project");
        }
        if self.left_out > 0 {
            let left_out = counted(self.left_out, "file");
            summary += &format!(". It did not get {left_out}, too large or not readable");
        }
        if self.hidden > 0 {
            summary += &format!(". It did not get {}", counted(self.hidden, "hidden file"));
        }
        summary
    }
}

/// The dialog in which the user chooses code for a review.
#[derive(Default)]
pub(super) struct Choice {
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
    subjects: Vec<Subject>,
    shown: Rc<Vec<ChooserRow>>,
    /// Whether the user pressed Enter before anything was listed.
    is_submitted: bool,
}

impl Choice {
    /// Lists what matches the typed text.
    fn update(&mut self) {
        let Some(listing) = &self.listing else { return };
        let found: Vec<_> = match self.typed.trim() {
            "" => (listing.around(self.rows.clone()).into_iter())
                .map(|subject| (subject, Vec::new()))
                .collect(),
            typed => listing.matching(typed),
        };
        let folder = listing.home.root.file_name().unwrap_or_default();
        let folder = folder.to_string_lossy();
        let project = self.project.as_deref().unwrap_or(&folder);
        let row = |(subject, letters): &(Subject, Vec<usize>)| {
            listing.row(subject, letters, project, self.is_priced)
        };
        self.shown = Rc::new(found.iter().map(row).collect());
        self.subjects = found.into_iter().map(|(subject, _)| subject).collect();
    }
}

impl Comments {
    /// What the assistant could review from here.
    pub(super) fn reviewed(&self, shell: &Shell) -> Option<Reviewed> {
        let has_changes = review::in_front(shell)
            .is_some_and(|(_, changes)| changes.files.iter().any(|file| review::is_changed(file)));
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
        let (_, changes) =
            review::in_front(shell).ok_or("Open the review of your changes first")?;
        if !changes.files.iter().any(|file| review::is_changed(file)) {
            return Err("There are no changes to review".into());
        }
        Ok(())
    }

    /// Has the assistant comment on the changes in front.
    pub(crate) fn review(&self, shell: &mut Shell) -> Result<(), CommandError> {
        self.can_review(shell).map_err(CommandError::failed)?;
        let Some((root, changes)) = review::in_front(shell) else {
            return Ok(());
        };
        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let by = (self.assistant.signature(ask::MODEL)).unwrap_or_default();
        state.asked += 1;
        state.revision += 1;
        let number = state.asked;
        let put = self.put_changes(state, number, &root, &changes, shell);
        state.review = Some(Review::Changes(Question::new(number, by, put, "changes")));
        shell.show_view(ViewId::literal(VIEW_COMMENTS));
        Ok(())
    }

    /// Sends the changes to the assistant, with the remarks that were made on
    /// their files before. The old text of a file that was hidden counts, too.
    fn put_changes(
        &self,
        state: &State,
        number: u64,
        root: &Path,
        changes: &ReviewModel,
        shell: &Shell,
    ) -> Result<Listener, String> {
        let may_see = |file: &ReviewFile| {
            let mut paths = std::iter::once(&file.path).chain(&file.old_path);
            paths.try_for_each(|path| self.assistant.may_see(path))
        };
        let (files, hidden): (Vec<_>, Vec<_>) = (changes.files.iter())
            .map(|file| state.edited(file, shell))
            .filter(|(file, _)| review::is_changed(file))
            .partition(|(file, _)| may_see(file).is_ok());
        if let (true, Some((file, _))) = (files.is_empty(), hidden.first()) {
            may_see(file)?;
        }
        // The user can be in another repository when the answer comes.
        let home = (state.directories.get(root))
            .and_then(|directory| Some(Home::clone(directory.home()?)))
            .ok_or(LOADING)?;
        let kept = state.kept.get(&home.name).ok_or(LOADING)?;
        let threads =
            (kept.threads.values()).filter(|thread| self.assistant.may_see(&thread.path).is_ok());
        let question = review::question(&files, threads)?;
        let topic = review::topic(root.to_owned(), review::CHANGES);
        let mut listener = self.assistant.listen(&topic, &self.host)?;
        let sent = Sent {
            home,
            files,
            hidden: hidden.len(),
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
        let Some(Review::Changes(question)) = &mut state.review else {
            return;
        };
        if question.number != number {
            return;
        }
        state.revision += 1;
        let Some(answer) = question.hear(heard, &sent.home.root) else {
            return;
        };
        let mut report = Report {
            by: question.by.clone(),
            subject: "the changes".into(),
            hidden: sent.hidden,
            ..Report::default()
        };
        // The lines of a file that is gone are those that it had.
        let text = |path: &str| {
            let (file, _) = sent.files.iter().find(|(file, _)| file.path == path)?;
            file.working.as_deref().or(file.base.as_deref())
        };
        let taken = answer
            .and_then(|answer| self.take(state, &sent.home, text, answer, &mut report, shell));
        match (taken, &mut state.review) {
            (Err(problem), Some(Review::Changes(question))) => {
                question.state = Asked::Failed(problem);
            }
            _ => state.review = Some(Review::done(&report, shell)),
        }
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
        let findings = review::findings(answer)?;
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
            text: finding.text,
            critical: finding.critical,
        };
        self.begin(state, home, (ThreadId::unique(), path, lines), remark);
    }

    /// Goes on with a review that ended without a result.
    pub(crate) fn review_again(&self, shell: &mut Shell) -> Result<(), CommandError> {
        let mut state = self.state.borrow_mut();
        let Some(Review::Code(mut review)) =
            (state.review).take_if(|review| matches!(review, Review::Code(_)))
        else {
            drop(state);
            return self.review(shell);
        };
        review.problem = None;
        // The user may have chosen another model meanwhile.
        review.report.by = (self.assistant.signature(ask::MODEL)).unwrap_or_default();
        state.revision += 1;
        self.go_on(&mut state, review, shell);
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
        let session =
            (shell.active_document()).and_then(|document| document.provider.analysis_session());
        if let Some(session) = session
            && let Some(path) = session.backing_path()
        {
            return Ok((path, session.selected_rows()));
        }
        (self.workspace.project())
            .map(|project| (project.root.clone(), None))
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
        self.can_choose_code(in_tree, shell)
            .and_then(|()| self.pointed_at(in_tree, shell))
            .map(|(at, rows)| {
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
                state.choice = Choice {
                    rows,
                    project: project.map(|project| project.name),
                    is_priced: self.assistant.signature(ask::MODEL).as_deref()
                        == Some(code::PRICED),
                    _looking: Some(looking),
                    ..Choice::default()
                };
                shell.show_view(ViewId::literal(VIEW_REVIEW));
            })
            .map_err(CommandError::failed)
    }

    /// What the dialog shows.
    pub(crate) fn choices(&self) -> ChooserModel {
        let choice = &self.state.borrow().choice;
        let (empty_hint, summary) = match &choice.listing {
            None => ("Looking for code…".to_owned(), String::new()),
            Some(listing) => (
                "No file with code matches".to_owned(),
                listing.summary(choice.is_priced),
            ),
        };
        ChooserModel {
            placeholder: "Part of the name of a file or a folder".into(),
            rows: Rc::clone(&choice.shown),
            busy: choice.listing.is_none(),
            empty_hint,
            summary,
            action: Some("Review"),
            ..ChooserModel::default()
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
        let Some(listing) = &choice.listing else {
            choice.is_submitted = true;
            return Ok(());
        };
        let subject = (choice.subjects.get(index)).ok_or("No file with code matches")?;
        (self.assistant).may_see(listing.home.visible_path(subject.as_ref()))?;
        let name = subject.name();
        let parts = listing.parts(subject);
        if parts.questions.is_empty() {
            return Err(format!("{name} is too large for a review"));
        }
        let review = CodeReview {
            home: listing.home.clone(),
            rows: match subject {
                Subject::Rows(_, rows) => Some(rows.clone()),
                Subject::File(_) | Subject::Folder(_) => None,
            },
            parts: parts.questions.len(),
            waiting: parts.questions.into(),
            working: Vec::new(),
            problem: None,
            report: Report {
                by: (self.assistant.signature(ask::MODEL)).unwrap_or_default(),
                subject: name,
                left_out: parts.left_out,
                ..Report::default()
            },
        };
        shell.close_dialog();
        shell.show_view(ViewId::literal(VIEW_COMMENTS));
        state.revision += 1;
        self.go_on(state, review, shell);
        Ok(())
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
            let root = &review.home.root;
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
                question: None,
                _reading: ask_host(&self.host, question, read),
            });
        }
        let is_over = review.working.is_empty() && review.waiting.is_empty();
        state.review = Some(if is_over {
            Review::done(&review.report, shell)
        } else {
            Review::Code(review)
        });
    }

    /// Takes the review out of the state together with its part `number`, if the
    /// assistant still works on that.
    fn part(state: &mut State, number: u64) -> Option<(CodeReview, Part)> {
        let is_there = |review: &mut Review| match review {
            Review::Code(review) => review.working.iter().any(|part| part.number == number),
            Review::Changes(_) | Review::Done(_) => false,
        };
        let Some(Review::Code(mut review)) = state.review.take_if(is_there) else {
            return None;
        };
        let index = review
            .working
            .iter()
            .position(|part| part.number == number)?;
        let part = review.working.remove(index);
        Some((review, part))
    }

    /// Puts the question about a part once its files were read.
    fn put_part(&self, state: &mut State, number: u64, told: Vec<ToldFile>, shell: &mut Shell) {
        let Some((mut review, mut part)) = Self::part(state, number) else {
            return;
        };
        let unread = part.files.len() - told.len();
        if told.is_empty() {
            review.report.left_out += unread;
            return self.go_on(state, review, shell);
        }
        match self.ask_about(state, &review, number, &told) {
            Ok(listener) => {
                review.report.left_out += unread;
                let by = review.report.by.clone();
                part.question = Some(Question::new(number, by, Ok(listener), "code"));
                part.told = told;
                review.working.push(part);
            }
            Err(problem) => {
                review.waiting.push_front(part.files);
                review.problem.get_or_insert(problem);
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
    ) -> Result<Listener, String> {
        let threads = state.kept.get(&review.home.name).ok_or(LOADING)?;
        let question = code::question(files, review.rows.as_ref(), threads.threads.values());
        let instructions = code::instructions(review.parts);
        let topic = review::topic(review.home.root.clone(), &instructions);
        let mut listener = self.assistant.listen(&topic, &self.host)?;
        listener.ask(&question, move |heard, cx| {
            if let Some(comments) = cx.services.get::<Comments>() {
                comments.hear_about_part(number, heard, cx.shell);
            }
        })?;
        Ok(listener)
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
        let root = &review.home.root;
        let answer = (part.question.as_mut()).and_then(|question| question.hear(heard, root));
        match answer {
            None => review.working.push(part),
            Some(answer) => {
                let CodeReview { home, report, .. } = &mut review;
                let told = |path: &str| {
                    let file = part.told.iter().find(|file| file.path == path)?;
                    Some(file.text.as_str())
                };
                let taken =
                    answer.and_then(|answer| self.take(state, home, told, answer, report, shell));
                if let Err(problem) = taken {
                    review.waiting.push_front(part.files);
                    review.problem.get_or_insert(problem);
                }
            }
        }
        self.go_on(state, review, shell);
    }
}
