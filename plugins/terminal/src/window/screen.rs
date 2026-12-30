//! A program in a terminal, and the screen that it writes to.
//!
//! The program runs beside the files of the project. What it writes changes the screen
//! here, on the thread where it arrives, so the window never waits for it. A view reads the
//! screen when it draws, and changes what only it knows: the size, the selection and how
//! far the text is scrolled back.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::process::ExitStatusExt as _,
    path::PathBuf,
    process::ExitStatus,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{ClipboardType, Config, TermMode},
    vte::ansi::{ClearMode, Handler as _, NamedColor, Processor, Rgb, StdSyncHandler},
};
use retrowork_host::{
    RawPath,
    task::TaskOutcome,
    work::{Handle, Told},
};
use retrowork_platform::{
    host::Host,
    places::{FindNamedFiles, NamedFiles},
};

use crate::{
    device::{AtWork, Order, RunInTerminal, Said, Size},
    window::{
        links::{self, FOLDERS_ABOVE, Link},
        picture::Picture,
    },
};

/// Lines that are kept after they left the screen.
const HISTORY: usize = 10_000;

/// The size of a screen that no view has drawn yet.
const FIRST_SIZE: WindowSize = WindowSize {
    num_lines: 24,
    num_cols: 80,
    cell_width: 8,
    cell_height: 16,
};

/// What a terminal reports from the thread where its news arrive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// The program runs.
    Started,
    /// There is something new to draw. This comes once until the screen was
    /// drawn.
    Changed,
    /// The program holds back what it writes, until it has written all of a picture. It is
    /// to be shown at this time even if that is not so.
    Held(Instant),
    /// Names of files on the screen that nobody has looked for yet.
    Names,
    /// Somebody asked who is at work there, and that is known now.
    Looked,
    /// The program puts this text on the clipboard.
    Copied(String),
    /// The program ended, and all that it wrote is on the screen. With a reason, it
    /// could not start.
    Ended(Option<String>),
}

/// Receives the news of a terminal and returns whether it got them. It must not wait for
/// anything with [`News::Changed`] and [`News::Copied`], which come while the screen is
/// locked, and with [`News::Names`], which the window tells itself while it draws.
type Tell = Box<dyn Fn(News) -> bool + Send + Sync>;

/// A program in a terminal, and what it wrote. Clones are about the same one. The program
/// ends when the last of them is dropped.
#[derive(Clone)]
pub struct Screen(Arc<Inner>);

struct Inner {
    term: FairMutex<Term<Listener>>,
    /// Reads what the program writes, which can break off anywhere.
    reader: Mutex<Processor<StdSyncHandler>>,
    is_shell: bool,
    facts: Arc<Facts>,
    names: Mutex<NamedFiles>,
}

/// What the program told apart from its text, and what it can ask for.
struct Facts {
    tell: Tell,
    /// Whether the view was told that there is something new.
    is_told: AtomicBool,
    /// The program, until it is no longer wanted. It ends when this is dropped.
    program: Mutex<Option<Handle<Order>>>,
    state: Mutex<State>,
}

impl Inner {
    /// Takes what the program tells. Returns whether anybody still listens.
    fn hear(&self, told: Told<Said, Result<TaskOutcome, String>>) -> bool {
        let facts = &self.facts;
        match told {
            Told::Event(Said::Started) => (facts.tell)(News::Started),
            Told::Event(Said::Output(bytes)) => self.show(&bytes),
            Told::Event(Said::AtWork { now, is_asked }) => {
                facts.state().at_work = now;
                if is_asked {
                    (facts.tell)(News::Looked)
                } else {
                    facts.changed();
                    true
                }
            }
            Told::Ended(end) => {
                let mut state = facts.state();
                state.has_ended = true;
                let problem = match end {
                    Ok(TaskOutcome::Exited(code)) => {
                        state.status = Some(ExitStatus::from_raw(code << 8));
                        None
                    }
                    Ok(TaskOutcome::Signalled(signal)) => {
                        state.status = Some(ExitStatus::from_raw(signal));
                        None
                    }
                    Ok(TaskOutcome::Cancelled) => None,
                    Err(problem) => Some(problem),
                };
                drop(state);
                (facts.tell)(News::Ended(problem))
            }
        }
    }

