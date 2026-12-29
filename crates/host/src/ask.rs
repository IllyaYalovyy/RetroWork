//! Questions of programs without a terminal, such as `ssh` that needs a password.
//!
//! Such a program starts another one that asks the user and prints the answer. Here this is
//! once more the program that started it, which passes the question on to that process.

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fmt,
    io::{self, Read as _, Write as _},
    net::Shutdown,
    os::unix::{
        net::{UnixListener, UnixStream},
        process::parent_id,
    },
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    errands::Errands,
    files::{Files, TemporaryFolder},
};

/// The name of the link with which this program is started to ask.
const ASK: &str = "retrowork-ask";
/// The name of the socket beside the link, which takes the question.
const SOCKET: &str = "socket";

/// Stand before a question and before a note that wants no answer.
const QUESTION: u8 = b'?';
const NOTE: u8 = b'!';
/// Follows an answer, as a refusal is one without any bytes.
const ANSWERED: u8 = b'\n';
/// How long a question may take to arrive once its program has connected.
const ARRIVAL_LIMIT: Duration = Duration::from_secs(10);

/// Passes a question on if this process was started for that.
pub(crate) fn main() -> Option<ExitCode> {
    let mut words = env::args_os();
    let link = PathBuf::from(words.next()?);
    if link.file_name()? != ASK {
        return None;
    }
    let question = words.collect::<Vec<_>>().join(&OsString::from(" "));
    // `ssh` says so when the user has to touch a key.
    let is_note = env::var_os("SSH_ASKPASS_PROMPT").is_some_and(|kind| kind == "none");
    let socket = link.with_file_name(SOCKET);
    Some(
        match pass_on(&socket, &question.to_string_lossy(), is_note) {
            Ok(()) => ExitCode::SUCCESS,
            // The program that asked takes this as a refusal.
            Err(_) => ExitCode::FAILURE,
        },
    )
}

fn pass_on(socket: &Path, question: &str, is_note: bool) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    let kind = if is_note { NOTE } else { QUESTION };
    let head = [&[kind][..], &parent_id().to_le_bytes()].concat();
    stream.write_all(&[&head, question.as_bytes()].concat())?;
    stream.shutdown(Shutdown::Write)?;
    if is_note {
        return Ok(());
    }
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer)?;
    if !answer.ends_with(&[ANSWERED]) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    io::stdout().write_all(&answer)
}

/// A question of a program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    /// Tells it from all others.
    pub number: u64,
    /// What the program says.
    pub text: String,
    /// What it waits for.
    pub expects: Expects,
    /// Whether it has just asked the same, so the answer was not right.
    pub is_again: bool,
}

/// What a program that asks waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Expects {
    /// A text that nobody else may see, such as a password.
    Secret,
    /// Another text.
    Text,
    /// No answer. The user has to do something else, such as touching a key.
    Nothing,
}

impl Expects {
    /// Guesses it from what a program asks. Unknown questions are for secrets.
    fn of(question: &str) -> Self {
        let is_choice = ["(yes/no", "'yes'"]
            .iter()
            .any(|part| question.contains(part));
        if is_choice || question.starts_with("Username") {
            Self::Text
        } else {
            Self::Secret
        }
    }
}

/// An answer to a question.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// The number of the question.
    pub number: u64,
    /// One line, or nothing if the user does not want to answer.
    pub text: Option<String>,
}

impl fmt::Debug for Answer {
    /// Leaves out the text, which can be a password.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = formatter.debug_struct("Answer");
        shown.field("number", &self.number);
        shown.field("is_refusal", &self.text.is_none()).finish()
    }
}

/// Programs that wait for answers, by the numbers of their questions.
type Waiting = Mutex<BTreeMap<u64, UnixStream>>;

/// Takes the questions of programs that are started with its
/// [environment](Self::environment), until it is dropped. That refuses to answer the rest.
pub struct Questions {
    folder: TemporaryFolder,
    is_over: Arc<AtomicBool>,
    waiting: Arc<Waiting>,
}

