//! What the configuration files of a project decide for a source file: its
//! indentation, and the ends of its lines when it is saved.
//!
//! They are the `.editorconfig` files that apply to it, and the settings of the
//! formatters that modules [share](share_formatter_settings). A formatter only counts
//! for its language, which the window finds out, so those of all languages are read.
//!
//! Only a regular file of at most 64 KiB is used. A caller resolves once and
//! keeps the result until a file may have changed.

use std::{
    io::{Cursor, ErrorKind},
    panic::catch_unwind,
    path::{Path, PathBuf},
};

use ec4rs::{
    ConfigParser, Properties, PropertiesSource as _,
    property::{EndOfLine, FinalNewline, IndentSize, IndentStyle, TabWidth, TrimTrailingWs},
};
use retrowork_host::{files::Files, place::Place, work::Works};
use retrowork_platform::LineBreak;
use serde::{Deserialize, Serialize};

/// Largest configuration file that is read, in bytes. A larger one is ignored.
const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// The settings of the formatter of a language, which decide about the indentation of
/// its files before `.editorconfig` does.
#[derive(Clone, Copy, Debug)]
pub struct FormatterSettings {
    /// The name that the language is registered with.
    pub language: &'static str,
    /// The names that the file with the settings can have. The one in the nearest folder
    /// above a source counts, and in one folder the first of them. The user reads the
    /// first name as the origin of the indentation.
    pub files: &'static [&'static str],
    /// Finds the indentation in the text of such a file, or says why it cannot be used.
    pub read: fn(&str) -> Result<FormatterIndentation, String>,
}

/// What a formatter does with the indentation. A part that its settings leave open is
/// `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatterIndentation {
    /// Columns of one level.
    pub width: Option<usize>,
    /// Whether a level is a tab character.
    pub tabs: Option<bool>,
}

/// Lets the editor follow the settings of a formatter. For a module to call where it
/// adds its works.
pub fn share_formatter_settings(works: &mut Works, settings: FormatterSettings) {
    works.share(settings);
}

/// What the configuration files of one source file decide. A part they leave
/// open is `None` and comes from the settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileConfig {
    /// The indentation in `.editorconfig`.
    pub(crate) width: Option<usize>,
    pub(crate) tabs: Option<bool>,
    pub(crate) formatters: Vec<FormatterConfig>,
    pub(crate) trims_lines: Option<bool>,
    pub(crate) final_break: Option<bool>,
    pub(crate) line_break: Option<LineBreak>,
    /// Why an `.editorconfig` was ignored, one line each.
    pub(crate) problems: Vec<String>,
}

/// What the settings of a formatter decide for a file, should it have the language.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FormatterConfig {
    pub(crate) language: String,
    pub(crate) indentation: FormatterIndentation,
    /// Why a file with settings was ignored, one line each.
    pub(crate) problems: Vec<String>,
}

impl FileConfig {
    /// Reads the configuration files that apply to `path`.
    pub(crate) fn read(place: &Place, path: &Path) -> Self {
        let files = place.files();
        let mut found = Self::default();
        let mut properties = editorconfig_properties(files, path, &mut found.problems);
        properties.use_fallbacks();
        found.width = match properties.get::<IndentSize>() {
            Ok(IndentSize::Value(width)) => Some(width),
            Ok(IndentSize::UseTabWidth) => match properties.get::<TabWidth>() {
                Ok(TabWidth::Value(width)) => Some(width),
                _ => None,
            },
            Err(_) => None,
        };
        found.tabs = (properties.get::<IndentStyle>().ok()).map(|style| style == IndentStyle::Tabs);
        if let Ok(TrimTrailingWs::Value(trims)) = properties.get() {
            found.trims_lines = Some(trims);
        }
        if let Ok(FinalNewline::Value(ends)) = properties.get() {
            found.final_break = Some(ends);
        }
        found.line_break = match properties.get() {
            Ok(EndOfLine::Lf) => Some(LineBreak::Unix),
            Ok(EndOfLine::CrLf) => Some(LineBreak::Windows),
            _ => None,
        };
        found.formatters = (place.shared::<FormatterSettings>())
            .map(|settings| FormatterConfig::read(settings, files, path))
            .collect();
        found
    }
}