    /// Changes the screen by what the program wrote.
    fn show(&self, bytes: &[u8]) -> bool {
        let mut reader = self.reader();
        reader.advance(&mut *self.term.lock(), bytes);
        let held = reader.sync_timeout().sync_timeout();
        let shows_some = reader.sync_bytes_count() < bytes.len();
        drop(reader);
        if shows_some {
            self.facts.changed();
        }
        held.is_none_or(|until| (self.facts.tell)(News::Held(until)))
    }
}

/// A cell of the screen, counted from the top left, and the half of it that is
/// meant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The row on the screen.
    pub row: usize,
    /// The column on the screen.
    pub column: usize,
    /// Whether it is the right half.
    pub right: bool,
}

/// What a selection grows by.
pub use alacritty_terminal::selection::SelectionType as Selecting;

/// The colours of the view, for programs that adapt to them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colors {
    /// The colour of text.
    pub text: Rgb,
    /// The colour behind it.
    pub background: Rgb,
}

/// Follows what the terminal library reports.
#[derive(Clone)]
struct Listener(Arc<Facts>);

/// The number of cells in a screen.
struct Cells(WindowSize);

impl Dimensions for Cells {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.0.num_lines.into()
    }

    fn columns(&self) -> usize {
        self.0.num_cols.into()
    }
}

/// What runs in a new terminal.
pub struct Start {
    /// The program with its arguments.
    pub command: Vec<OsString>,
    /// The folder it starts in.
    pub folder: RawPath,
    /// Variables on top of those of the user.
    pub environment: BTreeMap<String, String>,
    /// Whether it is a shell. That runs other programs and otherwise only waits
    /// for a command.
    pub is_shell: bool,
}

struct State {
    title: Option<String>,
    size: WindowSize,
    colors: Colors,
    has_keyboard: bool,
    /// When the user typed something last.
    typed_at: Option<Instant>,
    /// Who is at work there, as far as was told.
    at_work: AtWork,
    status: Option<ExitStatus>,
    has_ended: bool,
}

impl From<WindowSize> for Size {
    fn from(size: WindowSize) -> Self {
        Self {
            lines: size.num_lines,
            columns: size.num_cols,
            cell_width: size.cell_width,
            cell_height: size.cell_height,
        }
    }
}

impl Start {
    fn run(self) -> Result<RunInTerminal, String> {
        let words: Result<Vec<_>, _> = self
            .command
            .into_iter()
            .map(OsString::into_string)
            .collect();
        let mut words = words
            .map_err(|word| format!("{} is not UTF-8 text", word.display()))?
            .into_iter();
        let variables = [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "RetroWork"),
        ];
        let variables = variables.map(|(name, value)| (name.to_owned(), value.to_owned()));
        Ok(RunInTerminal {
            program: words.next().ok_or("There is no program")?,
            args: words.collect(),
            folder: self.folder,
            environment: variables.into_iter().chain(self.environment).collect(),
            size: FIRST_SIZE.into(),
        })
    }
}