impl Questions {
    /// `asked` gets each question, on another thread. `errands` pass them on.
    pub fn listen(
        files: &Files,
        errands: &Errands,
        asked: impl Fn(Asked) + Send + 'static,
    ) -> io::Result<Self> {
        let folder = TemporaryFolder::new(files, &env::temp_dir(), "retrowork-ask-")?;
        let listener = UnixListener::bind(folder.path().join(SOCKET))?;
        files.symlink(&errands.0, &folder.path().join(ASK))?;
        let is_over = Arc::<AtomicBool>::default();
        let waiting = Arc::<Waiting>::default();
        let (over, waits) = (Arc::clone(&is_over), Arc::clone(&waiting));
        thread::Builder::new()
            .name("questions".into())
            .spawn(move || {
                // Other questions of the window are not mistaken for these.
                let mut number = fastrand::u64(..);
                let mut last = None;
                for stream in listener.incoming().flatten() {
                    if over.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok((asker, text, expects)) = read(&stream) else {
                        continue;
                    };
                    number = number.wrapping_add(1);
                    let mut is_again = false;
                    if expects != Expects::Nothing {
                        lock(&waits).insert(number, stream);
                        let present = Some((asker, text.clone()));
                        is_again = last == present;
                        last = present;
                    }
                    asked(Asked {
                        number,
                        text,
                        expects,
                        is_again,
                    });
                }
            })?;
        Ok(Self {
            folder,
            is_over,
            waiting,
        })
    }

    /// Makes `ssh` and Git ask here.
    pub fn environment(&self) -> impl Iterator<Item = (String, String)> {
        let program = self.folder.path().join(ASK);
        let program = program.to_string_lossy().into_owned();
        // Old versions of `ssh` only ask where there is a display.
        let display = env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
        [
            ("GIT_ASKPASS", program.clone()),
            ("SSH_ASKPASS", program),
            ("SSH_ASKPASS_REQUIRE", "force".into()),
            ("DISPLAY", display),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
    }

    /// Gives an answer to the program that waits for it. Returns false if the question is
    /// not open any more, which changes nothing.
    pub fn answer(&self, answer: Answer) -> bool {
        let Some(mut stream) = lock(&self.waiting).remove(&answer.number) else {
            return false;
        };
        if let Some(text) = answer.text {
            // The program that asked may have ended.
            let _ = stream.write_all(&[text.as_bytes(), &[ANSWERED]].concat());
        }
        true
    }

    /// Whether a program waits for an answer.
    pub fn are_open(&self) -> bool {
        !lock(&self.waiting).is_empty()
    }

    /// Refuses to answer the questions that are open now.
    pub fn refuse_all(&self) {
        lock(&self.waiting).clear();
    }
}

impl Drop for Questions {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::SeqCst);
        self.refuse_all();
        // Wakes the thread, which ends then.
        let _ = UnixStream::connect(self.folder.path().join(SOCKET));
    }
}

/// Returns the process that asks, and what.
fn read(mut stream: &UnixStream) -> io::Result<(u32, String, Expects)> {
    stream.set_read_timeout(Some(ARRIVAL_LIMIT))?;
    let (mut kind, mut asker) = ([0], [0; 4]);
    stream.read_exact(&mut kind)?;
    stream.read_exact(&mut asker)?;
    let mut question = String::new();
    stream.read_to_string(&mut question)?;
    let expects = match kind {
        [NOTE] => Expects::Nothing,
        _ => Expects::of(&question),
    };
    Ok((u32::from_le_bytes(asker), question, expects))
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_answers_that_others_may_see_are_shown() {
        for (question, expects) in [
            (
                "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
                Expects::Text,
            ),
            (
                "Please type 'yes', 'no' or the fingerprint: ",
                Expects::Text,
            ),
            ("Username for 'https://example.org': ", Expects::Text),
            ("me@example.org's password: ", Expects::Secret),
            ("Password for 'https://me@example.org': ", Expects::Secret),
            (
                "Enter passphrase for key '/home/me/.ssh/key': ",
                Expects::Secret,
            ),
            ("Something else?", Expects::Secret),
        ] {
            assert_eq!(Expects::of(question), expects, "{question}");
        }
    }

    #[test]
    fn a_password_is_not_in_messages_for_developers() {
        let answer = |text: Option<&str>| Answer {
            number: 1,
            text: text.map(Into::into),
        };
        let shown = format!("{:?}", answer(Some("sesame")));
        assert_eq!(shown, "Answer { number: 1, is_refusal: false }");
        let shown = format!("{:?}", answer(None));
        assert_eq!(shown, "Answer { number: 1, is_refusal: true }");
    }
}
