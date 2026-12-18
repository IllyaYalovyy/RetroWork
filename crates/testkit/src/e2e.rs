//! End-to-end testing of the real executable in a real window.
//!
//! Tier: **rendered-window E2E with operating-system input**.
//!
//! - The application under test is the demo executable, started as a separate
//!   process with its normal command line.
//! - It runs as an X11 client of a private X server: by default a nested
//!   `Xwayland` started for the run with its own authority cookie, so input
//!   and screenshots never touch the user's desktop session. An existing X
//!   display (for example Xvfb in CI) can be used instead through
//!   `RETROWORK_E2E_DISPLAY`.
//! - Input is synthesised with the XTEST extension: the X server delivers
//!   real pointer and key events to the application's window, so the
//!   platform layer, hit testing, focus and key dispatch are all exercised.
//! - Observation uses the application's automation channel (element ids,
//!   bounds, state, event trace) and screenshots read back from the X server.
//!
//! There is no window manager in the private server. The driver therefore
//! assigns keyboard focus to the application window itself, which is what a
//! window manager would do when the window is mapped.

mod portal;

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, ErrorKind, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use image::{
    ExtendedColorType, ImageEncoder as _,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use retrowork_platform::TraceEvent;
use retrowork_workbench::{
    automation::{ExitReport, InjectedInput, Request, Response},
    semantics::UiSnapshot,
};
use x11rb::{
    connection::Connection as _,
    protocol::{
        Event,
        xproto::{
            self, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, ImageFormat,
            InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, KeyButMask, MOTION_NOTIFY_EVENT,
            MapState,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::{DefaultStream, RustConnection},
};

use crate::driver::{FileChange, Outcome, UiDriver};

const STARTUP_PATIENCE: Duration = Duration::from_secs(300);

/// How long a typed path may take to show up in the chooser's location entry.
const PICKER_ENTRY_PATIENCE: Duration = Duration::from_secs(60);

/// How many times the path is typed before the chooser is reported as stuck.
const PICKER_ATTEMPTS: u32 = 3;

/// Timeout for each acknowledgement from the GTK folder chooser.
const FOLDER_INPUT_PATIENCE: Duration = Duration::from_secs(10);
const WINDOW_SIZE: (u16, u16) = (1200, 780);
/// The application's user settings file, relative to its working directory,
/// where scenarios can change it as another program would.
pub const USER_SETTINGS: &str = "config/settings.toml";
const SERVER_SIZE: (u16, u16) = (1280, 860);

fn text<T, E: std::fmt::Display>(result: Result<T, E>) -> Outcome<T> {
    result.map_err(|error| error.to_string())
}

/// Polls `probe` until it yields a value. Used only for conditions outside
/// the application (a socket appearing, a process exiting).
fn poll<T>(
    what: &str,
    patience: Duration,
    probe: impl FnMut() -> Outcome<Option<T>>,
) -> Outcome<T> {
    poll_until(Instant::now() + patience, probe)?
        .ok_or_else(|| format!("timed out after {patience:?} waiting for {what}"))
}

/// Polls for an observation until its deadline, preserving probe errors.
fn poll_until<T>(
    deadline: Instant,
    mut probe: impl FnMut() -> Outcome<Option<T>>,
) -> Outcome<Option<T>> {
    loop {
        if let Some(value) = probe()? {
            return Ok(Some(value));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Pointer moves between the press and the release of a drag.
const DRAG_STEPS: usize = 8;

/// How pointer and key input reaches the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputBackend {
    /// X server events synthesised with XTEST: operating-system input.
    XTest,
    /// Events handed to the window through the automation channel. Not
    /// operating-system input; the report says so.
    Injected,
}

impl InputBackend {
    /// The backend's name in reports and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            InputBackend::XTest => "xtest",
            InputBackend::Injected => "injected",
        }
    }
}

/// The X server the application under test connects to.
pub struct XServer {
    pub display: String,
    /// `nested-xwayland` or `external`.
    pub kind: &'static str,
    authority: Option<PathBuf>,
    child: Option<Child>,
    connection: RustConnection,
    root: xproto::Window,
    keymap: Keymap,
    portal: Option<portal::Portal>,
}

impl Drop for XServer {
    fn drop(&mut self) {
        self.portal.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl XServer {
    /// Starts a private nested Xwayland, or connects to the display named by
    /// `RETROWORK_E2E_DISPLAY`. The error text says what to install or set.
    pub fn start(artifacts: &Path) -> Outcome<Self> {
        let external = std::env::var("RETROWORK_E2E_DISPLAY")
            .ok()
            .filter(|display| !display.is_empty());
        let mut server = match external {
            Some(display) => {
                let (connection, screen) = RustConnection::connect(Some(&display)).map_err(|error| {
                    format!("cannot connect to X display `{display}` from RETROWORK_E2E_DISPLAY: {error}")
                })?;
                let root = connection.setup().roots[screen].root;
                Self {
                    display,
                    kind: "external",
                    authority: None,
                    child: None,
                    connection,
                    root,
                    keymap: Keymap::default(),
                    portal: None,
                }
            }
            None => Self::start_nested(artifacts)?,
        };
        text(server.connection.xtest_get_version(2, 2))
            .and_then(|cookie| text(cookie.reply()))
            .map_err(|error| {
                format!(
                    "X display `{}` does not offer the XTEST extension needed for input: {error}",
                    server.display
                )
            })?;
        server.keymap = Keymap::load(&server.connection)?;
        server.portal = Some(portal::Portal::start(&server, artifacts)?);
        Ok(server)
    }

    fn start_nested(artifacts: &Path) -> Outcome<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|value| value.is_empty()) {
            return Err(
                "no X server available for UI tests: this is not a Wayland session, so a nested \
                 Xwayland cannot be started. Set RETROWORK_E2E_DISPLAY to an X display with \
                 XTEST and a Vulkan-capable renderer (for example `Xvfb :99 -screen 0 1280x860x24`)."
                    .to_owned(),
            );
        }
        // A private cookie: only processes given this file can connect.
        let mut cookie = [0_u8; 16];
        text(File::open("/dev/urandom").and_then(|mut random| random.read_exact(&mut cookie)))?;
        let authority = artifacts.join("Xauthority");
        let mut entry = Vec::new();
        entry.extend_from_slice(&0xFFFF_u16.to_be_bytes()); // FamilyWild
        for field in [&b""[..], b"", b"MIT-MAGIC-COOKIE-1", &cookie] {
            entry.extend_from_slice(&(field.len() as u16).to_be_bytes());
            entry.extend_from_slice(field);
        }
        text(fs::write(&authority, entry))?;

        let log = text(File::create(artifacts.join("xwayland.log")))?;
        let mut child = Command::new("Xwayland")
            .args(["-displayfd", "1", "-noreset", "-geometry"])
            .arg(format!("{}x{}", SERVER_SIZE.0, SERVER_SIZE.1))
            .arg("-auth")
            .arg(&authority)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .map_err(|error| {
                format!(
                    "cannot start Xwayland for UI tests: {error}. Install it (Fedora: `sudo dnf \
                     install xorg-x11-server-Xwayland`) or set RETROWORK_E2E_DISPLAY to an X display."
                )
            })?;

        // Xwayland writes the display number it chose once it accepts clients.
        let stdout = child.stdout.take().expect("stdout was piped");
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(stdout).read_line(&mut line);
            let _ = sender.send(line);
        });
        let number = receiver
            .recv_timeout(STARTUP_PATIENCE)
            .ok()
            .and_then(|line| line.trim().parse::<u32>().ok());
        let Some(number) = number else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "Xwayland did not become ready; see {}",
                artifacts.join("xwayland.log").display()
            ));
        };

        let connect = || -> Outcome<RustConnection> {
            let socket = text(UnixStream::connect(format!("/tmp/.X11-unix/X{number}")))?;
            let (stream, _) = text(DefaultStream::from_unix_stream(socket))?;
            text(RustConnection::connect_to_stream_with_auth_info(
                stream,
                0,
                b"MIT-MAGIC-COOKIE-1".to_vec(),
                cookie.to_vec(),
            ))
        };
        let connection = match connect() {
            Ok(connection) => connection,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot connect to the nested Xwayland: {error}"));
            }
        };
        let root = connection.setup().roots[0].root;
        Ok(Self {
            display: format!(":{number}"),
            kind: "nested-xwayland",
            authority: Some(authority),
            child: Some(child),
            connection,
            root,
            keymap: Keymap::default(),
            portal: None,
        })
    }

    /// Round trip: returns once the server has processed everything sent.
    fn sync(&self) -> Outcome {
        text(text(self.connection.get_input_focus())?.reply()).map(drop)
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Outcome {
        self.fake_together([(kind, detail, x, y)])
    }

    /// Sends `events`, each `(kind, detail, x, y)`, and waits once for the
    /// server to have generated all of them, so the application receives them
    /// back to back.
    fn fake_together(&self, events: impl IntoIterator<Item = (u8, u8, i16, i16)>) -> Outcome {
        for (kind, detail, x, y) in events {
            text(self.connection.xtest_fake_input(
                kind,
                detail,
                x11rb::CURRENT_TIME,
                self.root,
                x,
                y,
                0,
            ))?;
        }
        self.sync()
    }

    /// Sends complete chords before waiting for the server. Waiting between
    /// events can leave a key or modifier held while the driver is descheduled.
    /// Modifiers held before the chord are released first; see
    /// [`Self::release_held_modifiers`].
    fn press_key(
        &self,
        keysym: u32,
        mut modifiers: Vec<u8>,
        extra_shift: bool,
        count: usize,
    ) -> Outcome {
        self.release_held_modifiers(0)?;
        let (keycode, needs_shift) = self.keymap.lookup(keysym)?;
        if extra_shift || needs_shift {
            modifiers.push(self.keymap.lookup(KEYSYM_SHIFT)?.0);
        }
        let mut events = Vec::with_capacity((modifiers.len() + 1) * 2);
        events.extend(modifiers.iter().map(|&code| (KEY_PRESS_EVENT, code, 0, 0)));
        events.push((KEY_PRESS_EVENT, keycode, 0, 0));
        events.push((KEY_RELEASE_EVENT, keycode, 0, 0));
        events.extend(
            modifiers
                .iter()
                .rev()
                .map(|&code| (KEY_RELEASE_EVENT, code, 0, 0)),
        );
        self.fake_together((0..count).flat_map(|_| events.iter().copied()))
    }

    /// Releases Shift, Control, Alt or Super held before an input gesture,
    /// except for modifiers intentionally held by the driver (`keep`).
    ///
    /// Between chords the driver holds no modifier, so a held one comes from
    /// elsewhere. A nested Xwayland takes the host keyboard's modifiers while
    /// its window has the host's focus and keeps them after focus leaves: a
    /// Super pressed for a desktop shortcut can stay set and turn Ctrl+Space
    /// into Ctrl+Super+Space. Pressing and releasing a key of the modifier
    /// clears it. A modifier that is still held afterwards is an error.
    fn release_held_modifiers(&self, keep: u16) -> Outcome {
        let held = self.held_modifiers()? & !keep;
        if held == 0 {
            return Ok(());
        }
        let keys = self.keymap.modifier_keys(held);
        self.fake_together(keys.into_iter().flat_map(|code| {
            [
                (KEY_PRESS_EVENT, code, 0, 0),
                (KEY_RELEASE_EVENT, code, 0, 0),
            ]
        }))?;
        match self.held_modifiers()? & !keep {
            0 => Ok(()),
            still => Err(format!(
                "the X server held modifier mask {held:#04x} that the driver did not press, \
                 and {still:#04x} stayed held after the driver released it"
            )),
        }
    }

    /// The modifiers the application reads in input events, Shift, Control,
    /// Alt (Mod1) and Super (Mod4), that the server reports held, as an X
    /// modifier mask.
    fn held_modifiers(&self) -> Outcome<u16> {
        let pointer = text(text(self.connection.query_pointer(self.root))?.reply())?;
        let chord = KeyButMask::SHIFT | KeyButMask::CONTROL | KeyButMask::MOD1 | KeyButMask::MOD4;
        Ok(u16::from(pointer.mask & chord))
    }
}

