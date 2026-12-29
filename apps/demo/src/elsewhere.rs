//! Windows whose projects are on another computer or in a container.

use std::path::{Path, PathBuf};

use retrowork_remote::{ComingHelpers, Elsewhere, RemoteModule, Target};
use sha2::{Digest as _, Sha256};

use crate::Options;

/// The file with the names of sessions that no window has ended.
const SESSIONS: &str = "sessions";

impl Options {
    /// Finds out from `--on` where the projects are, and which words start another window
    /// of this user. Each place has a window of its own, so it also gets a folder of its
    /// own for the state.
    pub fn remote(&mut self, executable: &Path) -> Result<RemoteModule, String> {
        let words = self.words();
        let elsewhere = match self.on.clone() {
            Some(name) => Some(self.elsewhere(name, executable)?),
            None => None,
        };
        Ok(RemoteModule {
            elsewhere,
            program: executable.to_owned(),
            words,
        })
    }

    #[expect(clippy::disallowed_methods, reason = "there is no window yet")]
    fn elsewhere(&mut self, name: String, executable: &Path) -> Result<Elsewhere, String> {
        let mut target = Target::named(&name)?;
        if let Target::Project(path) = &mut target {
            // A project has one window, whichever way leads to it.
            *path = path.canonicalize().unwrap_or_else(|_| path.clone());
        }
        let name = target.name(&name);
        if let Some(state) = &mut self.state_dir {
            *state = state.join("elsewhere").join(folder_name(&name));
        }
        let helpers = ComingHelpers {
            folder: helpers_folder(executable),
            version: env!("RETROWORK_SOURCES").into(),
        };
        let record = (self.state_dir.as_ref()).map(|state| state.join(SESSIONS));
        let title = target.title(&name);
        self.on = Some(name);
        Elsewhere::new(title, target, helpers, record).map_err(|error| error.to_string())
    }

    /// The words that start this window again. Its state has the files that are open and its
    /// size, so what it was started with does not matter any more. Without a state, nothing
    /// else says what to open.
    pub fn words_again(&self) -> Vec<String> {
        if self.state_dir.is_none() {
            return std::env::args().skip(1).collect();
        }
        let mut words = self.words();
        if let Some(name) = &self.on {
            words.extend(["--on".to_owned(), name.clone()]);
        }
        add_paths(
            &mut words,
            [
                ("--automation-socket", &self.automation_socket),
                ("--exit-report", &self.exit_report),
            ],
        );
        words
    }

    /// The words that give another window the same settings, packages and state.
    fn words(&self) -> Vec<String> {
        let mut words = Vec::new();
        if self.samples {
            words.push("--samples".to_owned());
        }
        if self.state_dir.is_none() {
            words.push("--no-state".to_owned());
        }
        add_paths(
            &mut words,
            [
                ("--packages", &self.packages),
                ("--state-dir", &self.state_dir),
                ("--settings", &self.settings),
            ],
        );
        words
    }
}

fn add_paths<const N: usize>(words: &mut Vec<String>, options: [(&str, &Option<PathBuf>); N]) {
    for (option, path) in options {
        // A path that is no text can only come from the environment, which the other
        // window has as well.
        if let Some(path) = path.as_deref().and_then(Path::to_str) {
            words.extend([option.to_owned(), path.to_owned()]);
        }
    }
}

/// A name for a folder that stands for the name of a place.
fn folder_name(name: &str) -> String {
    let name: String = (name.bytes().enumerate())
        .map(|(index, byte)| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'@' => char::from(byte).into(),
            b'.' if index > 0 => ".".to_owned(),
            _ => format!("%{byte:02X}"),
        })
        .collect();
    // A name of a file has at most 255 bytes.
    if name.len() <= 200 {
        return name;
    }
    let digest = Sha256::digest(&name);
    let digest: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{}-{digest}", &name[name.len() - 100..])
}

/// The helpers that come with the program: those of an installation, or else those that
/// were built beside it.
fn helpers_folder(executable: &Path) -> PathBuf {
    let folder = executable.parent().unwrap_or(Path::new("/"));
    match folder.parent().filter(|_| folder.ends_with("bin")) {
        Some(prefix) => prefix.join("share/retrowork/helpers"),
        None => folder.join("helpers"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Environment;

    #[test]
    fn each_place_has_a_folder_for_its_state() {
        for (name, folder) in [
            ("devbox", "devbox"),
            ("me@example.org", "me@example.org"),
            ("podman:tools", "podman%3Atools"),
            ("ssh://me@host:22", "ssh%3A%2F%2Fme@host%3A22"),
            ("..", "%2E."),
        ] {
            assert_eq!(folder_name(name), folder);
        }
        let deep = |last: &str| folder_name(&format!("devcontainer:{}/{last}", "/deep".repeat(60)));
        assert!(deep("app").len() < 255 && deep("app").contains("deep%2Fapp-"));
        assert_ne!(
            deep("app"),
            folder_name(&format!("devcontainer:{}/app", "/deep".repeat(61)))
        );
    }

    #[test]
    fn an_installed_program_has_its_helpers_with_its_other_files() {
        let folder = |program: &str| helpers_folder(Path::new(program));
        assert_eq!(
            folder("/usr/bin/retrowork"),
            Path::new("/usr/share/retrowork/helpers")
        );
        assert_eq!(
            folder("/work/target/debug/retrowork"),
            Path::new("/work/target/debug/helpers")
        );
    }

    #[test]
    fn a_window_begins_again_with_what_its_state_has() {
        let words = "--samples --no-restore --window-size 900x700 --on devbox --state-dir /state \
                     --exit-report /report app src/main.rs:3";
        let words = words.split_whitespace().map(str::to_owned);
        let options = Options::parse(words, &Environment::default()).unwrap();
        assert_eq!(
            options.words_again().join(" "),
            "--samples --state-dir /state --on devbox --exit-report /report"
        );
    }

    #[test]
    fn the_container_of_a_project_has_one_window_whichever_way_leads_to_it() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        std::fs::create_dir(folder.join("app")).unwrap();
        std::os::unix::fs::symlink("app", folder.join("link")).unwrap();
        let window = |path: &Path| {
            let mut options = Options {
                on: Some(format!("devcontainer:{}", path.display())),
                state_dir: Some("/state".into()),
                ..Options::default()
            };
            options.remote(Path::new("/usr/bin/retrowork")).unwrap();
            (options.on.unwrap(), options.state_dir.unwrap())
        };
        let app = folder.join("app");
        let expected = window(&app);
        assert_eq!(expected.0, format!("devcontainer:{}", app.display()));
        for path in ["app/", "link", "app/../app"] {
            assert_eq!(window(&folder.join(path)), expected, "{path}");
        }
        // Another project has another one, also if the user is just there.
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(window(Path::new(".")), window(&here));
    }

    #[test]
    fn a_window_elsewhere_keeps_its_state_apart() {
        let program = Path::new("/usr/bin/retrowork");
        let mut options = Options {
            on: Some("devbox".into()),
            state_dir: Some("/state".into()),
            ..Options::default()
        };
        let remote = options.remote(program).unwrap();
        assert_eq!(remote.elsewhere.unwrap().name(), "devbox");
        assert_eq!(options.state_dir, Some("/state/elsewhere/devbox".into()));
        // The next window begins with the folder that all of them share.
        assert_eq!(remote.words, ["--state-dir", "/state"]);

        options.on = Some("-v".into());
        assert!(options.remote(program).is_err());
        let mut options = Options::default();
        let remote = options.remote(program).unwrap();
        assert!(remote.elsewhere.is_none());
        assert_eq!(remote.words, ["--no-state"]);
    }
}
