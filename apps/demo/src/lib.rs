//! Composition of the demo application.
//!
//! Everything here is toolkit-independent: which modules are bundled, where
//! packages and state live, and how the command line is read. `main.rs` adds
//! the window.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod about;
mod arrivals;
mod custom_view;
mod elsewhere;
mod gutter_sample;
mod language_sample;
#[expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "it writes from the first moment of the process to its last"
)]
pub mod own_log;
mod panic_sample;

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use retrowork_assistant::AssistantModule;
use retrowork_cargo::CargoModule;
use retrowork_comments::CommentsModule;
use retrowork_comments_view::CommentsViewModule;
use retrowork_editor::EditorModule;
use retrowork_file_finder::FileFinderModule;
use retrowork_git::GitModule;
use retrowork_language_server::LanguageServerModule;
use retrowork_line_tests::LineTestsModule;
use retrowork_local_history::LocalHistoryModule;
use retrowork_log_stats::LogStatsModule;
use retrowork_logs::LogsModule;
use retrowork_platform::{Platform, Tone, here, load_packages};
use retrowork_projects::ProjectsModule;
use retrowork_remote::RemoteModule;
use retrowork_rust::RustModule;
use retrowork_suggestions::SuggestionsModule;
use retrowork_terminal::TerminalModule;
use retrowork_terminal_view::TerminalViewModule;
use retrowork_test_writer::TestWriterModule;

pub use about::BUILD_INFO;
pub use arrivals::{Arrival, Start, Window, start};

/// Help text printed for `--help` and after a command-line error.
pub const USAGE: &str = "\
RetroWork: a native project workbench built on the RetroWork platform.

Usage: retrowork [OPTIONS] [PATH]...

Arguments:
  [PATH]...                   Folders to open as projects, and files to open, maybe at
                              a line and a column, as in src/main.rs:12:5. They open
                              in the window that is open already, if there is one.

Options:
  --on <NAME>                 Open a window for the projects of another computer, as `ssh`
                              takes its name, or of a container that runs, as podman:NAME
                              or docker:NAME. Paths are those of that place then, relative
                              to your home folder there.
  --samples                  Enable the optional log, native-view, gutter, language and panic demonstrations
  --packages <DIR>            Directory of packages to load
                              [default: $RETROWORK_PACKAGES, then installed samples with --samples]
  --state-dir <DIR>           Directory for persisted state, crash recovery and
                              the local configuration choices of projects
                              [default: $XDG_STATE_HOME/retrowork-demo]
  --no-state                  Do not restore or save state or unsaved changes
  --no-restore                Start with an empty window instead of the last
                              session's projects and documents; this session is
                              saved as usual and recent projects are kept
  --settings <FILE>           The user settings file, read at start and whenever it changes
                              [default: $XDG_CONFIG_HOME/retrowork-demo/settings.toml]
  --window-size <W>x<H>       Initial window size in logical pixels
                              [default: as the last session left it]
  --automation-socket <PATH>  Serve the UI automation channel on this Unix socket.
                              For tests: lets a local process observe the window
                              and inject input.
  --exit-report <PATH>        On normal exit, write the event trace and the list of
                              contributed controls to this JSON file. For tests.
  -h, --help                  Print this help
  -V, --version               Print the version and build information
";

/// How the demo was asked to start, from the command line and environment.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// Folders and files to open, after what the last session left open.
    pub open: Vec<Arrival>,
    /// The computer or container that has the projects, if that is not this computer.
    pub on: Option<String>,
    /// Whether the optional sample packages are enabled.
    pub samples: bool,
    /// Directory of packages to load; `None` loads none.
    pub packages: Option<PathBuf>,
    /// Where state and crash recovery are kept; `None` keeps nothing (`--no-state`).
    pub state_dir: Option<PathBuf>,
    /// Whether the last session's projects and documents are reopened.
    pub restore: bool,
    /// The user settings file; `None` uses only defaults and project settings.
    pub settings: Option<PathBuf>,
    /// Initial window width and height in logical pixels; `None` opens the
    /// window as the last session left it.
    pub window_size: Option<(f32, f32)>,
    /// Unix socket that serves UI automation; `None` leaves automation off.
    pub automation_socket: Option<PathBuf>,
    /// File written as the application quits; `None` writes nothing.
    pub exit_report: Option<PathBuf>,
    /// Whether to print the usage text and exit.
    pub help: bool,
    /// Whether to print build information without opening a window.
    pub version: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            open: Vec::new(),
            on: None,
            samples: false,
            packages: None,
            state_dir: None,
            restore: true,
            settings: None,
            window_size: None,
            automation_socket: None,
            exit_report: None,
            help: false,
            version: false,
        }
    }
}