const KEYSYM_SHIFT: u32 = 0xffe1;
const KEYSYM_CONTROL: u32 = 0xffe3;
const KEYSYM_ALT: u32 = 0xffe9;

/// The server's keyboard mapping: which key produces which symbol, and the
/// keys of each of the eight X modifiers.
#[derive(Default)]
struct Keymap {
    min_keycode: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
    /// Keys of Shift, Lock, Control and Mod1 to Mod5 in that order, the same
    /// number for each; zero marks an unused slot.
    modifier_keys: Vec<u8>,
}

impl Keymap {
    fn load(connection: &RustConnection) -> Outcome<Self> {
        let setup = connection.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let mapping = text(text(connection.get_keyboard_mapping(min, max - min + 1))?.reply())?;
        let modifiers = text(text(connection.get_modifier_mapping())?.reply())?;
        Ok(Self {
            min_keycode: min,
            per_keycode: usize::from(mapping.keysyms_per_keycode),
            keysyms: mapping.keysyms,
            modifier_keys: modifiers.keycodes,
        })
    }

    /// One key for each modifier set in the X modifier `mask` that has a key.
    fn modifier_keys(&self, mask: u16) -> Vec<u8> {
        let per_modifier = (self.modifier_keys.len() / 8).max(1);
        self.modifier_keys
            .chunks(per_modifier)
            .enumerate()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .filter_map(|(_, keys)| keys.iter().copied().find(|&code| code != 0))
            .collect()
    }

    /// The key that produces `keysym` and whether Shift must be held.
    fn lookup(&self, keysym: u32) -> Outcome<(u8, bool)> {
        for level in 0..2.min(self.per_keycode) {
            let found = self
                .keysyms
                .chunks(self.per_keycode.max(1))
                .position(|symbols| symbols.get(level) == Some(&keysym));
            if let Some(index) = found {
                return Ok((self.min_keycode + index as u8, level == 1));
            }
        }
        Err(format!(
            "the X keyboard mapping has no key for keysym {keysym:#x}"
        ))
    }
}

/// X keysym for a key name in the chord notation of key bindings.
fn keysym(key: &str) -> Outcome<u32> {
    let named = match key {
        "enter" => 0xff0d,
        "escape" => 0xff1b,
        "menu" => 0xff67,
        "tab" => 0xff09,
        "space" => 0x20,
        "backspace" => 0xff08,
        "delete" => 0xffff,
        "up" => 0xff52,
        "down" => 0xff54,
        "left" => 0xff51,
        "right" => 0xff53,
        "home" => 0xff50,
        "end" => 0xff57,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        _ => 0,
    };
    if named != 0 {
        return Ok(named);
    }
    if let Some(number) = key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok())
        && (1..=12).contains(&number)
    {
        return Ok(0xffbe + number - 1);
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if (' '..='~').contains(&c) => Ok(c as u32),
        _ => Err(format!("no X keysym known for key `{key}`")),
    }
}

/// Client side of the application's automation channel.
struct Automation {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Automation {
    /// Connects to the application's socket, or returns `None` while it is
    /// not accepting connections. The socket file appears when the
    /// application binds it, slightly before it listens.
    fn connect(socket: &Path) -> Outcome<Option<Self>> {
        let stream = match UnixStream::connect(socket) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.to_string()),
        };
        text(stream.set_read_timeout(Some(Duration::from_secs(630))))?;
        Ok(Some(Self {
            writer: text(stream.try_clone())?,
            reader: BufReader::new(stream),
        }))
    }

    fn request(&mut self, request: &Request) -> Outcome<Response> {
        let mut line = text(serde_json::to_vec(request))?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .map_err(|error| format!("the application closed the automation channel: {error}"))?;
        let mut reply = String::new();
        let read = self
            .reader
            .read_line(&mut reply)
            .map_err(|error| format!("no answer on the automation channel: {error}"))?;
        if read == 0 {
            return Err("the application closed the automation channel".to_owned());
        }
        match text(serde_json::from_str(&reply))? {
            Response::Error { message } => Err(format!("automation: {message}")),
            response => Ok(response),
        }
    }
}

/// Where the things a run needs are.
pub struct Setup {
    pub demo: PathBuf,
    pub packages: PathBuf,
    pub input: InputBackend,
    /// A private directory with a short path for automation sockets: Unix
    /// socket paths are limited to about a hundred bytes.
    pub sockets: PathBuf,
    /// Projects copied into each instance's working directory as
    /// `fixtures/<name>`, so scenarios can open them by relative path and
    /// build them without touching the originals.
    pub fixtures: PathBuf,
}

/// Variables of the test environment that must not reach Cargo inside the
/// application: they would instrument fixture builds or share a target
/// directory with this workspace.
pub const ISOLATED_CARGO_VARIABLES: &[&str] = &[
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTDOCFLAGS",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_TARGET_DIR",
    "LLVM_PROFILE_FILE",
    "CARGO_LLVM_COV",
    "CARGO_LLVM_COV_TARGET_DIR",
];

/// Copies directory `from` to `to`, skipping build output in `target`.
pub fn copy_dir(from: &Path, to: &Path) -> Outcome {
    text(fs::create_dir_all(to))?;
    for entry in text(fs::read_dir(from))? {
        let entry = text(entry)?;
        let target = to.join(entry.file_name());
        if text(entry.file_type())?.is_dir() {
            if entry.file_name() != "target" {
                copy_dir(&entry.path(), &target)?;
            }
        } else {
            text(fs::copy(entry.path(), &target))?;
        }
    }
    Ok(())
}

