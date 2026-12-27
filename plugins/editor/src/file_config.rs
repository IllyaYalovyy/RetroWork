//! What the configuration files of a project decide for a source file: its
//! indentation, and the ends of its lines when it is saved.
//!
//! Each part, such as the width of a level or tab versus spaces, comes from the
//! first of these that sets it:
//!
//! 1. `rustfmt.toml` or `.rustfmt.toml` of a Rust file, found in the file's
//!    folder or the nearest folder above it that has one;
//! 2. the `.editorconfig` files that apply to the file;
//! 3. the editor settings.
//!
//! The files are read from disk, each opened without blocking and used only
//! if it is a regular file of at most 64 KiB, so a caller resolves once and
//! keeps the result until a file may have changed.

use std::{
    fs::OpenOptions,
    io::{self, Cursor, Read as _},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use ec4rs::{
    ConfigParser, Properties, PropertiesSource as _,
    property::{EndOfLine, FinalNewline, IndentSize, IndentStyle, TabWidth, TrimTrailingWs},
};
use retrowork_platform::{Indentation, IndentationOrigin, LineBreak};

use crate::line_ends::{LineEnds, Trimmed};

/// Largest `.editorconfig`, `rustfmt.toml` or `.rustfmt.toml` that is read,
/// in bytes. A larger file is ignored.
const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Widest level accepted from a file; wider values are shortened to it.
pub(crate) const MAX_WIDTH: usize = 16;

/// Names of the files whose change can change what is decided for other files.
pub(crate) fn is_config_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        [".editorconfig", "rustfmt.toml", ".rustfmt.toml"]
            .iter()
            .any(|config| name == *config)
    })
}

/// What the configuration files of one source file decide. A part they leave
/// open is `None` and comes from the settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileConfig {
    width: Option<usize>,
    tabs: Option<bool>,
    origin: Option<IndentationOrigin>,
    trims_lines: Option<bool>,
    final_break: Option<bool>,
    line_break: Option<LineBreak>,
    /// Why a configuration file was ignored, one line each.
    pub(crate) problems: Vec<String>,
}

impl FileConfig {
    /// Reads the configuration files that apply to `path`.
    pub(crate) fn read(path: &Path) -> Self {
        let mut found = Self::default();
        let mut properties = editorconfig_properties(path, &mut found.problems);
        properties.use_fallbacks();
        let width = match properties.get::<IndentSize>() {
            Ok(IndentSize::Value(width)) => Some(width),
            Ok(IndentSize::UseTabWidth) => match properties.get::<TabWidth>() {
                Ok(TabWidth::Value(width)) => Some(width),
                _ => None,
            },
            Err(_) => None,
        };
        let tabs = (properties.get::<IndentStyle>().ok()).map(|style| style == IndentStyle::Tabs);
        found.set(width, tabs, IndentationOrigin::EditorConfig);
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
        if path.extension().is_some_and(|extension| extension == "rs") {
            found.read_rustfmt(path);
        }
        found
    }

    /// Completes what the files leave open with the convention of a language.
    pub(crate) fn or_convention(mut self, convention: Option<(usize, bool)>) -> Self {
        if let Some((width, tabs)) = convention
            && (self.width.is_none() || self.tabs.is_none())
        {
            self.width = self.width.or(Some(width));
            self.tabs = self.tabs.or(Some(tabs));
            self.origin = self.origin.or(Some(IndentationOrigin::Language));
        }
        self
    }

    /// Takes over the parts a file sets, replacing those of lower precedence.
    fn set(&mut self, width: Option<usize>, tabs: Option<bool>, origin: IndentationOrigin) {
        let width = width
            .filter(|width| *width > 0)
            .map(|width| width.min(MAX_WIDTH));
        if width.is_none() && tabs.is_none() {
            return;
        }
        self.width = width.or(self.width);
        self.tabs = tabs.or(self.tabs);
        self.origin = Some(origin);
    }

    fn read_rustfmt(&mut self, path: &Path) {
        let Some((file, text)) = self.nearest_rustfmt(path) else {
            return;
        };
        match text.parse::<toml::Table>() {
            Ok(table) => {
                let width = table
                    .get("tab_spaces")
                    .and_then(toml::Value::as_integer)
                    .and_then(|width| usize::try_from(width).ok());
                let tabs = table.get("hard_tabs").and_then(toml::Value::as_bool);
                self.set(width, tabs, IndentationOrigin::Rustfmt);
            }
            Err(error) => self.problems.push(ignoring(&file, error.message())),
        }
    }