impl Screen {
    /// Starts a program in a new terminal on `host`. `tell` hears whether that worked and
    /// what comes of it.
    pub fn start(
        host: &Host,
        start: Start,
        tell: impl Fn(News) -> bool + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let is_shell = start.is_shell;
        let mut names = NamedFiles::new(FOLDERS_ABOVE);
        names.look_in(&start.folder);
        let run = start.run()?;
        let facts = Arc::new(Facts {
            tell: Box::new(tell),
            is_told: AtomicBool::new(false),
            program: Mutex::new(None),
            state: Mutex::new(State {
                title: None,
                size: FIRST_SIZE,
                colors: Colors::default(),
                has_keyboard: false,
                typed_at: None,
                at_work: AtWork {
                    is_first: true,
                    ..AtWork::default()
                },
                status: None,
                has_ended: false,
            }),
        });
        let config = Config {
            scrolling_history: HISTORY,
            ..Config::default()
        };
        let listener = Listener(Arc::clone(&facts));
        let screen = Arc::new(Inner {
            term: FairMutex::new(Term::new(config, &Cells(FIRST_SIZE), listener)),
            reader: Mutex::new(Processor::new()),
            is_shell,
            facts,
            names: Mutex::new(names),
        });
        let heard = Arc::downgrade(&screen);
        // The program can ask the terminal something at once, which then waits for this.
        let mut program = screen.facts.program();
        let started = host.start_aside(
            run,
            Arc::new(move |told| (Weak::upgrade(&heard)).is_some_and(|screen| screen.hear(told))),
        );
        *program = Some(started.map_err(String::from)?);
        drop(program);
        Ok(Self(screen))
    }

    /// Ends the program, as closing the window of a terminal does.
    pub fn end(&self) {
        drop(self.0.facts.program().take());
    }

    /// Asks who is at work there now. [`News::Looked`] follows, or the end.
    pub(crate) fn look(&self) {
        self.0.facts.send(Order::Look);
    }

    /// Shows what the program holds back, if it still does so. Returns the time until
    /// which it may go on otherwise.
    pub(crate) fn release(&self) -> Option<Instant> {
        let mut reader = self.0.reader();
        let until = reader.sync_timeout().sync_timeout()?;
        if Instant::now() < until {
            return Some(until);
        }
        reader.stop_sync(&mut *self.0.term.lock());
        None
    }
}

impl Screen {
    /// How the program ended. `None` while it runs.
    pub fn status(&self) -> Option<ExitStatus> {
        self.0.facts.state().status
    }

    /// Whether the program ended.
    pub fn has_ended(&self) -> bool {
        self.0.facts.state().has_ended
    }

    /// When the user typed something here last.
    pub fn typed_at(&self) -> Option<Instant> {
        self.0.facts.state().typed_at
    }

    /// Writes a line of the terminal's own below what the program wrote.
    pub fn note(&self, text: &str) {
        let line = format!("\r\n\x1b[0;2m[{text}]\x1b[0m\x1b[?25l");
        let mut writer = Processor::<StdSyncHandler>::new();
        writer.advance(&mut *self.0.term.lock(), line.as_bytes());
    }

    /// Gives the screen as many cells as the view has room for.
    pub fn fit(&self, size: WindowSize) {
        let cells = |size: WindowSize| (size.num_lines, size.num_cols);
        let old = std::mem::replace(&mut self.0.facts.state().size, size);
        if cells(old) != cells(size) {
            self.0.term.lock().resize(Cells(size));
            self.0.facts.send(Order::Resize(size.into()));
        }
    }

    /// Tells the program the colours it is shown with, if it asks for them.
    pub fn set_colors(&self, colors: Colors) {
        self.0.facts.state().colors = colors;
    }

    /// Whether what the user types goes to this terminal.
    pub fn has_keyboard(&self) -> bool {
        self.0.facts.state().has_keyboard
    }

    /// Tells whether what the user types goes to this terminal. Some programs
    /// want to know.
    pub fn set_keyboard(&self, has_keyboard: bool) {
        let had = std::mem::replace(&mut self.0.facts.state().has_keyboard, has_keyboard);
        if had != has_keyboard && self.mode().contains(TermMode::FOCUS_IN_OUT) {
            self.send(if has_keyboard { "\x1b[I" } else { "\x1b[O" });
        }
    }

    /// What the program asked of the terminal, such as the whole screen.
    pub fn mode(&self) -> TermMode {
        *self.0.term.lock().mode()
    }

    /// Sends what the user typed, and shows the end of the text again.
    pub fn input(&self, bytes: Vec<u8>) {
        let mut term = self.0.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.selection = None;
        drop(term);
        self.0.names().look_for_missing();
        self.0.facts.state().typed_at = Some(Instant::now());
        self.send_bytes(bytes);
    }