/// Whether a chooser capture shows a location entry with the keyboard focus.
///
/// A focused entry is outlined in the theme's saturated accent colour along
/// nearly the whole width of the chooser, just below its top edge.
fn location_entry_has_focus(rgba: &[u8], width: u16) -> bool {
    let width = usize::from(width);
    let columns = width / 6..width * 5 / 6;
    rgba.chunks(width * 4).take(16).any(|row| {
        let accent = columns
            .clone()
            .filter(|&x| {
                let pixel = &row[x * 4..x * 4 + 3];
                pixel
                    .iter()
                    .max()
                    .zip(pixel.iter().min())
                    .is_some_and(|(high, low)| high - low > 80)
            })
            .count();
        accent * 10 >= columns.len() * 9
    })
}

/// Whether the GTK chooser draws the Open label in its enabled foreground.
/// Recent can leave Open disabled even with text in the location field.
fn folder_open_enabled(rgba: &[u8], width: u16, height: u16) -> bool {
    let (width, height) = (usize::from(width), usize::from(height));
    rgba.chunks_exact(width * 4)
        .skip(height - 30)
        .take(14)
        .any(|row| {
            row[(width - 68) * 4..(width - 28) * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[..3].iter().all(|&channel| channel < 90))
        })
}

/// Whether a chooser capture shows text in its location entry.
///
/// The test portal draws the entry's text dark on a light field, across the
/// middle of the chooser's top band. A typed absolute path leaves well over a
/// thousand such pixels there; an empty entry with its thin, lighter cursor
/// leaves none. Without this check, keys lost by a busy portal would confirm
/// the folder the chooser shows, which is the home folder.
fn location_entry_has_text(rgba: &[u8], width: u16) -> bool {
    let width = usize::from(width);
    let columns = width / 6..width * 5 / 6;
    let dark: usize = (rgba.chunks(width * 4).take(48))
        .map(|row| {
            (columns.clone())
                .filter(|&x| row[x * 4..x * 4 + 3].iter().all(|&channel| channel < 110))
                .count()
        })
        .sum();
    dark >= 100
}

/// An OS picker ready for confirmation; owned by one running test application.
pub struct PathSelection {
    kind: &'static str,
    window: xproto::Window,
    trace: u64,
    /// The path typed into the chooser; `None` when the chooser is to be cancelled.
    path: Option<String>,
}

/// A running instance of the application under test.
pub struct App<'a> {
    server: &'a XServer,
    child: Child,
    automation: Automation,
    window: xproto::Window,
    /// Window origin on the root window, in device pixels.
    origin: (i32, i32),
    size: (u16, u16),
    scale: f32,
    input: InputBackend,
    /// Control explicitly held for a pointer interaction.
    control_held: bool,
    /// Directory for this instance's evidence.
    evidence: PathBuf,
    screenshots: Vec<String>,
    /// From starting the process to a drawn, focused window.
    pub startup: Duration,
    /// Where the application writes its [`ExitReport`] when it quits.
    exit_report: PathBuf,
}

impl Drop for App<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Makes a fixture-local toolchain that shares the installed compiler, Cargo
/// and standard library. Individual tool links may be replaced by a scenario.
pub fn link_toolchain(directory: &Path) -> Outcome {
    let result = text(Command::new("rustc").args(["--print", "sysroot"]).output())?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).into_owned());
    }
    let output = text(String::from_utf8(result.stdout))?;
    let sysroot = Path::new(output.trim());
    let bin = directory.join("bin");
    text(fs::create_dir_all(&bin))?;
    for entry in text(fs::read_dir(sysroot.join("bin")))? {
        let entry = text(entry)?;
        text(std::os::unix::fs::symlink(
            entry.path(),
            bin.join(entry.file_name()),
        ))?;
    }
    text(std::os::unix::fs::symlink(
        sysroot.join("lib"),
        directory.join("lib"),
    ))?;
    Ok(())
}

impl<'a> App<'a> {
    /// Starts the application with `state_dir` and waits until its window is
    /// drawn and has keyboard focus. `tag` names its log files.
    ///
    /// The application runs in `evidence` as its working directory, with the
    /// fixtures copied there the first time, Cargo offline and the
    /// [`ISOLATED_CARGO_VARIABLES`] removed.
    pub fn launch(
        server: &'a XServer,
        setup: &Setup,
        state_dir: &Path,
        evidence: &Path,
        tag: &str,
    ) -> Outcome<Self> {
        Self::launch_with(server, setup, state_dir, evidence, tag, &[])
    }

    /// Like [`Self::launch`], with `extra` appended to the command line.
    pub fn launch_with(
        server: &'a XServer,
        setup: &Setup,
        state_dir: &Path,
        evidence: &Path,
        tag: &str,
        extra: &[&str],
    ) -> Outcome<Self> {
        Self::launch_configured(server, setup, state_dir, evidence, tag, |command| {
            command.args(extra);
        })
    }

    /// Uses a fixture-local toolchain to run a deterministic language server.
    pub fn launch_with_toolchain(
        server: &'a XServer,
        setup: &Setup,
        state_dir: &Path,
        evidence: &Path,
        path: &Path,
    ) -> Outcome<Self> {
        Self::launch_configured(server, setup, state_dir, evidence, "app", |command| {
            command.env("RUSTUP_TOOLCHAIN", path);
        })
    }

    /// Starts a native test instance that pauses before the second workspace write.
    pub fn launch_with_edit_pause(
        server: &'a XServer,
        setup: &Setup,
        state_dir: &Path,
        evidence: &Path,
        tools: &Path,
        marker: &Path,
    ) -> Outcome<Self> {
        Self::launch_configured(server, setup, state_dir, evidence, "first", |command| {
            command
                .env("RUSTUP_TOOLCHAIN", tools)
                .env("RETROWORK_TEST_PAUSE_WORKSPACE_EDIT", marker);
        })
    }

    /// Configures a native fixture with the sample modules and packages enabled.
    pub fn launch_configured(
        server: &'a XServer,
        setup: &Setup,
        state_dir: &Path,
        evidence: &Path,
        tag: &str,
        configure: impl FnOnce(&mut Command),
    ) -> Outcome<Self> {
        Self::launch_ordinary(server, setup, state_dir, evidence, tag, |command| {
            command
                .arg("--samples")
                .env("RETROWORK_PACKAGES", &setup.packages);
            configure(command);
        })
    }

    /// Starts the ordinary module set with private settings, state and automation.
    pub fn launch_ordinary(
        server: &'a XServer,
        setup: &Setup,
        state_dir: &Path,
        evidence: &Path,
        tag: &str,
        configure: impl FnOnce(&mut Command),
    ) -> Outcome<Self> {
        text(fs::create_dir_all(evidence))?;
        let fixtures = evidence.join("fixtures");
        if !fixtures.exists() && setup.fixtures.is_dir() {
            copy_dir(&setup.fixtures, &fixtures)?;
        }
        static LAUNCHES: AtomicUsize = AtomicUsize::new(0);
        let socket = setup
            .sockets
            .join(format!("{}.sock", LAUNCHES.fetch_add(1, Ordering::Relaxed)));
        let mut command = Command::new(&setup.demo);
        command
            .env_remove("RETROWORK_PACKAGES")
            .arg("--state-dir")
            .arg(state_dir)
            // Never the settings of the person running the tests.
            .arg("--settings")
            .arg(evidence.join(USER_SETTINGS))
            .arg("--automation-socket")
            .arg(&socket)
            .arg("--exit-report")
            .arg(evidence.join(format!("{tag}.exit-report.json")))
            .arg("--window-size")
            .arg(format!("{}x{}", WINDOW_SIZE.0, WINDOW_SIZE.1))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                &server
                    .portal
                    .as_ref()
                    .ok_or("test portal is unavailable")?
                    .address,
            )
            .env("DISPLAY", &server.display)
            // The application must be an X11 client of the test server, not
            // a Wayland client of the desktop session.
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env("CARGO_NET_OFFLINE", "true")
            // Fixtures in the target directory have an unrelated enclosing checkout.
            .env("GIT_CEILING_DIRECTORIES", text(evidence.canonicalize())?)
            .current_dir(evidence)
            .stdin(Stdio::null())
            .stdout(text(File::create(
                evidence.join(format!("{tag}.stdout.log")),
            ))?)
            .stderr(text(File::create(
                evidence.join(format!("{tag}.stderr.log")),
            ))?);
        if let Some(authority) = &server.authority {
            command.env("XAUTHORITY", authority);
        }
        for name in ISOLATED_CARGO_VARIABLES {
            command.env_remove(name);
        }
        configure(&mut command);
        let spawned = Instant::now();
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", setup.demo.display()))?;