    /// The nearest usable `rustfmt.toml` or `.rustfmt.toml` in the folder of
    /// `path` or above it, with its text. In one folder `rustfmt.toml` comes
    /// first, as in rustfmt. A candidate that cannot be read is reported and
    /// skipped.
    fn nearest_rustfmt(&mut self, path: &Path) -> Option<(PathBuf, String)> {
        for folder in path.ancestors().skip(1) {
            for name in ["rustfmt.toml", ".rustfmt.toml"] {
                let file = folder.join(name);
                match read_config(&file) {
                    Ok(Some(text)) => return Some((file, text)),
                    Ok(None) => {}
                    Err(error) => self.problems.push(ignoring(&file, &error)),
                }
            }
        }
        None
    }

    /// The ends of the lines for these files and the editor settings.
    pub(crate) fn line_ends(&self, settings: LineEnds) -> LineEnds {
        let trimmed = |trims| if trims { Trimmed::All } else { Trimmed::None };
        LineEnds {
            trimmed: self.trims_lines.map_or(settings.trimmed, trimmed),
            final_break: self.final_break.unwrap_or(settings.final_break),
            line_break: self.line_break.or(settings.line_break),
        }
    }

    /// The indentation for these files and the editor settings.
    pub(crate) fn apply(&self, width: usize, tabs: bool) -> Indentation {
        Indentation {
            width: self.width.unwrap_or(width),
            tabs: self.tabs.unwrap_or(tabs),
            origin: self.origin.unwrap_or_default(),
        }
    }
}