impl FormatterConfig {
    fn read(settings: &FormatterSettings, files: &Files, path: &Path) -> Self {
        let mut found = Self {
            language: settings.language.to_owned(),
            indentation: FormatterIndentation::default(),
            problems: Vec::new(),
        };
        if let Some((file, text)) = found.nearest(settings.files, files, path) {
            // The code is that of another module, whose mistake must not keep the source
            // from being opened.
            let indentation = catch_unwind(|| (settings.read)(&text))
                .unwrap_or_else(|_| Err("RetroWork made a mistake while reading it".to_owned()));
            match indentation {
                Ok(indentation) => found.indentation = indentation,
                Err(reason) => found.problems.push(ignoring(&file, &reason)),
            }
        }
        found
    }

    /// The nearest usable file with one of `names` in the folder of `path` or above it,
    /// with its text. In one folder the names are tried in their order. A candidate that
    /// cannot be read is reported and skipped.
    fn nearest(&mut self, names: &[&str], files: &Files, path: &Path) -> Option<(PathBuf, String)> {
        for folder in path.ancestors().skip(1) {
            for name in names {
                let file = folder.join(name);
                match read_config(files, &file) {
                    Ok(Some(text)) => return Some((file, text)),
                    Ok(None) => {}
                    Err(error) => self.problems.push(ignoring(&file, &error)),
                }
            }
        }
        None
    }
}

/// The text of a configuration file, or `None` if there is no such file.
fn read_config(files: &Files, file: &Path) -> Result<Option<String>, String> {
    match files.read_to_string_up_to(file, MAX_CONFIG_BYTES) {
        Ok(text) => Ok(Some(text)),
        Err(error) => match error.kind() {
            ErrorKind::NotFound => Ok(None),
            ErrorKind::FileTooLarge => Err(format!("it is larger than {MAX_CONFIG_BYTES} bytes")),
            ErrorKind::IsADirectory => Err("it is not a regular file".into()),
            _ => Err(error.to_string()),
        },
    }
}

/// Why `file` is not used, for Output.
fn ignoring(file: &Path, reason: &str) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let folder = file.parent().unwrap_or(file);
    format!("Ignoring {name} in {}: {reason}", folder.display())
}

/// The properties that the `.editorconfig` files above `path` give it. The
/// files are found and read here, one folder at a time up to the first with
/// `root = true`, and parsed by ec4rs; each one that cannot be used is left
/// out and reported in `problems`.
fn editorconfig_properties(files: &Files, path: &Path, problems: &mut Vec<String>) -> Properties {
    let mut parsers = Vec::new();
    for folder in path.ancestors().skip(1) {
        let file = folder.join(".editorconfig");
        let text = match read_config(files, &file) {
            Ok(Some(text)) => text,
            Ok(None) => continue,
            Err(error) => {
                problems.push(ignoring(&file, &error));
                continue;
            }
        };
        match ConfigParser::new(Cursor::new(text)) {
            Ok(parser) => {
                let is_root = parser.is_root;
                parsers.push((folder, parser));
                if is_root {
                    break;
                }
            }
            Err(error) => problems.push(ignoring(&file, &error.to_string())),
        }
    }
    let mut properties = Properties::new();
    // The outermost file first, so a nearer file overrides it.
    for (folder, mut parser) in parsers.into_iter().rev() {
        let relative = path.strip_prefix(folder).unwrap_or(path);
        let mut next = properties.clone();
        match (&mut parser).apply_to(&mut next, relative) {
            Ok(()) => properties = next,
            Err(error) => {
                problems.push(ignoring(&folder.join(".editorconfig"), &error.to_string()))
            }
        }
    }
    properties
}