        let started = (|| -> Outcome<_> {
            let mut automation = poll("the automation socket", STARTUP_PATIENCE, || {
                if let Some(status) = text(child.try_wait())? {
                    return Err(format!(
                        "the application exited during startup with {status}"
                    ));
                }
                Automation::connect(&socket)
            })?;
            let snapshot = poll("the first frame", STARTUP_PATIENCE, || {
                match automation.request(&Request::Snapshot)? {
                    Response::Snapshot { snapshot } if !snapshot.nodes.is_empty() => {
                        Ok(Some(snapshot))
                    }
                    _ => Ok(None),
                }
            })?;
            let (window, origin, size) =
                poll("the application's X window", STARTUP_PATIENCE, || {
                    find_window(server, child.id())
                })?;
            Ok((automation, snapshot, window, origin, size))
        })();
        let (automation, snapshot, window, origin, size) = match started {
            Ok(started) => started,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = fs::read_to_string(evidence.join(format!("{tag}.stderr.log")))
                    .unwrap_or_default();
                let tail: Vec<&str> = stderr.lines().rev().take(12).collect();
                return Err(format!(
                    "{error}\n  application stderr (last lines):\n    {}",
                    tail.into_iter().rev().collect::<Vec<_>>().join("\n    ")
                ));
            }
        };

        // No window manager runs in the test server; give the window the
        // keyboard focus one would assign.
        text(server.connection.set_input_focus(
            InputFocus::POINTER_ROOT,
            window,
            x11rb::CURRENT_TIME,
        ))?;
        server.sync()?;

        Ok(Self {
            server,
            child,
            automation,
            window,
            origin,
            size,
            scale: snapshot.scale,
            input: setup.input,
            control_held: false,
            evidence: evidence.to_owned(),
            screenshots: Vec::new(),
            startup: spawned.elapsed(),
            exit_report: evidence.join(format!("{tag}.exit-report.json")),
        })
    }

    /// Reads what the application wrote about itself as it quit. Fails if it
    /// has not quit normally.
    pub fn exit_report(&self) -> Outcome<ExitReport> {
        let bytes = fs::read(&self.exit_report).map_err(|error| {
            format!(
                "no exit report at {}: the application did not quit normally ({error})",
                self.exit_report.display()
            )
        })?;
        text(serde_json::from_slice(&bytes))
    }

    /// Ends the application with `SIGKILL`, so none of its shutdown code runs.
    /// Fails if it had already exited or ended some other way.
    pub fn kill(&mut self) -> Outcome<ExitStatus> {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(status) = text(self.child.try_wait())? {
            return Err(format!("the application had already exited with {status}"));
        }
        text(self.child.kill())?;
        let status = text(self.child.wait())?;
        // POSIX fixes SIGKILL at 9.
        if status.signal() != Some(9) {
            return Err(format!("the application ended with {status}, not SIGKILL"));
        }
        Ok(status)
    }

    /// Waits for the application to exit by itself and returns its status.
    pub fn wait_for_exit(&mut self, patience: Duration) -> Outcome<ExitStatus> {
        let child = &mut self.child;
        poll("the application to exit", patience, || {
            text(child.try_wait())
        })
    }

    /// File names of the screenshots taken so far, relative to the evidence
    /// directory.
    pub fn screenshots(&self) -> &[String] {
        &self.screenshots
    }

    /// Types a directory into the actual system chooser, outside any measured confirmation interval.
    pub fn prepare_folder(&mut self, path: Option<&str>) -> Outcome<PathSelection> {
        self.prepare_picker(path, "folder")
    }

    /// Types a path into the system chooser and records its actual drawable.
    fn prepare_picker(&mut self, path: Option<&str>, kind: &'static str) -> Outcome<PathSelection> {
        if !matches!(self.input, InputBackend::XTest) {
            return Err("system dialogs require operating-system input".into());
        }
        let mark = self.snapshot()?.trace_seq;
        let dialog = poll("the system path picker", STARTUP_PATIENCE, || {
            let tree = text(text(self.server.connection.query_tree(self.server.root))?.reply())?;
            for child in tree.children {
                if child == self.window {
                    continue;
                }
                // A window can close between listing and querying it; it is not the dialog.
                let Ok(attributes) =
                    text(self.server.connection.get_window_attributes(child))?.reply()
                else {
                    continue;
                };
                let Ok(geometry) = text(self.server.connection.get_geometry(child))?.reply() else {
                    continue;
                };
                if attributes.map_state == MapState::VIEWABLE
                    && geometry.width >= 200
                    && geometry.height >= 200
                {
                    return Ok(Some(child));
                }
            }
            Ok(None)
        })?;
        text(self.server.connection.configure_window(
            dialog,
            &xproto::ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE),
        ))?;
        text(self.server.connection.set_input_focus(
            InputFocus::POINTER_ROOT,
            dialog,
            x11rb::CURRENT_TIME,
        ))?;
        self.server.sync()?;
        poll("the system chooser to paint", STARTUP_PATIENCE, || {
            let (_, _, pixels) = self.drawable_pixels(dialog)?;
            let colours: std::collections::BTreeSet<_> =
                pixels.as_chunks::<4>().0.iter().step_by(16).collect();
            Ok((colours.len() > 8).then_some(()))
        })?;
        self.wait_for_steady_chooser(dialog)?;
        if let Some(path) = path.filter(|_| kind == "folder") {
            self.enter_folder(dialog, mark, path)?;
        } else if let Some(path) = path {
            self.enter_path(dialog, mark, path)?;
        }
        let file = format!("system-picker-{mark}.png");
        self.save_dialog_view(dialog, &file)?;
        self.screenshots.push(file);
        Ok(PathSelection {
            kind,
            window: dialog,
            trace: mark,
            path: path.map(str::to_owned),
        })
    }

    /// Waits up to three seconds for the chooser to stop repainting, so that
    /// a cold portal has finished building its widgets before keys arrive.
    /// A chooser that never settles is used as it is.
    fn wait_for_steady_chooser(&self, dialog: xproto::Window) -> Outcome {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut previous = self.drawable_pixels(dialog)?.2;
        while Instant::now() < deadline {
            thread::sleep(Duration::from_millis(250));
            let current = self.drawable_pixels(dialog)?.2;
            if current == previous {
                return Ok(());
            }
            previous = current;
        }
        Ok(())
    }

    /// Types and verifies the full path, then checks that Open can accept it.
    /// A retry leaves Recent if it disabled Open and replaces the location text.
    fn enter_folder(&mut self, dialog: xproto::Window, trace: u64, path: &str) -> Outcome {
        let expected = self.evidence.join(path);
        let expected = expected.to_str().ok_or("folder path is not UTF-8")?;
        for attempt in 1..=PICKER_ATTEMPTS {
            if self.focus_folder_location(dialog)? {
                let primary = xproto::AtomEnum::PRIMARY.into();
                // Each attempt must get a fresh selection, even when reopening the same path.
                text(self.server.connection.set_selection_owner(
                    x11rb::NONE,
                    primary,
                    x11rb::CURRENT_TIME,
                ))?;
                self.key("ctrl-a")?;
                self.text(expected)?;
                self.key("ctrl-a")?;
                if let Some(location) = self.read_folder_selection(primary, Path::new(expected))?
                    && self.folder_accept_enabled(dialog)?
                {
                    let file = format!("system-picker-{trace}-location.json");
                    text(fs::write(
                        self.evidence.join(&file),
                        text(serde_json::to_vec(&location))?,
                    ))?;
                    self.screenshots.push(file);
                    return Ok(());
                }
            }
            let file = format!("system-picker-{trace}-entry-{attempt}.png");
            self.save_dialog_view(dialog, &file)?;
            self.screenshots.push(file);
        }
        Err(format!(
            "the system chooser did not show the exact folder `{expected}` with Open enabled after {PICKER_ATTEMPTS} attempts; see system-picker-{trace}-entry-{PICKER_ATTEMPTS}.png"
        ))
    }

    fn folder_accept_enabled(&self, dialog: xproto::Window) -> Outcome<bool> {
        let (width, height, pixels) = self.drawable_pixels(dialog)?;
        Ok(folder_open_enabled(&pixels, width, height))
    }

    /// Ctrl+L toggles the location field. Send it only when focus is absent,
    /// then wait for GTK to paint the focused field before sending text.
    fn focus_folder_location(&mut self, dialog: xproto::Window) -> Outcome<bool> {
        if !self.folder_accept_enabled(dialog)? {
            self.key("alt-home")?;
            if poll_until(Instant::now() + FOLDER_INPUT_PATIENCE, || {
                Ok(self.folder_accept_enabled(dialog)?.then_some(()))
            })?
            .is_none()
            {
                return Ok(false);
            }
        }
        let focused = |app: &Self| -> Outcome<Option<()>> {
            let (width, _, pixels) = app.drawable_pixels(dialog)?;
            Ok(location_entry_has_focus(&pixels, width).then_some(()))
        };
        if focused(self)?.is_some() {
            return Ok(true);
        }
        self.key("ctrl-l")?;
        Ok(poll_until(Instant::now() + FOLDER_INPUT_PATIENCE, || focused(self))?.is_some())
    }

    /// Reads the location field's X11 PRIMARY selection after Ctrl+A. GTK
    /// serves it from a hidden window and leaves the clipboard untouched.
    fn read_folder_selection(
        &self,
        primary: xproto::Atom,
        expected: &Path,
    ) -> Outcome<Option<String>> {
        let connection = &self.server.connection;
        let utf8 = text(text(connection.intern_atom(false, b"UTF8_STRING"))?.reply())?.atom;
        let request = text(xproto::WindowWrapper::create_window(
            connection,
            x11rb::COPY_DEPTH_FROM_PARENT,
            self.server.root,
            0,
            0,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &xproto::CreateWindowAux::new(),
        ))?;
        let window = request.window();
        let property = xproto::AtomEnum::STRING;
        let mut pending = false;
        poll_until(Instant::now() + FOLDER_INPUT_PATIENCE, || {
            while let Some(event) = text(connection.poll_for_event())? {
                if let Event::SelectionNotify(event) = event
                    && event.requestor == window
                {
                    pending = false;
                    if event.property != x11rb::NONE {
                        let reply = text(
                            text(connection.get_property(
                                true,
                                window,
                                event.property,
                                utf8,
                                0,
                                1024,
                            ))?
                            .reply(),
                        )?;
                        if reply.type_ == utf8
                            && reply.bytes_after == 0
                            && let Ok(location) = String::from_utf8(reply.value)
                            && Path::new(&location) == expected
                        {
                            return Ok(Some(location));
                        }
                    }
                }
            }
            if !pending {
                text(connection.convert_selection(
                    window,
                    primary,
                    utf8,
                    property,
                    x11rb::CURRENT_TIME,
                ))?;
                text(connection.flush())?;
                pending = true;
            }
            Ok(None)
        })
    }

    /// Types `path` into the chooser's location entry and waits until the
    /// entry is on screen with the keyboard focus and shows text. The chooser
    /// may start in another view or drop keys while a cold portal is still
    /// busy; the keys are then sent again. After `PICKER_ATTEMPTS` tries the
    /// error names the screenshot of the chooser's last state.
    fn enter_path(&mut self, dialog: xproto::Window, trace: u64, path: &str) -> Outcome {
        for attempt in 1..=PICKER_ATTEMPTS {
            self.key("alt-home")?;
            thread::sleep(Duration::from_millis(200));
            self.key("ctrl-l")?;
            // GTK gives its newly shown location entry focus on the next main-loop turn.
            thread::sleep(Duration::from_millis(200));
            self.key("ctrl-a")?;
            self.text(&self.evidence.join(path).display().to_string())?;
            // Captures of the chooser lag behind the keys, so look until the entry appears.
            let shown = poll("the typed location entry", PICKER_ENTRY_PATIENCE, || {
                let (width, _, pixels) = self.drawable_pixels(dialog)?;
                Ok((location_entry_has_focus(&pixels, width)
                    && location_entry_has_text(&pixels, width))
                .then_some(()))
            });
            if shown.is_ok() {
                return Ok(());
            }
            let file = format!("system-picker-{trace}-entry-{attempt}.png");
            self.save_dialog_view(dialog, &file)?;
            self.screenshots.push(file.clone());
            if attempt == PICKER_ATTEMPTS {
                return Err(format!(
                    "the system chooser never showed `{path}` typed into its location entry after {PICKER_ATTEMPTS} attempts; its last state is `{file}`"
                ));
            }
        }
        Ok(())
    }

    /// Saves the chooser's current drawable as evidence.
    fn save_dialog_view(&self, dialog: xproto::Window, file: &str) -> Outcome {
        let (width, height, pixels) = self.drawable_pixels(dialog)?;
        text(image::save_buffer(
            self.evidence.join(file),
            &pixels,
            width.into(),
            height.into(),
            image::ColorType::Rgba8,
        ))
    }

    /// Whether the chooser window is gone or no longer visible.
    fn picker_closed(&self, window: xproto::Window) -> bool {
        self.server
            .connection
            .get_window_attributes(window)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_none_or(|attributes| attributes.map_state != MapState::VIEWABLE)
    }

    /// Clicks the chooser's accept button.
    fn click_accept(&mut self, window: xproto::Window) -> Outcome {
        self.click_in(window, |width, height| (width - 48., height - 23.))
    }

    /// Whether GTK's location completion popup is mapped on the test display.
    fn folder_completion_visible(&self) -> Outcome<bool> {
        let connection = &self.server.connection;
        let windows = text(text(connection.query_tree(self.server.root))?.reply())?;
        Ok(windows.children.into_iter().any(|window| {
            connection
                .get_window_attributes(window)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|attributes| {
                    attributes.override_redirect && attributes.map_state == MapState::VIEWABLE
                })
        }))
    }

    /// Dismisses a visible completion popup or clicks Open. GTK may map the
    /// popup between observations, so a click that leaves the picker open is retried.
    fn confirm_folder(&mut self, dialog: xproto::Window) -> Outcome<bool> {
        let deadline = Instant::now() + FOLDER_INPUT_PATIENCE * PICKER_ATTEMPTS;
        let mut next_click = Instant::now();
        let mut last_popup = false;
        Ok(poll_until(deadline, || {
            if self.picker_closed(dialog) {
                return Ok(Some(()));
            }
            let popup = self.folder_completion_visible()?;
            let now = Instant::now();
            if now < deadline && (popup != last_popup || now >= next_click) {
                self.click_folder_control(dialog, popup)?;
                last_popup = popup;
                next_click = Instant::now() + FOLDER_INPUT_PATIENCE;
            }
            Ok(None)
        })?
        .is_some())
    }

    /// Keeps the picker mapped between the final visibility check and XTEST
    /// delivery, so a retry cannot land in the workbench when the picker closes.
    fn click_folder_control(&mut self, dialog: xproto::Window, popup: bool) -> Outcome {
        let connection = &self.server.connection;
        text(text(connection.grab_server())?.check())?;
        let click = if self.picker_closed(dialog) {
            Ok(())
        } else if popup {
            self.click_in(dialog, |_, height| (100., height - 23.))
        } else {
            self.click_accept(dialog)
        };
        text(connection.ungrab_server())?;
        text(connection.flush())?;
        click
    }

    /// Clicks a system window at the place `at` computes from its width and
    /// height, in its device pixels.
    fn click_in(&mut self, window: xproto::Window, at: impl Fn(f32, f32) -> (f32, f32)) -> Outcome {
        let geometry = text(text(self.server.connection.get_geometry(window))?.reply())?;
        let origin = text(
            text(
                self.server
                    .connection
                    .translate_coordinates(window, self.server.root, 0, 0),
            )?
            .reply(),
        )?;
        let (inner_x, inner_y) = at(f32::from(geometry.width), f32::from(geometry.height));
        let x = (f32::from(origin.dst_x) + inner_x - self.origin.0 as f32) / self.scale;
        let y = (f32::from(origin.dst_y) + inner_y - self.origin.1 as f32) / self.scale;
        self.pointer_click(x, y, 1)
    }

    /// Confirms or cancels the chooser and waits for it to close.
    ///
    /// If the chooser stays open, the error names the screenshot of its state.
    fn close_picker(&mut self, prompt: &PathSelection) -> Outcome {
        let closed = |this: &Self| {
            poll("the system picker to close", STARTUP_PATIENCE, || {
                Ok(this.picker_closed(prompt.window).then_some(()))
            })
        };
        let Some(path) = &prompt.path else {
            self.key("escape")?;
            return closed(self);
        };
        let confirmed = if prompt.kind == "folder" {
            self.confirm_folder(prompt.window)?
        } else {
            if prompt.kind == "save-file" && self.evidence.join(path).is_file() {
                self.accept_existing(prompt)?;
            } else {
                self.click_accept(prompt.window)?;
            }
            closed(self).is_ok()
        };
        if confirmed {
            return Ok(());
        }
        let file = format!("system-picker-stuck-{}.png", prompt.trace);
        let saved = self.save_dialog_view(prompt.window, &file);
        if self.picker_closed(prompt.window) {
            return Ok(());
        }
        match saved {
            Ok(()) => {
                self.screenshots.push(file.clone());
                Err(format!(
                    "the system picker stayed open after confirming `{path}`; its state is `{file}`"
                ))
            }
            Err(error) => Err(format!(
                "the system picker stayed open after confirming `{path}`; its state could not be captured: {error}"
            )),
        }
    }

    /// Accepts an existing file in the Save As chooser, which asks before it
    /// returns one, and agrees there with the pointer.
    ///
    /// The typed name opens a completion list that swallows the next click, so
    /// the empty left end of the button row is clicked first.
    fn accept_existing(&mut self, prompt: &PathSelection) -> Outcome {
        self.click_in(prompt.window, |_, height| (100., height - 23.))?;
        thread::sleep(Duration::from_millis(500));
        self.click_accept(prompt.window)?;
        let question = poll(
            "the chooser to ask about replacing",
            STARTUP_PATIENCE,
            || {
                let tree =
                    text(text(self.server.connection.query_tree(self.server.root))?.reply())?;
                Ok(tree.children.into_iter().find(|&child| {
                    child != self.window
                        && child != prompt.window
                        && !self.picker_closed(child)
                        && text(self.server.connection.get_geometry(child))
                            .and_then(|cookie| text(cookie.reply()))
                            .is_ok_and(|geometry| geometry.width >= 200 && geometry.height >= 80)
                }))
            },
        )?;
        self.wait_for_steady_chooser(question)?;
        let file = format!("system-picker-{}-replace.png", prompt.trace);
        self.save_dialog_view(question, &file)?;
        self.screenshots.push(file);
        // Its two buttons share the bottom edge; Replace is the right one.
        self.click_in(question, |width, height| (width * 0.75, height - 17.))
    }

    /// Confirms or cancels the prepared chooser and waits for the application's response.
    pub fn finish_picker(&mut self, prompt: PathSelection) -> Outcome {
        self.close_picker(&prompt)?;
        poll(
            "the application to receive the picker result",
            STARTUP_PATIENCE,
            || {
                Ok(self
                    .trace_since(prompt.trace)?
                    .iter()
                    .any(|event| event.kind == "dialog.closed" && event.detail == prompt.kind)
                    .then_some(()))
            },
        )?;
        text(self.server.connection.set_input_focus(
            InputFocus::POINTER_ROOT,
            self.window,
            x11rb::CURRENT_TIME,
        ))?;
        self.server.sync()
    }

    /// Reads a mapped window's drawable from the test display.
    fn drawable_pixels(&self, window: xproto::Window) -> Outcome<(u16, u16, Vec<u8>)> {
        let geometry = text(text(self.server.connection.get_geometry(window))?.reply())?;
        let reply = text(
            text(self.server.connection.get_image(
                ImageFormat::Z_PIXMAP,
                window,
                0,
                0,
                geometry.width,
                geometry.height,
                !0,
            ))?
            .reply(),
        )?;
        if reply.data.len() != usize::from(geometry.width) * usize::from(geometry.height) * 4 {
            return Err("unsupported X window image format".into());
        }
        Ok((
            geometry.width,
            geometry.height,
            reply
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255])
                .collect(),
        ))
    }

    /// Reads the window pixels from the X server.
    pub fn capture_pixels(&self) -> Outcome<(u16, u16, Vec<u8>)> {
        // An external rootless Xwayland display has no drawable root image.
        if self.server.kind == "external" {
            return self.drawable_pixels(self.window);
        }
        let geometry = text(text(self.server.connection.get_geometry(self.server.root))?.reply())?;
        let x = self.origin.0.clamp(0, i32::from(geometry.width)) as i16;
        let y = self.origin.1.clamp(0, i32::from(geometry.height)) as i16;
        let width = self.size.0.min(geometry.width.saturating_sub(x as u16));
        let height = self.size.1.min(geometry.height.saturating_sub(y as u16));
        let image = text(
            text(self.server.connection.get_image(
                ImageFormat::Z_PIXMAP,
                self.server.root,
                x,
                y,
                width,
                height,
                !0,
            ))?
            .reply(),
        )?;
        if image.data.len() != usize::from(width) * usize::from(height) * 4 {
            return Err(format!(
                "unexpected screenshot format: depth {}, {} bytes for {width}x{height}",
                image.depth,
                image.data.len()
            ));
        }
        Ok((
            width,
            height,
            image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255])
                .collect(),
        ))
    }

    /// Captures the window pixels together with the snapshot of the frame
    /// they show. Saves the mismatched pair as `unmatched-<name>` evidence
    /// when no capture matches its snapshot within ten minutes.
    fn matched_frame(&mut self, name: &str) -> Outcome<(u16, u16, Vec<u8>, UiSnapshot)> {
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            let snapshot = self.snapshot()?;
            let (width, height, rgba) = self.capture_pixels()?;
            if pixels_match_frame(&rgba, width, height, &snapshot) {
                return Ok((width, height, rgba, snapshot));
            }
            if Instant::now() >= deadline {
                let after = self.snapshot()?;
                let path = self.evidence.join(format!("unmatched-{name}.png"));
                text(image::save_buffer(
                    &path,
                    &rgba,
                    u32::from(width),
                    u32::from(height),
                    image::ColorType::Rgba8,
                ))?;
                text(std::fs::write(
                    path.with_extension("snapshots.json"),
                    text(serde_json::to_vec_pretty(&(snapshot, after)))?,
                ))?;
                text(std::fs::write(
                    path.with_extension("trace.json"),
                    text(serde_json::to_vec_pretty(&self.trace_since(0)?))?,
                ))?;
                return Err(format!(
                    "capture `{name}` never matched its semantic frame; unmatched evidence: {}",
                    path.display()
                ));
            }
            self.pause();
        }
    }

    /// Saves pixels, semantics and input trace belonging to the same prepared frame.
    pub fn screenshot(&mut self, name: &str) -> Outcome<PathBuf> {
        let (width, height, rgba, snapshot) = self.matched_frame(name)?;
        // A window that is not being drawn comes back as one flat colour.
        // Sampling every 16th pixel is enough to tell.
        let colours: std::collections::BTreeSet<[u8; 3]> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .step_by(16)
            .map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        if colours.len() < 8 {
            return Err(format!(
                "screenshot `{name}` shows only {} colours: the window is not being drawn",
                colours.len()
            ));
        }
        let file = format!("{:02}-{name}.png", self.screenshots.len() + 1);
        let path = self.evidence.join(&file);
        // Fast compression: these are evidence files, written many times per run.
        let encoder = PngEncoder::new_with_quality(
            BufWriter::new(text(File::create(&path))?),
            CompressionType::Fast,
            FilterType::NoFilter,
        );
        text(encoder.write_image(
            &rgba,
            u32::from(width),
            u32::from(height),
            ExtendedColorType::Rgba8,
        ))?;
        let snapshot_path = path.with_extension("snapshot.json");
        text(std::fs::write(
            &snapshot_path,
            text(serde_json::to_vec_pretty(&snapshot))?,
        ))?;
        let trace: Vec<_> = self
            .trace_since(0)?
            .into_iter()
            .filter(|event| event.seq <= snapshot.trace_seq)
            .collect();
        text(std::fs::write(
            path.with_extension("trace.json"),
            text(serde_json::to_vec_pretty(&trace))?,
        ))?;
        self.screenshots.push(file);
        Ok(path)
    }

    fn device(&self, x: f32, y: f32) -> (i16, i16) {
        (
            (self.origin.0 as f32 + x * self.scale).round() as i16,
            (self.origin.1 as f32 + y * self.scale).round() as i16,
        )
    }

    /// Clears any modifier that was not requested for this pointer gesture.
    fn release_pointer_modifiers(&self) -> Outcome {
        let keep = if self.control_held {
            u16::from(KeyButMask::CONTROL)
        } else {
            0
        };
        self.server.release_held_modifiers(keep)
    }

    /// Sends the button presses and releases together so busy applications
    /// still receive a double click within their click interval.
    fn click_buttons(&self, x: f32, y: f32, button: u8, count: usize) -> Outcome {
        let (x, y) = self.device(x, y);
        let mut events = vec![(MOTION_NOTIFY_EVENT, 0, x, y)];
        for _ in 0..count {
            events.push((BUTTON_PRESS_EVENT, button, x, y));
            events.push((BUTTON_RELEASE_EVENT, button, x, y));
        }
        self.server.fake_together(events)
    }

    /// Sets a server modifier through XTEST without marking it intentional.
    /// Checks that it is held before the interaction and releases the key
    /// afterwards, including when the interaction fails.
    pub fn with_stray_modifier<T>(
        &mut self,
        modifier: KeyButMask,
        interact: impl FnOnce(&mut Self) -> Outcome<T>,
    ) -> Outcome<T> {
        if self.input != InputBackend::XTest {
            return Err("stray modifier testing requires XTEST input".into());
        }
        self.server.release_held_modifiers(0)?;
        let mask = u16::from(modifier);
        let [code] = self.server.keymap.modifier_keys(mask)[..] else {
            return Err(format!("expected one modifier key for {mask:#04x}"));
        };
        self.server.fake(KEY_PRESS_EVENT, code, 0, 0)?;
        let result = (|| {
            if self.server.held_modifiers()? != mask {
                return Err(format!("XTEST did not set modifier {mask:#04x}"));
            }
            interact(self)
        })();
        self.server.fake(KEY_RELEASE_EVENT, code, 0, 0)?;
        result
    }

    /// Delivers a left click with the modifier cleanup deliberately omitted.
    /// Used by the native negative control.
    pub fn click_without_modifier_release(&self, x: f32, y: f32) -> Outcome {
        self.click_buttons(x, y, 1, 1)
    }
}