/// The text of a configuration file, or `None` if there is no such file.
/// The file is opened without blocking, so a FIFO with no writer cannot stop
/// the UI thread; it must be a regular file of at most [`MAX_CONFIG_BYTES`].
fn read_config(file: &Path) -> Result<Option<String>, String> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(file);
    let opened = match opened {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !opened
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("it is not a regular file".into());
    }
    let mut text = String::new();
    (opened.take(MAX_CONFIG_BYTES + 1))
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    if text.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!("it is larger than {MAX_CONFIG_BYTES} bytes"));
    }
    Ok(Some(text))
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
fn editorconfig_properties(path: &Path, problems: &mut Vec<String>) -> Properties {
    let mut files = Vec::new();
    for folder in path.ancestors().skip(1) {
        let file = folder.join(".editorconfig");
        let text = match read_config(&file) {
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
                files.push((folder, parser));
                if is_root {
                    break;
                }
            }
            Err(error) => problems.push(ignoring(&file, &error.to_string())),
        }
    }
    let mut properties = Properties::new();
    // The outermost file first, so a nearer file overrides it.
    for (folder, mut parser) in files.into_iter().rev() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn resolve(folder: &Path, file: &str) -> (Indentation, Vec<String>) {
        let found = FileConfig::read(&folder.join(file));
        (found.apply(4, false), found.problems)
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
        let found = FileConfig::read(&folder.path().join("a.rs"));
        assert_eq!(
            found.apply(3, true),
            indentation(3, true, IndentationOrigin::Settings)
        );
        assert!(found.problems.is_empty());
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
        let ends = |file| FileConfig::read(&folder.path().join(file)).line_ends(settings);
        let expected = |trimmed, final_break, line_break| LineEnds {
            trimmed,
            final_break,
            line_break,
        };
        assert_eq!(ends("a.rs"), expected(Trimmed::All, false, None));
        let windows = Some(LineBreak::Windows);
        assert_eq!(ends("a.md"), expected(Trimmed::None, true, windows));
        assert_eq!(FileConfig::default().line_ends(settings), settings);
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
    fn rustfmt_wins_over_editorconfig_for_rust_only() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(
            folder.path().join(".editorconfig"),
            "root = true\n[*]\nindent_style = space\nindent_size = 2\n",
        )
        .unwrap();
        fs::write(folder.path().join("rustfmt.toml"), "hard_tabs = true\n").unwrap();
        // Width comes from `.editorconfig`, which rustfmt.toml leaves open.
        assert_eq!(
            resolve(folder.path(), "a.rs").0,
            indentation(2, true, IndentationOrigin::Rustfmt)
        );
        assert_eq!(
            resolve(folder.path(), "a.txt").0,
            indentation(2, false, IndentationOrigin::EditorConfig)
        );
    }

    #[test]
    fn the_nearest_rustfmt_file_is_used_and_visible_name_wins() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("package/src");
        fs::create_dir_all(&source).unwrap();
        fs::write(folder.path().join("rustfmt.toml"), "tab_spaces = 8\n").unwrap();
        fs::write(
            folder.path().join("package/.rustfmt.toml"),
            "tab_spaces = 3\n",
        )
        .unwrap();
        assert_eq!(
            resolve(&source, "lib.rs").0,
            indentation(3, false, IndentationOrigin::Rustfmt)
        );
        fs::write(
            folder.path().join("package/rustfmt.toml"),
            "tab_spaces = 2\n",
        )
        .unwrap();
        assert_eq!(resolve(&source, "lib.rs").0.width, 2);
    }

    #[test]
    fn unusable_files_are_reported_and_ignored() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("rustfmt.toml"), "tab_spaces = [").unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found, indentation(4, false, IndentationOrigin::Settings));
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("rustfmt.toml"), "{problems:?}");

        fs::write(
            folder.path().join("rustfmt.toml"),
            "x = \"".to_owned() + &"a".repeat(70_000) + "\"\n",
        )
        .unwrap();
        let (_, problems) = resolve(folder.path(), "a.rs");
        assert!(problems[0].contains("larger than"), "{problems:?}");

        // Values of the wrong type leave the setting in effect.
        fs::write(
            folder.path().join("rustfmt.toml"),
            "tab_spaces = \"two\"\nhard_tabs = 1\n",
        )
        .unwrap();
        let (found, problems) = resolve(folder.path(), "a.rs");
        assert_eq!(found.origin, IndentationOrigin::Settings);
        assert!(problems.is_empty());

        fs::remove_file(folder.path().join("rustfmt.toml")).unwrap();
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
        for name in [".editorconfig", "rustfmt.toml", ".rustfmt.toml"] {
            assert!(is_config_file(Path::new("/project").join(name).as_path()));
        }
        assert!(!is_config_file(Path::new("/project/main.rs")));
        assert!(!is_config_file(Path::new("/")));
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
        let file = folder.join("a.rs");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let found = FileConfig::read(&file);
            let _ = sender.send((found.apply(4, false), found.problems));
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("reading the configuration files must not block")
    }

    #[test]
    fn special_files_are_ignored_without_blocking() {
        let folder = tempfile::tempdir().unwrap();
        for name in [".editorconfig", "rustfmt.toml"] {
            fifo(&folder.path().join(name));
        }
        let (found, problems) = resolve_promptly(folder.path());
        assert_eq!(found, indentation(4, false, IndentationOrigin::Settings));
        assert_eq!(problems.len(), 2, "{problems:?}");
        for (problem, name) in problems.iter().zip([".editorconfig", "rustfmt.toml"]) {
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
    fn an_unusable_nearer_rustfmt_file_does_not_hide_a_usable_one() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("src");
        fs::create_dir(&source).unwrap();
        fs::write(folder.path().join("rustfmt.toml"), "hard_tabs = true\n").unwrap();
        // A folder with the name of the file, in the file's own folder.
        fs::create_dir(source.join("rustfmt.toml")).unwrap();
        let (found, problems) = resolve(&source, "main.rs");
        assert_eq!(found, indentation(4, true, IndentationOrigin::Rustfmt));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("Ignoring rustfmt.toml in ")
                && problems[0].ends_with("it is not a regular file"),
            "{problems:?}"
        );

        // In one folder the alternate name is tried next.
        fs::write(source.join(".rustfmt.toml"), "tab_spaces = 2\n").unwrap();
        let (found, problems) = resolve(&source, "main.rs");
        assert_eq!(found, indentation(2, false, IndentationOrigin::Rustfmt));
        assert_eq!(problems.len(), 1, "{problems:?}");

        fs::remove_dir(source.join("rustfmt.toml")).unwrap();
        fifo(&source.join("rustfmt.toml"));
        let (found, problems) = resolve_promptly(&source);
        assert_eq!(found, indentation(2, false, IndentationOrigin::Rustfmt));
        assert_eq!(problems.len(), 1, "{problems:?}");
    }
}