    /// Sends text from the clipboard as if the user typed it. A program that
    /// tells the two apart gets it marked, so that a line break in it does not
    /// run anything.
    pub fn paste(&self, text: &str) {
        let typed = text.replace("\r\n", "\r").replace('\n', "\r");
        let text = if self.mode().contains(TermMode::BRACKETED_PASTE) {
            // Text with an escape code in it could end the mark.
            format!("\x1b[200~{}\x1b[201~", typed.replace('\x1b', ""))
        } else {
            typed
        };
        self.input(text.into_bytes());
    }

    /// Sends what the user did not type to the program.
    pub fn send(&self, text: impl Into<String>) {
        self.send_bytes(text.into().into_bytes());
    }

    /// Like [`Self::send`], for what is not text.
    pub fn send_bytes(&self, bytes: Vec<u8>) {
        self.0.facts.send(Order::Input(bytes));
    }

    /// Moves through the lines that left the screen.
    pub fn scroll(&self, scroll: Scroll) {
        self.0.term.lock().scroll_display(scroll);
    }

    /// Moves so that `above` lines are above the screen.
    pub fn scroll_to(&self, above: usize) {
        let mut term = self.0.term.lock();
        let below = term.history_size().saturating_sub(above);
        let moved = below as i32 - term.grid().display_offset() as i32;
        term.scroll_display(Scroll::Delta(moved));
    }

    /// Empties the screen and forgets the lines that left it. A shell that waits
    /// for a command draws its prompt again. The line that another program is
    /// writing stays, and one that fills the screen draws all of it again.
    pub(crate) fn clear(&self) {
        // Ctrl+L asks for that. A program that does not read it would leave it to
        // the shell, which then clears what the program wrote.
        const DRAW_AGAIN: &str = "\x0c";
        let is_busy = self.is_busy();
        let mut term = self.0.term.lock();
        let fills_screen = term.mode().contains(TermMode::ALT_SCREEN);
        if !fills_screen {
            if is_busy {
                let cursor = term.grid().cursor.point;
                term.scroll_up(usize::try_from(cursor.line.0).unwrap_or(0));
                term.goto(0, cursor.column.0);
            } else {
                term.clear_screen(ClearMode::All);
                term.goto(0, 0);
            }
            // What was cleared went to the lines that left the screen.
            term.clear_screen(ClearMode::Saved);
            term.selection = None;
        }
        drop(term);
        if fills_screen || !is_busy {
            self.send(DRAW_AGAIN);
        }
    }

    /// Starts to select at `place`.
    pub fn select(&self, selecting: SelectionType, place: Place) {
        let mut term = self.0.term.lock();
        let (point, side) = place.of(&term);
        term.selection = Some(Selection::new(selecting, point, side));
    }

    /// Selects up to `place`, if anything was selected before.
    pub fn select_to(&self, place: Place) {
        let mut term = self.0.term.lock();
        let (point, side) = place.of(&term);
        if let Some(selection) = &mut term.selection {
            selection.update(point, side);
        }
    }

    /// The text that is selected, if any.
    pub fn selected_text(&self) -> Option<String> {
        let term = self.0.term.lock();
        term.selection_to_string().filter(|text| !text.is_empty())
    }

    /// What to draw. After this, new text is reported again.
    pub fn picture(&self) -> Picture {
        self.0.facts.is_told.store(false, Ordering::Release);
        Picture::of(&self.0.term.lock())
    }

    /// The files and web pages that `picture` names, as far as is known which names are
    /// files.
    pub fn links(&self, picture: &Picture) -> Vec<Link> {
        let folder = self.folder();
        let mut names = self.0.names();
        if let Some(folder) = &folder {
            names.look_in(folder);
        }
        let found = links::find(picture, &mut names);
        let has_unknown = names.has_unknown();
        drop(names);
        if has_unknown {
            (self.0.facts.tell)(News::Names);
        }
        found
    }