/// A window with its origin on the root window and its size, in device pixels.
type PlacedWindow = (xproto::Window, (i32, i32), (u16, u16));

/// Finds the mapped window belonging to the spawned process.
fn find_window(server: &XServer, pid: u32) -> Outcome<Option<PlacedWindow>> {
    let connection = &server.connection;
    let pid_atom = text(text(connection.intern_atom(false, b"_NET_WM_PID"))?.reply())?.atom;
    let client_list = text(text(connection.intern_atom(false, b"_NET_CLIENT_LIST"))?.reply())?.atom;
    let managed = text(
        text(connection.get_property(
            false,
            server.root,
            client_list,
            xproto::AtomEnum::WINDOW,
            0,
            1024,
        ))?
        .reply(),
    )?;
    let tree = text(text(connection.query_tree(server.root))?.reply())?;
    for child in managed.value32().into_iter().flatten().chain(tree.children) {
        let belongs_to_app = text(connection.get_property(
            false,
            child,
            pid_atom,
            xproto::AtomEnum::CARDINAL,
            0,
            1,
        ))?
        .reply()
        .ok()
        .is_some_and(|property| {
            property.value32().and_then(|mut values| values.next()) == Some(pid)
        });
        if !belongs_to_app {
            continue;
        }
        let Ok(attributes) = text(connection.get_window_attributes(child))?.reply() else {
            continue;
        };
        let Ok(geometry) = text(connection.get_geometry(child))?.reply() else {
            continue;
        };
        if attributes.map_state == MapState::VIEWABLE
            && geometry.width >= 200
            && geometry.height >= 200
        {
            let origin =
                text(text(connection.translate_coordinates(child, server.root, 0, 0))?.reply())?;
            return Ok(Some((
                child,
                (i32::from(origin.dst_x), i32::from(origin.dst_y)),
                (geometry.width, geometry.height),
            )));
        }
    }
    Ok(None)
}

