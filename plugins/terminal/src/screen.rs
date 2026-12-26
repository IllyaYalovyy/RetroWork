//! A program in a terminal, and the screen that it writes to.
//!
//! The terminal library runs the program on a device of its own and keeps the
//! screen up to date from another thread. A view reads the screen when it
//! draws, and changes what only it knows: the size, the selection and how far
//! the text is scrolled back.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io,
    path::PathBuf,
    process::ExitStatus,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{ClipboardType, Config, TermMode},
    tty,
    vte::ansi::{ClearMode, Handler as _, NamedColor, Processor, Rgb},
};

use crate::{
    links::{Link, Links},
    picture::Picture,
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

/// What a terminal reports from its own thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// There is something new to draw. This comes once until the screen was
    /// drawn.
    Changed,
    /// The program puts this text on the clipboard.
    Copied(String),
    /// The program ended, and all that it wrote is on the screen.
    Ended,
}

/// Receives the news of a terminal and returns whether it got them. It must
/// not wait for anything, except with [`News::Ended`].
type Tell = Box<dyn Fn(News) -> bool + Send + Sync>;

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

/// What runs in a new terminal.
pub struct Start {
    /// The program with its arguments.
    pub command: Vec<OsString>,
    /// The folder it starts in.
    pub folder: PathBuf,
    /// Variables on top of those of this process.
    pub environment: BTreeMap<String, String>,
    /// Whether it is a shell. That runs other programs and otherwise only waits
    /// for a command.
    pub is_shell: bool,
}

/// A program in a terminal, and what it wrote. Clones are about the same one.
#[derive(Clone)]
pub struct Screen(Arc<Inner>);

struct Inner {
    term: Arc<FairMutex<Term<Listener>>>,
    program: EventLoopSender,
    /// The device, which knows the program that is at work in it.
    device: File,
    /// The process that was started here.
    process: u32,
    is_shell: bool,
    facts: Arc<Facts>,
    links: Mutex<Links>,
}

/// What the program told apart from its text, and what it can ask for.
struct Facts {
    tell: Tell,
    /// Whether the view was told that there is something new.
    is_told: AtomicBool,
    program: OnceLock<EventLoopSender>,
    state: Mutex<State>,
}

struct State {
    title: Option<String>,
    size: WindowSize,
    colors: Colors,
    has_keyboard: bool,
    /// When the user typed something last.
    typed_at: Option<Instant>,
    status: Option<ExitStatus>,
    has_ended: bool,
}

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

impl Screen {
    /// Starts a program in a new terminal.
    pub fn start(
        start: Start,
        tell: impl Fn(News) -> bool + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let Start {
            command,
            folder,
            environment,
            is_shell,
        } = start;
        let words: Result<Vec<_>, _> = command.into_iter().map(OsString::into_string).collect();
        let mut words = words
            .map_err(|word| io::Error::other(format!("{} is not UTF-8 text", word.display())))?
            .into_iter();
        let program = (words.next()).ok_or_else(|| io::Error::other("There is no program"))?;
        let variables = [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "RetroWork"),
        ];
        let variables = variables.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let options = tty::Options {
            shell: Some(tty::Shell::new(program, words.collect())),
            working_directory: Some(folder.clone()),
            drain_on_exit: true,
            env: variables.into_iter().chain(environment).collect(),
        };
        let pty = tty::new(&options, FIRST_SIZE, 0)?;
        let (process, device) = (pty.child().id(), pty.file().try_clone()?);

        let facts = Arc::new(Facts {
            tell: Box::new(tell),
            is_told: AtomicBool::new(false),
            program: OnceLock::new(),
            state: Mutex::new(State {
                title: None,
                size: FIRST_SIZE,
                colors: Colors::default(),
                has_keyboard: false,
                typed_at: None,
                status: None,
                has_ended: false,
            }),
        });
        let listener = Listener(Arc::clone(&facts));
        let config = Config {
            scrolling_history: HISTORY,
            ..Config::default()
        };
        let term = Term::new(config, &Cells(FIRST_SIZE), listener.clone());
        let term = Arc::new(FairMutex::new(term));
        let work = EventLoop::new(Arc::clone(&term), listener, pty, true, false)?;
        let program = work.channel();
        let _ = facts.program.set(program.clone());
        drop(work.spawn());
        Ok(Self(Arc::new(Inner {
            term,
            program,
            device,
            process,
            is_shell,
            facts,
            links: Mutex::new(Links::from(folder)),
        })))
    }

    /// Ends the program, as closing the window of a terminal does.
    pub fn end(&self) {
        let _ = self.0.program.send(Msg::Shutdown);
    }

    /// How the program ended. `None` while it runs.
    pub fn status(&self) -> Option<ExitStatus> {
        let state = self.0.facts.state();
        state.status.filter(|_| state.has_ended)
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
        let mut writer = Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new();
        writer.advance(&mut *self.0.term.lock(), line.as_bytes());
    }

    /// Gives the screen as many cells as the view has room for.
    pub fn fit(&self, size: WindowSize) {
        let cells = |size: WindowSize| (size.num_lines, size.num_cols);
        let old = std::mem::replace(&mut self.0.facts.state().size, size);
        if cells(old) != cells(size) {
            self.0.term.lock().resize(Cells(size));
            let _ = self.0.program.send(Msg::Resize(size));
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
        self.0.links().forget_missing();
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
        let _ = self.0.program.send(Msg::Input(bytes.into()));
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
    pub fn clear(&self) {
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

    /// The files and web pages that `picture` names.
    pub fn links(&self, picture: &Picture) -> Vec<Link> {
        self.0.links().find(picture, self.folder())
    }

    /// The title that the program gave the terminal.
    pub fn title(&self) -> Option<String> {
        self.0.facts.state().title.clone()
    }

    /// The name of the program that is at work in the terminal.
    pub fn program(&self) -> Option<String> {
        let name = fs::read_to_string(format!("/proc/{}/comm", self.front()?)).ok()?;
        Some(name.trim().to_owned())
    }

    /// Whether a program is at work, and not only a shell that waits for a
    /// command.
    pub fn is_busy(&self) -> bool {
        let is_waiting = || self.0.is_shell && self.front().is_none_or(|it| it == self.0.process);
        !self.has_ended() && !is_waiting()
    }

    /// The folder that the program started here is in. `None` once it ended.
    pub fn folder(&self) -> Option<PathBuf> {
        let folder = fs::read_link(format!("/proc/{}/cwd", self.0.process)).ok();
        folder.filter(|_| !self.has_ended())
    }

    /// The process that gets what the user types.
    fn front(&self) -> Option<u32> {
        let process = rustix::termios::tcgetpgrp(&self.0.device).ok()?;
        u32::try_from(process.as_raw_nonzero().get()).ok()
    }
}

impl PartialEq for Screen {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Screen of process {}", self.0.process)
    }
}

impl Inner {
    fn links(&self) -> MutexGuard<'_, Links> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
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

    fn answer(&self, text: String) {
        if let Some(program) = self.program.get() {
            let _ = program.send(Msg::Input(text.into_bytes().into()));
        }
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
            // The last thing that is reported, with the screen unlocked.
            Event::Wakeup if facts.state().has_ended => {
                (facts.tell)(News::Ended);
            }
            Event::Wakeup => facts.changed(),
            Event::ChildExit(status) => facts.state().status = Some(status),
            Event::Exit => facts.state().has_ended = true,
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