/// Where things are when the command line does not say.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    /// `RETROWORK_PACKAGES`: the package directory.
    pub packages: Option<OsString>,
    /// `XDG_STATE_HOME`: the base folder for persisted state.
    pub xdg_state_home: Option<OsString>,
    /// `XDG_CONFIG_HOME`: the base folder for the user settings file.
    pub xdg_config_home: Option<OsString>,
    /// `HOME`: the fallback base when an XDG folder is unset.
    pub home: Option<OsString>,
}

impl Environment {
    /// Reads the variables of the running process.
    pub fn from_process() -> Self {
        Self {
            packages: std::env::var_os("RETROWORK_PACKAGES"),
            xdg_state_home: std::env::var_os("XDG_STATE_HOME"),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME"),
            home: std::env::var_os("HOME"),
        }
    }
}

impl Options {
    /// Parses command-line arguments (without the program name).
    pub fn parse(
        args: impl IntoIterator<Item = String>,
        environment: &Environment,
    ) -> Result<Self, String> {
        let base = |variable: &Option<OsString>, below_home: &str| {
            variable
                .as_ref()
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    environment
                        .home
                        .as_ref()
                        .filter(|value| !value.is_empty())
                        .map(|home| Path::new(home).join(below_home))
                })
                .map(|base| base.join("retrowork-demo"))
        };
        let mut options = Options {
            packages: environment
                .packages
                .as_ref()
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            state_dir: base(&environment.xdg_state_home, ".local/state"),
            settings: base(&environment.xdg_config_home, ".config")
                .map(|folder| folder.join("settings.toml")),
            ..Options::default()
        };
        let mut words = Vec::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let mut value =
                |name: &str| args.next().ok_or_else(|| format!("`{name}` needs a value"));
            match arg.as_str() {
                "-h" | "--help" => options.help = true,
                "-V" | "--version" => options.version = true,
                "--on" => options.on = Some(value("--on")?),
                "--samples" => options.samples = true,
                "--packages" => options.packages = Some(value("--packages")?.into()),
                "--state-dir" => options.state_dir = Some(value("--state-dir")?.into()),
                "--no-state" => options.state_dir = None,
                "--no-restore" => options.restore = false,
                "--settings" => options.settings = Some(value("--settings")?.into()),
                "--automation-socket" => {
                    options.automation_socket = Some(value("--automation-socket")?.into());
                }
                "--exit-report" => options.exit_report = Some(value("--exit-report")?.into()),
                "--window-size" => {
                    let text = value("--window-size")?;
                    let size = text
                        .split_once('x')
                        .and_then(|(width, height)| {
                            Some((width.parse::<f32>().ok()?, height.parse::<f32>().ok()?))
                        })
                        .filter(|(width, height)| {
                            (200.0..=10_000.0).contains(width) && (200.0..=10_000.0).contains(height)
                        })
                        .ok_or_else(|| {
                            format!("`--window-size {text}` is not <width>x<height> between 200 and 10000")
                        })?;
                    options.window_size = Some(size);
                }
                "--" => words.extend(args.by_ref()),
                option if option.starts_with('-') => {
                    return Err(format!("unknown argument `{option}`"));
                }
                _ => words.push(arg),
            }
        }
        let home = environment.home.as_ref().map(Path::new);
        options.open = (words.into_iter())
            .map(|word| match &options.on {
                None => Arrival::here(&word),
                Some(_) => Ok(Arrival::there(word, home)),
            })
            .collect::<Result<_, _>>()?;
        Ok(options)
    }

    /// Looks for the installer-owned samples beside the executable's prefix.
    /// An explicit package directory always takes precedence.
    #[expect(clippy::disallowed_methods, reason = "there is no window yet")]
    pub fn find_installed_samples(&mut self, executable: &Path) {
        if self.samples
            && self.packages.is_none()
            && let Some(bin) = executable.parent()
            && bin.ends_with("bin")
            && let Some(prefix) = bin.parent()
        {
            let packages = prefix.join("share/retrowork/packages");
            if packages.is_dir() {
                self.packages = Some(packages);
            }
        }
    }
}