impl UiDriver for App<'_> {
    fn input_route(&self) -> &'static str {
        self.input.name()
    }

    fn snapshot(&mut self) -> Outcome<UiSnapshot> {
        match self.automation.request(&Request::Snapshot)? {
            Response::Snapshot { snapshot } => {
                snapshot.validate()?;
                Ok(snapshot)
            }
            other => Err(format!("unexpected automation answer: {other:?}")),
        }
    }

    fn trace_since(&mut self, after: u64) -> Outcome<Vec<TraceEvent>> {
        match self.automation.request(&Request::Trace { after })? {
            Response::Trace { events } => Ok(events),
            other => Err(format!("unexpected automation answer: {other:?}")),
        }
    }

    fn pointer_move(&mut self, (x, y): (f32, f32)) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::Move { x, y },
                })
                .map(drop),
            InputBackend::XTest => {
                let (x, y) = self.device(x, y);
                self.server.fake(MOTION_NOTIFY_EVENT, 0, x, y)
            }
        }
    }

    fn control_key(&mut self, held: bool) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::Control { held },
                })
                .map(drop),
            InputBackend::XTest => {
                let (code, _) = self.server.keymap.lookup(KEYSYM_CONTROL)?;
                let event = if held {
                    self.server.release_held_modifiers(0)?;
                    KEY_PRESS_EVENT
                } else {
                    KEY_RELEASE_EVENT
                };
                self.server.fake(event, code, 0, 0)?;
                self.control_held = held;
                Ok(())
            }
        }
    }

    fn pointer_click(&mut self, x: f32, y: f32, count: usize) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::Click { x, y, count },
                })
                .map(drop),
            InputBackend::XTest => {
                self.release_pointer_modifiers()?;
                self.click_buttons(x, y, 1, count)
            }
        }
    }

    fn pointer_right_click(&mut self, x: f32, y: f32) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::RightClick { x, y },
                })
                .map(drop),
            InputBackend::XTest => {
                self.release_pointer_modifiers()?;
                self.click_buttons(x, y, 3, 1)
            }
        }
    }

    fn pointer_drag(&mut self, from: (f32, f32), to: (f32, f32)) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::Drag { from, to },
                })
                .map(drop),
            InputBackend::XTest => {
                self.release_pointer_modifiers()?;
                let (x, y) = self.device(from.0, from.1);
                self.server.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
                self.server.fake(BUTTON_PRESS_EVENT, 1, x, y)?;
                for step in 1..=DRAG_STEPS {
                    let share = step as f32 / DRAG_STEPS as f32;
                    let (x, y) = self.device(
                        from.0 + (to.0 - from.0) * share,
                        from.1 + (to.1 - from.1) * share,
                    );
                    self.server.fake(MOTION_NOTIFY_EVENT, 0, x, y)?;
                    // Let the application draw, as it would between a person's moves.
                    thread::sleep(Duration::from_millis(20));
                }
                let (x, y) = self.device(to.0, to.1);
                self.server.fake(BUTTON_RELEASE_EVENT, 1, x, y)
            }
        }
    }

    fn pointer_scroll(&mut self, at: (f32, f32), notches: i32) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::Scroll { at, notches },
                })
                .map(drop),
            InputBackend::XTest => {
                self.release_pointer_modifiers()?;
                let (x, y) = self.device(at.0, at.1);
                // X11 reports the wheel as buttons 4 (away from the user) and 5 (toward).
                let button = if notches > 0 { 5 } else { 4 };
                // GPUI limits a scroll position to its content only when it
                // draws. Sent apart, the notches of a turn past the end can
                // have a frame drawn between them. The caller then sees the
                // end reached while notches are still to come, and its next
                // turn the other way is spent on their excess.
                let mut events = vec![(MOTION_NOTIFY_EVENT, 0, x, y)];
                for _ in 0..notches.unsigned_abs() {
                    events.push((BUTTON_PRESS_EVENT, button, x, y));
                    events.push((BUTTON_RELEASE_EVENT, button, x, y));
                }
                self.server.fake_together(events)
            }
        }
    }

    fn choose_folder(&mut self, path: Option<&str>) -> Outcome {
        let prompt = self.prepare_folder(path)?;
        self.finish_picker(prompt)
    }

    fn choose_file(&mut self, path: Option<&str>) -> Outcome {
        let prompt = self.prepare_picker(path, "open-file")?;
        self.finish_picker(prompt)
    }

    fn choose_save_path(&mut self, path: Option<&str>) -> Outcome {
        let prompt = self.prepare_picker(path, "save-file")?;
        self.finish_picker(prompt)
    }

    fn read_file(&mut self, path: &str) -> Outcome<String> {
        let path = self.evidence.join(path);
        std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))
    }

    fn change_file(&mut self, path: &str, change: FileChange<'_>) -> Outcome {
        let path = self.evidence.join(path);
        match change {
            FileChange::Write(contents) => text(std::fs::write(&path, contents)),
            FileChange::Replace(contents) => {
                let temporary = path.with_extension("replacement");
                text(std::fs::write(&temporary, contents))?;
                text(std::fs::rename(&temporary, &path))
            }
            FileChange::Remove => text(std::fs::remove_file(&path)),
            FileChange::Rename(to) => text(std::fs::rename(&path, self.evidence.join(to))),
        }
    }

    fn key(&mut self, chord: &str) -> Outcome {
        self.repeat_key(chord, 1)
    }

    fn repeat_key(&mut self, chord: &str, count: usize) -> Outcome {
        if count == 0 {
            return Ok(());
        }
        match self.input {
            InputBackend::Injected => {
                for _ in 0..count {
                    self.automation.request(&Request::Inject {
                        event: InjectedInput::Key {
                            keystroke: chord.to_owned(),
                        },
                    })?;
                }
                Ok(())
            }
            InputBackend::XTest => {
                let mut parts: Vec<&str> = chord.split('-').collect();
                let key = keysym(parts.pop().unwrap_or_default())?;
                let mut held = Vec::new();
                let mut shift = false;
                for modifier in parts {
                    match modifier {
                        "ctrl" => held.push(self.server.keymap.lookup(KEYSYM_CONTROL)?.0),
                        "alt" => held.push(self.server.keymap.lookup(KEYSYM_ALT)?.0),
                        "shift" => shift = true,
                        other => return Err(format!("unknown modifier `{other}` in `{chord}`")),
                    }
                }
                self.server.press_key(key, held, shift, count)
            }
        }
    }

    fn text(&mut self, text: &str) -> Outcome {
        match self.input {
            InputBackend::Injected => self
                .automation
                .request(&Request::Inject {
                    event: InjectedInput::Text {
                        text: text.to_owned(),
                    },
                })
                .map(drop),
            InputBackend::XTest => {
                for character in text.chars() {
                    if !(' '..='~').contains(&character) {
                        return Err(format!("cannot type {character:?}: only printable ASCII"));
                    }
                    self.server
                        .press_key(character as u32, Vec::new(), false, 1)?;
                }
                Ok(())
            }
        }
    }

    fn pause(&mut self) {
        // Interval between observations of the application, not a wait for
        // a particular state.
        thread::sleep(Duration::from_millis(15));
    }

    fn patience(&self) -> Duration {
        Duration::from_secs(600)
    }

    fn checkpoint(&mut self, name: &str) -> Outcome {
        self.screenshot(name).map(drop)
    }

    fn painted(&mut self, id: &str) -> Outcome<Vec<[u8; 3]>> {
        let (width, height, rgba, snapshot) = self.matched_frame(id)?;
        let area = snapshot
            .find(id)
            .and_then(|node| node.visible)
            .ok_or_else(|| format!("`{id}` is not visible"))?;
        let device = |position: f32, limit: u16| {
            ((position * snapshot.scale).round().max(0.) as usize).min(usize::from(limit))
        };
        let (left, right) = (device(area.x, width), device(area.x + area.width, width));
        let (top, bottom) = (device(area.y, height), device(area.y + area.height, height));
        let row = usize::from(width) * 4;
        Ok((top..bottom)
            .flat_map(|y| {
                rgba[y * row + left * 4..y * row + right * 4]
                    .as_chunks::<4>()
                    .0
            })
            .map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect())
    }
}