/// Whether a change of the file at `path` can change what is decided for other files.
#[cfg(feature = "window")]
pub(crate) fn is_config_file(path: &Path, formatters: &[FormatterSettings]) -> bool {
    let names = formatters.iter().flat_map(|settings| settings.files);
    (path.file_name())
        .is_some_and(|name| name == ".editorconfig" || names.into_iter().any(|file| name == *file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{
        line_ends::{LineEnds, Trimmed},
        settings::{Decided, MAX_WIDTH},
    };
    use retrowork_platform::{Indentation, IndentationOrigin, SourceLanguage};
    use std::{fs, sync::Arc};

    /// The formatter of the `.rs` files here. Its settings are `tabs` or a width.
    const FORMATTER: FormatterSettings = FormatterSettings {
        language: "sample",
        files: &["format.conf", ".format.conf"],
        read: |text| match text.trim() {
            "tabs" => Ok(FormatterIndentation {
                tabs: Some(true),
                ..FormatterIndentation::default()
            }),
            "" => Ok(FormatterIndentation::default()),
            "panic" => panic!("a mistake"),
            width => Ok(FormatterIndentation {
                width: Some(width.parse().map_err(|_| "it has no width".to_owned())?),
                tabs: None,
            }),
        },
    };
    const FROM_FORMATTER: IndentationOrigin = IndentationOrigin::Formatter("format.conf");

    /// What is decided for the file at `path`, and what could not be used for that.
    fn read(path: &Path) -> (Decided, Vec<String>) {
        let mut works = Works::default();
        share_formatter_settings(&mut works, FORMATTER);
        let place = Place::without_programs(Arc::new(retrowork_host::files::Disk), works);
        let mut found = FileConfig::read(&place, path);
        let language = SourceLanguage {
            name: "sample",
            ..SourceLanguage::default()
        };
        let is_sample = path.extension().is_some_and(|it| it == "rs");
        let language = is_sample.then_some(&language);
        let decided = Decided::new(&found, language, &[FORMATTER]);
        let mut problems = found.problems;
        problems.append(&mut found.formatters[0].problems);
        (decided, problems)
    }

    fn resolve(folder: &Path, file: &str) -> (Indentation, Vec<String>) {
        let (decided, problems) = read(&folder.join(file));
        (decided.apply(4, false), problems)
    }

    fn indentation(width: usize, tabs: bool, origin: IndentationOrigin) -> Indentation {
        Indentation {
            width,
            tabs,
            origin,
        }
    }

    #[test]
    fn settings_apply_without_configuration_files() {
        let folder = tempfile::tempdir().unwrap();
        let (found, problems) = read(&folder.path().join("a.rs"));
        assert_eq!(
            found.apply(3, true),
            indentation(3, true, IndentationOrigin::Settings)
        );
        assert!(problems.is_empty());
    }

    #[test]
    fn editorconfig_sets_width_and_style() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*.rs]\nindent_style = tab\nindent_size = 8\n[*.txt]\nindent_size = 2\n",
        )
        .unwrap();
        assert_eq!(
            resolve(folder.path(), "a.rs").0,
            indentation(8, true, IndentationOrigin::EditorConfig)
        );
        // A part the file leaves open comes from the settings.
        assert_eq!(
            resolve(folder.path(), "a.txt").0,
            indentation(2, false, IndentationOrigin::EditorConfig)
        );
        assert_eq!(
            resolve(folder.path(), "a.md").0,
            indentation(4, false, IndentationOrigin::Settings)
        );
    }

    #[test]
    fn editorconfig_decides_about_the_ends_of_lines_before_the_settings() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*]\ntrim_trailing_whitespace = true\n\
             [*.md]\ntrim_trailing_whitespace = false\ninsert_final_newline = true\n\
             end_of_line = crlf\n",
        )
        .unwrap();
        let settings = LineEnds {
            trimmed: Trimmed::Edited,
            ..LineEnds::default()
        };
        let ends = |file| read(&folder.path().join(file)).0.line_ends(settings);
        let expected = |trimmed, final_break, line_break| LineEnds {
            trimmed,
            final_break,
            line_break,
        };
        assert_eq!(ends("a.rs"), expected(Trimmed::All, false, None));
        let windows = Some(LineBreak::Windows);
        assert_eq!(ends("a.md"), expected(Trimmed::None, true, windows));
        assert_eq!(Decided::default().line_ends(settings), settings);
    }

    #[test]
    fn tab_indentation_takes_the_tab_width() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*]\nindent_style = tab\ntab_width = 3\n",
        )
        .unwrap();
        assert_eq!(
            resolve(folder.path(), "a.rs").0,
            indentation(3, true, IndentationOrigin::EditorConfig)
        );
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*]\nindent_style = tab\n",
        )
        .unwrap();
        assert_eq!(
            resolve(folder.path(), "a.rs").0,
            indentation(4, true, IndentationOrigin::EditorConfig)
        );
    }

    #[test]
    fn nonsense_widths_are_ignored_or_shortened() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join(".editorconfig");
        fs::write(&config, "root = true\n[*]\nindent_size = 0\n").unwrap();
        assert_eq!(
            resolve(folder.path(), "a.rs").0,
            indentation(4, false, IndentationOrigin::Settings)
        );
        fs::write(&config, "root = true\n[*]\nindent_size = 99\n").unwrap();
        assert_eq!(resolve(folder.path(), "a.rs").0.width, MAX_WIDTH);
    }

    #[test]
    fn a_formatter_wins_over_editorconfig_for_its_language_only() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*]\nindent_style = space\nindent_size = 2\n",
        )
        .unwrap();
        fs::write(folder.path().join("format.conf"), "tabs").unwrap();
        // Width comes from `.editorconfig`, which the formatter leaves open.
        assert_eq!(
            resolve(folder.path(), "a.rs").0,
            indentation(2, true, FROM_FORMATTER)
        );
        assert_eq!(
            resolve(folder.path(), "a.txt").0,
            indentation(2, false, IndentationOrigin::EditorConfig)
        );
    }

    #[test]
    fn the_nearest_settings_of_a_formatter_are_used_and_the_first_name_wins() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("package/src");
        fs::create_dir_all(&source).unwrap();
        fs::write(folder.path().join("format.conf"), "8").unwrap();
        fs::write(folder.path().join("package/.format.conf"), "3").unwrap();
        assert_eq!(
            resolve(&source, "lib.rs").0,
            indentation(3, false, FROM_FORMATTER)
        );
        fs::write(folder.path().join("package/format.conf"), "2").unwrap();
        assert_eq!(resolve(&source, "lib.rs").0.width, 2);
    }

    #[test]
    fn unusable_files_are_reported_and_ignored() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("format.conf"), "wide").unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found, indentation(4, false, IndentationOrigin::Settings));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("format.conf"), "{problems:?}");

        fs::write(folder.path().join("format.conf"), "a".repeat(70_000)).unwrap();
        let (_, problems) = resolve(folder.path(), "a.rs");
        assert!(problems[0].contains("larger than"), "{problems:?}");

        // Settings about something else leave the indentation open.
        fs::write(folder.path().join("format.conf"), "").unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found.origin, IndentationOrigin::Settings);
        assert!(problems.is_empty());

        // A mistake in the code of the other module is one more reason.
        fs::write(folder.path().join("format.conf"), "panic").unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found.origin, IndentationOrigin::Settings);
        assert!(problems[0].contains("made a mistake"), "{problems:?}");

        fs::remove_file(folder.path().join("format.conf")).unwrap();
        fs::write(folder.path().join(".editorconfig"), "[*]\nindent_size").unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found.origin, IndentationOrigin::Settings);
        assert!(
            problems[0].starts_with("Ignoring .editorconfig"),
            "{problems:?}"
        );
    }

    #[test]
    fn configuration_files_are_recognised_by_name() {
        for name in [".editorconfig", "format.conf", ".format.conf"] {
            assert!(is_config_file(
                &Path::new("/project").join(name),
                &[FORMATTER]
            ));
        }
        assert!(!is_config_file(Path::new("/project/main.rs"), &[FORMATTER]));
        assert!(!is_config_file(Path::new("/project/format.conf"), &[]));
        assert!(!is_config_file(Path::new("/"), &[FORMATTER]));
    }

    /// Makes a FIFO with no writer at `path`, which blocks a plain open.
    fn fifo(path: &Path) {
        rustix::fs::mknodat(
            rustix::fs::CWD,
            path,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
    }

    /// Resolves `a.rs` in `folder` on another thread, which must finish soon.
    fn resolve_promptly(folder: &Path) -> (Indentation, Vec<String>) {
        let file = folder.to_owned();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let found = resolve(&file, "a.rs");
            let _ = sender.send(found);
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("reading the configuration files must not block")
    }

    #[test]
    fn special_files_are_ignored_without_blocking() {
        let folder = tempfile::tempdir().unwrap();
        for name in [".editorconfig", "format.conf"] {
            fifo(&folder.path().join(name));
        }
        let (found, problems) = resolve_promptly(folder.path());
        assert_eq!(found, indentation(4, false, IndentationOrigin::Settings));
        assert_eq!(problems.len(), 2, "{problems:?}");
        for (problem, name) in problems.iter().zip([".editorconfig", "format.conf"]) {
            assert!(
                problem.starts_with(&format!("Ignoring {name} in "))
                    && problem.ends_with("it is not a regular file"),
                "{problem}"
            );
        }
    }

    #[test]
    fn a_file_over_the_limit_is_ignored() {
        let folder = tempfile::tempdir().unwrap();
        let padding = "# padding\n".repeat(MAX_CONFIG_BYTES as usize / 10);
        fs::write(
            folder.path().join(".editorconfig"),
            format!("root = true\n[*]\nindent_size = 2\n{padding}"),
        )
        .unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found, indentation(4, false, IndentationOrigin::Settings));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("larger than"), "{problems:?}");
    }

    #[test]
    fn nearer_editorconfig_files_override_and_inherit_and_root_stops_the_search() {
        let folder = tempfile::tempdir().unwrap();
        let inner = folder.path().join("inner");
        fs::create_dir(&inner).unwrap();
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*]\nindent_style = tab\nindent_size = 8\n",
        )
        .unwrap();
        // Overrides the width and inherits the style.
        fs::write(inner.join(".editorconfig"), "[*.rs]\nindent_size = 2\n").unwrap();
        assert_eq!(
            resolve(&inner, "a.rs").0,
            indentation(2, true, IndentationOrigin::EditorConfig)
        );
        // A root file hides the outer one.
        fs::write(
            inner.join(".editorconfig"),
            "root = true\n[*.rs]\nindent_size = 2\n",
        )
        .unwrap();
        assert_eq!(
            resolve(&inner, "a.rs").0,
            indentation(2, false, IndentationOrigin::EditorConfig)
        );
        // An unusable nearer file does not hide a usable outer one.
        fs::remove_file(inner.join(".editorconfig")).unwrap();
        fifo(&inner.join(".editorconfig"));
        let (found, problems) = resolve_promptly(&inner);
        assert_eq!(found, indentation(8, true, IndentationOrigin::EditorConfig));
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn an_unusable_nearer_file_does_not_hide_a_usable_one() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("src");
        fs::create_dir(&source).unwrap();
        fs::write(folder.path().join("format.conf"), "tabs").unwrap();
        // A folder with the name of the file, in the file's own folder.
        fs::create_dir(source.join("format.conf")).unwrap();
        let (found, problems) = resolve(&source, "main.rs");
        assert_eq!(found, indentation(4, true, FROM_FORMATTER));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("Ignoring format.conf in ")
                && problems[0].ends_with("it is not a regular file"),
            "{problems:?}"
        );

        // In one folder the alternate name is tried next.
        fs::write(source.join(".format.conf"), "2").unwrap();
        let (found, problems) = resolve(&source, "main.rs");
        assert_eq!(found, indentation(2, false, FROM_FORMATTER));
        assert_eq!(problems.len(), 1, "{problems:?}");

        fs::remove_dir(source.join("format.conf")).unwrap();
        fifo(&source.join("format.conf"));
        let (found, problems) = resolve_promptly(&source);
        assert_eq!(found, indentation(2, false, FROM_FORMATTER));
        assert_eq!(problems.len(), 1, "{problems:?}");
    }
}