/// Builds the platform of the demo for projects on this computer.
pub fn build_platform(options: &Options) -> Platform {
    build_platform_on(options, RemoteModule::default())
}

/// Builds the platform of the demo for projects where `remote` leads to: bundled modules,
/// then packages from disk, then the user settings file and persisted state.
#[expect(clippy::disallowed_methods, reason = "there is no window yet")]
pub fn build_platform_on(options: &Options, remote: RemoteModule) -> Platform {
    let mut builder = Platform::builder();
    if let Some(elsewhere) = &remote.elsewhere {
        builder = builder.project(elsewhere.name(), elsewhere.route());
    }
    let mut builder = builder
        .module(remote)
        .module(retrowork_workbench::views::WorkbenchModule)
        .module(about::AboutModule(options.state_dir.clone()))
        .module(arrivals::ArrivalsModule(options.open.clone()))
        .module(EditorModule)
        .module(ProjectsModule::with_local_state(
            (options.state_dir.as_ref()).map(|directory| directory.join("projects")),
        ))
        .module(GitModule)
        .module(FileFinderModule)
        .module(CommentsModule::with_folder(
            (options.state_dir.as_ref()).map(|directory| directory.join("comments")),
        ))
        .module(CommentsViewModule)
        .module(LocalHistoryModule::with_folder(
            (options.state_dir.as_ref()).map(|directory| directory.join("history")),
        ))
        .module(AssistantModule)
        .module(SuggestionsModule)
        .module(TerminalModule)
        .module(TerminalViewModule)
        .module(TestWriterModule)
        .module(LineTestsModule)
        .module(CargoModule)
        .module(retrowork_ninja::NinjaModule)
        .module(LanguageServerModule)
        .module(RustModule);
    if options.samples {
        builder = builder
            .module(LogsModule)
            .module(LogStatsModule)
            .module(custom_view::CustomViewModule)
            .module(gutter_sample::GutterSample)
            .module(language_sample::LanguageSample)
            .module(panic_sample::PanicSample);
    }
    let mut problems = Vec::new();
    if let Some(directory) = &options.packages {
        let (packages, errors) = load_packages(here().files(), directory);
        problems.extend(errors.into_iter().map(|error| error.to_string()));
        for package in packages {
            builder = builder.module(package);
        }
    }
    if let Some(file) = &options.settings {
        builder = builder.user_settings(file);
    }
    if let Some(directory) = &options.state_dir {
        builder = builder
            .state_file(directory.join("state.json"))
            .recovery_directory(directory);
    }
    if !options.restore {
        builder = builder.start_empty();
    }
    let platform = builder.build();
    for problem in problems {
        platform
            .shell()
            .output()
            .append(format!("Package was not loaded: {problem}"), Tone::Warning);
    }
    platform
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str], environment: &Environment) -> Result<Options, String> {
        Options::parse(args.iter().map(|arg| (*arg).to_owned()), environment)
    }

    #[test]
    fn words_for_another_computer_are_looked_up_there() {
        let environment = Environment {
            home: Some("/home/me".into()),
            ..Environment::default()
        };
        let there = |readings: &[&str]| {
            Arrival::There(readings.iter().map(|&reading| reading.to_owned()).collect())
        };
        // The place can also follow the files.
        let words = [
            "app",
            "/home/me/app/main.rs:3",
            "--on",
            "devbox",
            "--",
            "-odd",
        ];
        let options = parse(&words, &environment).unwrap();
        assert_eq!(options.on.as_deref(), Some("devbox"));
        // The shell here writes the home folder of this computer in place of `~`.
        let main = there(&["/home/me/app/main.rs:3", "~/app/main.rs:3"]);
        assert_eq!(options.open, [there(&["app"]), main, there(&["-odd"])]);
        assert!(parse(&["--on"], &environment).is_err());
    }

    #[test]
    fn installed_samples_use_the_executable_prefix_unless_overridden() {
        let prefix = tempfile::tempdir().unwrap();
        let executable = prefix.path().join("bin/retrowork");
        let packages = prefix.path().join("share/retrowork/packages");
        std::fs::create_dir_all(&packages).unwrap();

        let mut normal = Options::default();
        normal.find_installed_samples(&executable);
        assert_eq!(normal.packages, None);

        let mut samples = parse(&["--samples"], &Environment::default()).unwrap();
        samples.find_installed_samples(&prefix.path().join("target/debug/retrowork"));
        assert_eq!(samples.packages, None);
        samples.find_installed_samples(&executable);
        assert_eq!(samples.packages, Some(packages));

        let env = Environment {
            packages: Some("/external".into()),
            ..Environment::default()
        };
        let mut samples = parse(&["--samples"], &env).unwrap();
        samples.find_installed_samples(&executable);
        assert_eq!(samples.packages, Some("/external".into()));

        let mut samples = parse(&["--samples", "--packages", "/explicit"], &env).unwrap();
        samples.find_installed_samples(&executable);
        assert_eq!(samples.packages, Some("/explicit".into()));
    }

    #[test]
    fn ordinary_startup_loads_no_sample_plugins() {
        let empty = tempfile::tempdir().unwrap();
        let platform = build_platform(&Options {
            packages: Some(empty.path().into()),
            ..Options::default()
        });
        assert!(platform.modules().iter().all(|report| report.is_active()));
        assert!(
            platform.modules().iter().all(|report| !report
                .manifest
                .id
                .as_str()
                .starts_with("sample.")
                && report.manifest.id.as_str() != "retrowork.logs")
        );
        assert!(
            platform
                .services()
                .get::<retrowork_projects::ProjectWorkspace>()
                .is_some()
        );
        assert!(
            platform
                .services()
                .get::<retrowork_language_server::LanguageServers>()
                .is_some_and(|servers| servers.servers().is_empty()),
            "language servers start only for open sources"
        );
    }

    #[test]
    fn an_application_release_keeps_packages_for_the_module_versions_it_has() {
        let packages = tempfile::tempdir().unwrap();
        let options = Options {
            samples: true,
            packages: Some(packages.path().into()),
            ..Options::default()
        };
        // A package that uses every bundled module, as written when they first
        // stated a version.
        let mut manifest = String::from(
            "id = \"installed\"\nname = \"Installed\"\nversion = \"1.0.0\"\n\
             kind = \"declarative\"\nrequires-api = \"^0.1\"\n",
        );
        for module in build_platform(&options).modules().iter() {
            let id = &module.manifest.id;
            manifest += &format!("[[dependency]]\nid = \"{id}\"\nversion = \"^0.1\"\n");
        }
        let folder = packages.path().join("installed");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("package.toml"), manifest).unwrap();
        let platform = build_platform(&options);
        let modules = platform.modules();
        let installed = (modules.iter())
            .find(|module| module.manifest.id.as_str() == "installed")
            .unwrap();
        assert!(installed.is_active(), "{:?}", installed.state);
    }

    #[test]
    fn the_sample_language_is_optional_alongside_rust() {
        for samples in [false, true] {
            let platform = build_platform(&Options {
                samples,
                ..Options::default()
            });
            let languages = platform
                .services()
                .get::<retrowork_editor::SourceLanguages>()
                .unwrap();
            let language = |path| languages.for_path(Path::new(path)).map(|rules| rules.name);
            assert_eq!(language("lib.rs"), Some("rust"));
            assert_eq!(language("notes.txt"), None);
            assert_eq!(language("example.rws"), samples.then_some("sample-script"));
            assert_eq!(
                languages.contributor("rust").unwrap().as_str(),
                retrowork_rust::MODULE_ID
            );
            assert_eq!(
                languages
                    .contributor("sample-script")
                    .as_ref()
                    .map(|id| id.as_str()),
                samples.then_some("sample.script"),
            );
        }
    }

    #[test]
    fn defaults_come_from_the_environment() {
        let options = parse(&[], &Environment::default()).unwrap();
        assert_eq!(options.packages, None);
        assert_eq!(options.state_dir, None, "no HOME, nowhere to save");
        assert_eq!(options.window_size, None);

        assert_eq!(options.settings, None);
        let environment = Environment {
            packages: Some("/opt/pkgs".into()),
            xdg_state_home: None,
            xdg_config_home: None,
            home: Some("/home/u".into()),
        };
        let options = parse(&[], &environment).unwrap();
        assert_eq!(options.packages, Some("/opt/pkgs".into()));
        assert_eq!(
            options.state_dir,
            Some("/home/u/.local/state/retrowork-demo".into())
        );
        assert_eq!(
            options.settings,
            Some("/home/u/.config/retrowork-demo/settings.toml".into())
        );

        let environment = Environment {
            xdg_state_home: Some("/state".into()),
            xdg_config_home: Some("/config".into()),
            ..environment
        };
        let options = parse(&[], &environment).unwrap();
        assert_eq!(options.state_dir, Some("/state/retrowork-demo".into()));
        assert_eq!(
            options.settings,
            Some("/config/retrowork-demo/settings.toml".into())
        );
    }

    #[test]
    fn arguments_override_the_environment() {
        let environment = Environment {
            packages: Some("/opt/pkgs".into()),
            xdg_state_home: Some("/state".into()),
            xdg_config_home: Some("/config".into()),
            home: None,
        };
        let options = parse(
            &[
                "--packages",
                "p",
                "--state-dir",
                "s",
                "--settings",
                "user.toml",
                "--window-size",
                "900x600",
                "--automation-socket",
                "/tmp/a.sock",
                "--exit-report",
                "/tmp/exit.json",
            ],
            &environment,
        )
        .unwrap();
        assert_eq!(
            options,
            Options {
                open: Vec::new(),
                on: None,
                samples: false,
                packages: Some("p".into()),
                state_dir: Some("s".into()),
                restore: true,
                settings: Some("user.toml".into()),
                window_size: Some((900., 600.)),
                automation_socket: Some("/tmp/a.sock".into()),
                exit_report: Some("/tmp/exit.json".into()),
                help: false,
                version: false,
            }
        );
        assert_eq!(
            parse(&["--no-state"], &environment).unwrap().state_dir,
            None
        );
        assert!(parse(&["-h"], &environment).unwrap().help);
        assert!(parse(&["--version"], &environment).unwrap().version);
        assert!(!parse(&["--no-restore"], &environment).unwrap().restore);
    }

    #[test]
    fn no_restore_starts_empty_and_keeps_the_saved_session() {
        let state = tempfile::tempdir().unwrap();
        let file = state.path().join("file.txt");
        std::fs::write(&file, "text\n").unwrap();
        let saved = serde_json::json!({
            "schema": 1,
            "documents": [{ "kind": retrowork_editor::DOCUMENT_SOURCE, "resource": file }],
        });
        std::fs::write(state.path().join("state.json"), saved.to_string()).unwrap();
        let options = |restore| Options {
            state_dir: Some(state.path().into()),
            restore,
            ..Options::default()
        };
        assert_eq!(build_platform(&options(true)).shell().documents().len(), 1);
        assert!(
            build_platform(&options(false))
                .shell()
                .documents()
                .is_empty()
        );
    }

    #[test]
    fn bad_arguments_are_rejected_with_a_reason() {
        let environment = Environment::default();
        for (args, expected) in [
            (&["--frobnicate"][..], "unknown argument `--frobnicate`"),
            (&["--packages"][..], "`--packages` needs a value"),
            (&["--window-size", "big"][..], "is not <width>x<height>"),
            (&["--window-size", "10x10"][..], "between 200 and 10000"),
            (&["--window-size", "800xNaN"][..], "is not <width>x<height>"),
        ] {
            let error = parse(args, &environment).unwrap_err();
            assert!(error.contains(expected), "{args:?}: {error}");
        }
    }
}