impl App<'_> {
    /// Process id of the application.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The X window id of the application, for diagnostics.
    pub fn window_id(&self) -> u32 {
        self.window
    }

    /// The GPU adapter the application's window reports, as one line, or
    /// `unknown: <reason>` when it reports none.
    pub fn renderer(&mut self) -> String {
        self.require_renderer()
            .unwrap_or_else(|error| format!("unknown: {error}"))
    }

    /// Returns the window's GPU adapter or fails if it cannot be identified.
    pub fn require_renderer(&mut self) -> Outcome<String> {
        renderer_description(self.automation.request(&Request::Renderer)?)
    }

    /// Ids of every control the application's modules contributed.
    pub fn inventory(&mut self) -> Outcome<Vec<String>> {
        match self.automation.request(&Request::Inventory)? {
            Response::Inventory { controls } => Ok(controls),
            other => Err(format!("unexpected automation answer: {other:?}")),
        }
    }
}

fn renderer_description(response: Response) -> Outcome<String> {
    match response {
        Response::Renderer {
            renderer: Some(info),
        } if !info.device.trim().is_empty() => Ok(format!(
            "{} ({}, {}){}",
            info.device,
            info.driver,
            info.driver_info,
            if info.software { ", software" } else { "" }
        )),
        Response::Renderer { .. } => Err("the renderer reported no adapter".into()),
        other => Err(format!("unexpected answer {other:?}")),
    }
}