    /// Asks which of the names on the screen are files that nobody has looked for yet.
    pub(crate) fn unknown_files(&self) -> Option<FindNamedFiles> {
        self.0.names().question()
    }

    /// Takes the answer to a question about names in `folder`.
    pub(crate) fn learn_files(&self, folder: &RawPath, found: Vec<(RawPath, Option<RawPath>)>) {
        self.0.names().learn(folder, found);
    }

    /// The title that the program gave the terminal.
    pub fn title(&self) -> Option<String> {
        self.0.facts.state().title.clone()
    }

    /// The name of the program that is at work in the terminal.
    pub fn program(&self) -> Option<String> {
        self.0.facts.state().at_work.name.clone()
    }

    /// Whether a program is at work, and not only a shell that waits for a
    /// command. That is a moment old, except right after [`News::Looked`].
    pub fn is_busy(&self) -> bool {
        let state = self.0.facts.state();
        !(state.has_ended || self.0.is_shell && state.at_work.is_first)
    }

    /// The folder that the program started here is in. `None` once it ended.
    pub fn folder(&self) -> Option<PathBuf> {
        let state = self.0.facts.state();
        let folder = state.at_work.folder.clone().filter(|_| !state.has_ended);
        folder.map(PathBuf::from)
    }
}

impl PartialEq for Screen {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Screen of {:?}", self.program())
    }
}

impl Inner {
    fn names(&self) -> MutexGuard<'_, NamedFiles> {
        self.names.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reader(&self) -> MutexGuard<'_, Processor<StdSyncHandler>> {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Place {
    /// Where the place is in the text of `term`, also when that is scrolled.
    fn of(self, term: &Term<Listener>) -> (Point, Side) {
        let (rows, columns) = (term.screen_lines(), term.columns());
        let row = i32::try_from(self.row.min(rows - 1)).unwrap_or(0);
        let line = Line(row) - term.grid().display_offset();
        let side = if self.right { Side::Right } else { Side::Left };
        (Point::new(line, Column(self.column.min(columns - 1))), side)
    }
}

impl Facts {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn program(&self) -> MutexGuard<'_, Option<Handle<Order>>> {
        self.program.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the program something, unless it has ended.
    fn send(&self, order: Order) {
        if let Some(program) = &*self.program() {
            program.send(order);
        }
    }

    fn answer(&self, text: String) {
        self.send(Order::Input(text.into_bytes()));
    }

    /// Tells the view that there is something new, unless it knows.
    fn changed(&self) {
        if !self.is_told.swap(true, Ordering::AcqRel) && !(self.tell)(News::Changed) {
            self.is_told.store(false, Ordering::Release);
        }
    }

    /// The colour with the number that programs ask for.
    fn color(&self, number: usize) -> Option<Rgb> {
        let colors = self.state().colors;
        let is = |color: NamedColor| number == color as usize;
        if is(NamedColor::Background) {
            Some(colors.background)
        } else if is(NamedColor::Foreground) || is(NamedColor::Cursor) {
            Some(colors.text)
        } else {
            None
        }
    }
}

impl EventListener for Listener {
    /// Most of this is called while the screen is locked. Waiting here for the
    /// thread of the view, which waits for the screen, would never end.
    fn send_event(&self, event: Event) {
        let facts = &self.0;
        match event {
            Event::Title(title) => {
                facts.state().title = Some(title);
                facts.changed();
            }
            Event::ResetTitle => {
                facts.state().title = None;
                facts.changed();
            }
            Event::ClipboardStore(ClipboardType::Clipboard, text) => {
                (facts.tell)(News::Copied(text));
            }
            Event::PtyWrite(text) => facts.answer(text),
            Event::ColorRequest(number, answer) => {
                if let Some(color) = facts.color(number) {
                    facts.answer(answer(color));
                }
            }
            Event::TextAreaSizeRequest(answer) => {
                let size = facts.state().size;
                facts.answer(answer(size));
            }
            _ => {}
        }
    }
}