/// Checks the pixels actually drawn for the snapshot, rejecting stale or missing markers.
pub fn pixels_match_frame(rgba: &[u8], width: u16, height: u16, snapshot: &UiSnapshot) -> bool {
    let Some(marker) = snapshot.marker else {
        return false;
    };
    if rgba.len() != usize::from(width) * usize::from(height) * 4 {
        return false;
    }
    for row in 0..2 {
        for cell in 0..68 {
            let x = ((marker.x + cell as f32 * 2. + 1.) * snapshot.scale).floor() as usize;
            let y = ((marker.y + row as f32 * 2. + 1.) * snapshot.scale).floor() as usize;
            if x >= usize::from(width) || y >= usize::from(height) {
                return false;
            }
            let offset = (y * usize::from(width) + x) * 4;
            let white = retrowork_workbench::semantics::frame_marker_bit(snapshot.frame, cell, row);
            if !rgba[offset..offset + 3]
                .iter()
                .all(|value| if white { *value > 240 } else { *value < 15 })
            {
                return false;
            }
        }
    }
    true
}

/// The unsaved texts every recovery file in `state` holds, in file name
/// order; none when there are no such files.
pub fn recovered_texts(state: &Path) -> Outcome<Vec<String>> {
    let mut files: Vec<PathBuf> = match fs::read_dir(state) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("recovery") && name.ends_with(".json"))
            })
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(format!("cannot list {}: {error}", state.display())),
    };
    files.sort();
    let mut texts = Vec::new();
    for path in files {
        let bytes = text(fs::read(&path))?;
        let file: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{} is not JSON: {error}", path.display()))?;
        let documents = file["documents"]
            .as_array()
            .ok_or_else(|| format!("{} has no documents", path.display()))?;
        texts.extend(
            documents
                .iter()
                .filter_map(|document| document["text"].as_str().map(str::to_owned)),
        );
    }
    Ok(texts)
}

#[cfg(test)]
mod tests {
    use retrowork_workbench::automation::RendererInfo;

    use super::{
        Keymap, Response, location_entry_has_focus, location_entry_has_text, renderer_description,
    };

    const WIDTH: u16 = 120;

    #[test]
    fn modifier_keys_pick_one_key_of_each_modifier_in_the_mask() {
        // Shift, Lock, Control, Mod1 .. Mod5, two keys each, as a server reports them.
        let keymap = Keymap {
            modifier_keys: vec![50, 62, 66, 0, 37, 105, 64, 108, 77, 0, 0, 0, 133, 134, 0, 0],
            ..Keymap::default()
        };
        let control_and_super = (1 << 2) | (1 << 6);
        assert_eq!(keymap.modifier_keys(control_and_super), [37, 133]);
        assert!(keymap.modifier_keys(1 << 5).is_empty(), "Mod3 has no key");
        assert!(Keymap::default().modifier_keys(1 << 6).is_empty());
    }

    #[test]
    fn renderer_description_requires_an_identified_adapter() {
        assert!(renderer_description(Response::Renderer { renderer: None }).is_err());
        let response = Response::Renderer {
            renderer: Some(RendererInfo {
                device: "llvmpipe".into(),
                driver: "mesa".into(),
                driver_info: "test".into(),
                software: true,
            }),
        };
        assert_eq!(
            renderer_description(response).unwrap(),
            "llvmpipe (mesa, test), software"
        );
    }

    /// A grey chooser whose row 8 is painted with `ring`, when given.
    fn capture(ring: Option<[u8; 3]>) -> Vec<u8> {
        let mut rgba = [240, 240, 240, 255].repeat(usize::from(WIDTH) * 40);
        if let Some([r, g, b]) = ring {
            for pixel in rgba[8 * usize::from(WIDTH) * 4..9 * usize::from(WIDTH) * 4].chunks_mut(4)
            {
                pixel[..3].copy_from_slice(&[r, g, b]);
            }
        }
        rgba
    }

    #[test]
    fn a_focus_ring_across_the_top_is_a_focused_entry() {
        assert!(location_entry_has_focus(
            &capture(Some([53, 132, 228])),
            WIDTH
        ));
    }

    /// A light chooser with dark glyph pixels in every other column of rows
    /// 12 to 27 between `from` and `to`, like typed text in the entry.
    fn typed(from: usize, to: usize) -> Vec<u8> {
        let mut rgba = capture(Some([53, 132, 228]));
        for y in 12..28 {
            for x in (from..to).step_by(2) {
                let at = (y * usize::from(WIDTH) + x) * 4;
                rgba[at..at + 3].copy_from_slice(&[30, 30, 30]);
            }
        }
        rgba
    }

    #[test]
    fn typed_text_is_seen_and_an_empty_entry_or_a_lone_cursor_is_not() {
        assert!(location_entry_has_text(&typed(20, 100), WIDTH));
        assert!(!location_entry_has_text(
            &capture(Some([53, 132, 228])),
            WIDTH
        ));
        // A cursor-sized mark is not text.
        assert!(!location_entry_has_text(&typed(30, 32), WIDTH));
    }

    #[test]
    fn a_chooser_without_an_accent_outline_has_no_focused_entry() {
        assert!(!location_entry_has_focus(&capture(None), WIDTH));
        assert!(!location_entry_has_focus(
            &capture(Some([200, 200, 200])),
            WIDTH
        ));
    }
}
