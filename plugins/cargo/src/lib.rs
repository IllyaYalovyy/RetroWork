//! Cargo support: a bundled module that registers a [`ProjectProvider`] for
//! directories with a `Cargo.toml`.
//!
//! - Discovery reads workspace metadata and tries to resolve locked dependencies offline.
//! - Build, run and test run `cargo build|run|test` with messages as JSON,
//!   narrowed to the selected package or target.
//! - Compiler messages in that JSON become diagnostics; their rendered text
//!   and every other line are shown as output, in the colours of a terminal.
//! - Test runs also report each test's result, captured output and failure
//!   place, read from the test harness's output, and can be narrowed to
//!   chosen tests for a rerun.
//! - Every Cargo project starts with the build configurations Debug and
//!   Release. The Cargo part of a build configuration, [`CargoSettings`],
//!   holds the profile, features, target triple and extra Cargo arguments
//!   that every action uses; they are checked against the project's
//!   metadata before anything runs.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod coverage;
mod covering;
mod metadata;
mod settings;
mod test_output;
mod toolchain;
#[cfg(feature = "window")]
mod window;
mod works;
mod workspace_manifests;
pub use settings::CargoSettings;
pub use toolchain::{Toolchain, without_install};
#[cfg(feature = "window")]
pub use window::CargoModule;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use retrowork_host::{
    RawPath,
    files::Files,
    place::Place,
    task::{
        Captured, MAX_LINE_BYTES, OutputLine, ProcessSpec, Stream, TaskOutcome, capture_with_cancel,
    },
    work::{Cancellation, Works},
};
use retrowork_platform::{TextLine, TextPoint, Tone, document_file::identity};
use retrowork_projects::{
    ActionId, BuildConfiguration, DebugTest, DependencyFiles, Diagnostic, DiagnosticDetails, Fix,
    FixPart, Interpretation, Location, OutputReader, Project, ProjectProvider, RelatedInformation,
    Request, Scope, SettingField, Severity, Target, TargetKind, Tools, Unit,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use test_output::Tests;

/// Module id of Cargo support.
pub const MODULE_ID: &str = "retrowork.cargo";

/// The program run for every Cargo action.
const CARGO: &str = "cargo";

/// Reports compiler messages as JSON, with their text as rustc prints it in a
/// terminal.
const MESSAGE_FORMAT: &str = "--message-format=json-diagnostic-rendered-ansi";
const COLOR: &str = "--color=always";
/// Has what the checks build, in the folder with the build output of the project.
const CHECK_FOLDER: &str = "retrowork-check";
/// Goes on with the other test programs after one that failed, so that no
/// result is missing.
const KEEP_TESTING: &str = "--no-fail-fast";

/// Resolve from the local Cargo cache without creating or changing a lockfile.
pub const LOCKED_METADATA_ARGS: [&str; 2] = ["--offline", "--locked"];

/// Asks Cargo for the canonical workspace folder of the manifest in
/// `package`. Does not resolve dependencies or build code.
pub fn workspace_root(
    place: &Place,
    package: &Path,
    cancellation: &Cancellation,
) -> Result<PathBuf, String> {
    let mut query = |spec: &ProcessSpec| ask_shortly(place, spec, cancellation);
    let mut tools = Tools::new(place.files(), &mut query);
    let spec = toolchain::check_cargo(package, &mut tools, ProcessSpec::new(CARGO, package))?;
    locate_workspace(place, spec, cancellation)
}

/// Runs a tool that has a short answer.
fn ask_shortly(
    place: &Place,
    spec: &ProcessSpec,
    cancellation: &Cancellation,
) -> Result<Captured, String> {
    capture_with_cancel(
        place,
        spec,
        64 * 1024,
        Duration::from_secs(10),
        cancellation,
    )
}

/// Locates a workspace using an already selected Cargo invocation.
pub fn locate_workspace(
    place: &Place,
    spec: ProcessSpec,
    cancellation: &Cancellation,
) -> Result<PathBuf, String> {
    let spec = spec.args([
        "locate-project",
        "--workspace",
        "--frozen",
        "--color",
        "never",
    ]);
    let output = ask_shortly(place, &spec, cancellation)?;
    if !output.outcome.succeeded() {
        return Err(tool_failure("locate-project", &output));
    }
    let result: Value = serde_json::from_str(&output.stdout).map_err(|error| error.to_string())?;
    let manifest = result["root"]
        .as_str()
        .ok_or("Cargo did not report a root")?;
    let folder = Path::new(manifest)
        .parent()
        .ok_or("Cargo reported a manifest without a folder")?;
    (place.files().canonicalize(folder)).map_err(|error| error.to_string())
}

/// Reads and drives Cargo projects.
#[derive(Debug, Default)]
pub struct CargoProvider;

const CHECK: &str = "cargo.check";
const CLIPPY: &str = "cargo.clippy";
const CLEAN: &str = "cargo.clean";
const DOC: &str = "cargo.doc";

/// Has a shell start a program in the folder that comes before it. Not every `env` can.
const CHANGE_FOLDER: &str = r#"cd "$0" && exec "$@""#;

/// `text` as a value in the configuration of Cargo.
fn quoted(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}

/// Cargo's selector flag for one target of `kind`, if it has one.
fn target_flag(kind: &TargetKind) -> Option<&'static str> {
    match kind {
        TargetKind::Binary => Some("--bin"),
        TargetKind::Test => Some("--test"),
        TargetKind::Example => Some("--example"),
        TargetKind::Benchmark => Some("--bench"),
        TargetKind::Library | TargetKind::BuildScript | TargetKind::Other(_) => None,
    }
}

fn tool_failure(command: &str, output: &Captured) -> String {
    let lines: Vec<&str> = output
        .stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let last = lines.len().saturating_sub(3);
    let details = if last == 0 {
        lines.join(" ")
    } else {
        let lead = lines[..last]
            .iter()
            .find(|line| line.trim_start().starts_with("error:"))
            .unwrap_or(&lines[0]);
        format!("{lead} {}", lines[last..].join(" "))
    };
    let status = match &output.outcome {
        TaskOutcome::Exited(code) => format!("exit code {code}"),
        TaskOutcome::Signalled(signal) => format!("signal {signal}"),
        TaskOutcome::Cancelled => "cancelled".to_owned(),
    };
    if details.is_empty() {
        format!("cargo {command} failed ({status})")
    } else {
        format!("cargo {command} failed ({status}): {details}")
    }
}

fn severity(level: &str) -> Option<Severity> {
    match level {
        "error" | "error: internal compiler error" => Some(Severity::Error),
        "warning" => Some(Severity::Warning),
        "note" | "help" => Some(Severity::Note),
        _ => None,
    }
}

/// Finds the sources that compiler messages name.
#[derive(Clone, Copy)]
struct Sources<'a> {
    files: &'a Files,
    /// The folder of the workspace, where the relative paths start.
    root: &'a Path,
}

impl<'a> Sources<'a> {
    fn of(files: &'a Files, project: &'a Project) -> Self {
        let root = &project.root;
        Self { files, root }
    }

    /// The file and the start of a span of a compiler message.
    fn place(self, span: &Value) -> Option<(RawPath, TextPoint)> {
        let file = span.get("file_name")?.as_str()?;
        Some((
            // Open documents are known by their paths without links.
            identity(self.files, &self.root.join(file)).into(),
            TextPoint::new(number(span, "line_start"), number(span, "column_start")),
        ))
    }
}

/// Reads one `compiler-message` from Cargo's JSON output.
fn compiler_message(sources: Sources<'_>, message: &Value) -> Vec<Interpretation> {
    let mut items: Vec<_> = rendered(message).map(Interpretation::Line).collect();
    items.extend(compiler_diagnostic(sources, message).map(Interpretation::Diagnostic));
    items
}

/// The lines of a compiler message as rustc printed it, in its colours. Each
/// is cut as in the build output.
fn rendered(message: &Value) -> impl Iterator<Item = TextLine> {
    let text = message["rendered"].as_str().unwrap_or_default();
    (TextLine::styled(text).into_iter()).map(|line| displayed_line(line, false))
}

fn compiler_diagnostic(sources: Sources<'_>, message: &Value) -> Option<Diagnostic> {
    let severity = severity(message.get("level")?.as_str()?)?;
    // Summaries such as "aborting due to 2 previous errors" have no span and
    // are not problems of their own.
    let primary = message
        .get("spans")
        .and_then(Value::as_array)
        .and_then(|spans| spans.iter().find(|span| is_primary(span)))?;
    let location = sources.place(primary).map(|(file, start)| Location {
        file: file.into(),
        line: start.line,
        column: start.column,
    });
    let end = TextPoint::new(number(primary, "line_end"), number(primary, "column_end"));
    let mut text = message["message"].as_str().unwrap_or_default().to_owned();
    if let Some(code) = message["code"]["code"]
        .as_str()
        .filter(|code| code.starts_with("clippy::"))
    {
        text.push_str(&format!(" [{code}]"));
    }
    Some(Diagnostic {
        severity,
        message: text,
        end: location.is_some().then_some(end),
        details: Arc::new(compiler_details(sources, message, location.as_ref())),
        location,
    })
}

/// The entries of the list `key` of `value`, or none.
fn entries<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

fn spans(value: &Value) -> impl Iterator<Item = &Value> {
    entries(value, "spans")
}

/// What a compiler message about `location` says besides its text: its code
/// and rustc's explanation of it, the labels of its spans, its notes, help and
/// suggestions, and the whole message as rustc printed it.
fn compiler_details(
    sources: Sources<'_>,
    message: &Value,
    location: Option<&Location>,
) -> DiagnosticDetails {
    let mut related: Vec<_> = spans(message)
        .filter_map(|span| {
            let label = span
                .get("label")?
                .as_str()
                .filter(|label| !label.is_empty())?;
            Some(RelatedInformation {
                kind: String::new(),
                message: label.to_owned(),
                place: sources.place(span),
            })
        })
        .collect();
    let mut link = None;
    let mut fixes = Vec::new();
    for child in entries(message, "children") {
        let text = child["message"].as_str().unwrap_or_default();
        if let Some(address) = text.strip_prefix("for further information visit ") {
            link = Some(address.to_owned());
        }
        if let Some(location) = location {
            fixes.extend(suggested_fixes(sources, child, text, &location.file));
        }
        let new = spans(child).filter_map(|span| span["suggested_replacement"].as_str());
        related.push(RelatedInformation {
            kind: child["level"].as_str().unwrap_or_default().to_owned(),
            message: with_new_text(text, new),
            place: (spans(child).find(|span| is_primary(span)))
                .or_else(|| spans(child).next())
                .and_then(|span| sources.place(span)),
        });
    }
    let mut report: Vec<_> = rendered(message).collect();
    while report.last().is_some_and(|line| line.text.is_empty()) {
        report.pop();
    }
    DiagnosticDetails {
        code: message["code"]["code"].as_str().map(str::to_owned),
        link,
        explanation: (message["code"]["explanation"].as_str())
            .filter(|text| !text.trim().is_empty())
            .map(explanation),
        rendered: report,
        related,
        fixes,
    }
}

/// The words of a suggestion and the texts that it puts in, the way rustc
/// writes them on one line.
fn with_new_text<'a>(message: &str, new: impl Iterator<Item = &'a str>) -> String {
    let new: Vec<_> = (new.map(str::trim))
        .filter(|text| !text.is_empty())
        .map(|text| format!("`{text}`"))
        .collect();
    if new.is_empty() {
        message.to_owned()
    } else {
        format!("{message}: {}", new.join(", "))
    }
}

/// The changes of `file` that the remark `child` of a compiler message
/// suggests. Changes of other files and those with a blank for the user to
/// fill in are left out.
fn suggested_fixes(sources: Sources<'_>, child: &Value, message: &str, file: &Path) -> Vec<Fix> {
    let part = |span: &Value| {
        let text = span["suggested_replacement"].as_str()?;
        let certainty = span["suggestion_applicability"].as_str()?;
        let (place, start) = sources.place(span)?;
        let lines = entries(span, "text").filter_map(|line| line["text"].as_str());
        let is_whole = ["MachineApplicable", "MaybeIncorrect"].contains(&certainty);
        (is_whole && *place == *file).then(|| FixPart {
            start,
            end: TextPoint::new(number(span, "line_end"), number(span, "column_end")),
            lines: lines.map(str::to_owned).collect(),
            text: text.to_owned(),
        })
    };
    let Some(parts) = spans(child).map(part).collect::<Option<Vec<_>>>() else {
        return Vec::new();
    };
    // A remark can offer several ways. The parts of each are in order, so the
    // next way starts at the first part that does not follow the one before it.
    parts
        .chunk_by(|before, next| before.end <= next.start && before.start < next.start)
        .map(|parts| {
            let first_lines = parts
                .iter()
                .filter_map(|part| part.text.trim().lines().next());
            Fix {
                title: with_new_text(message, first_lines),
                parts: parts.to_vec(),
            }
        })
        .collect()
}

/// What rustc says about a code, without the parts of its examples that only
/// its own tests need: the hidden lines and the attributes after the language.
fn explanation(text: &str) -> String {
    let (mut in_code, mut in_rust) = (false, false);
    let mut lines = Vec::new();
    for line in text.lines() {
        if let Some(attributes) = line.strip_prefix("```") {
            in_code = !in_code;
            let language = attributes.split([',', ' ']).next();
            let others = ["text", "toml", "console", "sh", "none"];
            in_rust = in_code && !language.is_some_and(|name| others.contains(&name));
            lines.push(if in_rust { "```rust" } else { line });
        } else if !(in_rust && (line == "#" || line.starts_with("# "))) {
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn is_primary(span: &Value) -> bool {
    span.get("is_primary").and_then(Value::as_bool) == Some(true)
}

/// A one-based line or column of a span; 1 when it is missing.
fn number(span: &Value, key: &str) -> usize {
    span.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(1)
}

/// Reads a compiler or Clippy diagnostic from Cargo's JSON.
pub fn check_diagnostic(files: &Files, project: &Project, line: &OutputLine) -> Option<Diagnostic> {
    if line.stream != Stream::Stdout || line.truncated {
        return None;
    }
    let event: Value = serde_json::from_str(&line.text).ok()?;
    if event.get("reason")?.as_str()? != "compiler-message" {
        return None;
    }
    compiler_diagnostic(Sources::of(files, project), event.get("message")?)
}

/// Collects the dep-info paths for Cargo artifacts belonging to discovered packages.
pub fn collect_dependency_files(project: &Project, line: &OutputLine, files: &mut DependencyFiles) {
    if line.stream != Stream::Stdout || !line.text.contains("\"compiler-artifact\"") {
        return;
    }
    if line.truncated {
        files.mark_incomplete();
        return;
    }
    let Ok(artifact) = serde_json::from_str::<Value>(&line.text) else {
        files.mark_incomplete();
        return;
    };
    if artifact["reason"] != "compiler-artifact"
        || !artifact["manifest_path"].as_str().is_some_and(|manifest| {
            project
                .units
                .iter()
                .any(|unit| unit.manifest == Path::new(manifest))
        })
    {
        return;
    }
    let mut candidates = Vec::new();
    for filename in artifact["filenames"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let path = Path::new(filename);
        if !path.is_absolute() {
            continue;
        }
        candidates.push(path.with_extension("d"));
        // A library artifact has a lib prefix and the rustc dep-info beside it does not.
        if path.extension().is_some_and(|extension| {
            matches!(
                extension.to_str(),
                Some("rmeta" | "rlib" | "so" | "dylib" | "dll" | "a")
            )
        }) && let Some(stem) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.strip_prefix("lib"))
        {
            candidates.push(path.with_file_name(format!("{stem}.d")));
        }
    }
    files.insert(candidates);
}

/// The Cargo command used by an automatic check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckTool {
    /// `cargo check`.
    Check,
    /// `cargo clippy`, which also reports lints.
    Clippy,
}

impl CheckTool {
    /// The readable command name used in results.
    pub fn label(self) -> &'static str {
        match self {
            Self::Check => "cargo check",
            Self::Clippy => "cargo clippy",
        }
    }

    /// Plans a check of the workspace. It keeps what it builds in a folder of its own among
    /// the build output of the project. So the next check is quick, also after a restart,
    /// and an explicit build can run beside it.
    pub fn plan(
        self,
        project: &Project,
        toolchain: Option<&Toolchain>,
        configuration: Option<&BuildConfiguration>,
    ) -> Result<ProcessSpec, String> {
        let command = match self {
            Self::Check => "check",
            Self::Clippy => "clippy",
        };
        let settings = configuration.map(CargoSettings::of).transpose()?;
        let spec = checking(project, &[command, "--workspace"], settings, configuration)?;
        pinned(spec, toolchain)
    }
}

/// Groups of Clippy that are reported wherever a lint of them applies, whatever the project
/// or an attribute says. Lints that the project turned on itself are reported, too. None of
/// them fails the run.
const ALL_LINTS: [&str; 9] = [
    "--",
    "--cap-lints",
    "warn",
    "--force-warn",
    "clippy::all",
    "--force-warn",
    "clippy::pedantic",
    "--force-warn",
    "clippy::nursery",
];

/// Plans a look at the package `unit` with nearly all that Clippy can find. It shares its
/// folder with the checks of the workspace. Neither undoes what the other one built.
pub fn plan_lints(
    project: &Project,
    unit: &Unit,
    toolchain: Option<&Toolchain>,
    configuration: Option<&BuildConfiguration>,
) -> Result<ProcessSpec, String> {
    let mut settings = configuration.map(CargoSettings::of).transpose()?;
    if let Some(settings) = &mut settings {
        // Cargo refuses features that the selected package does not have.
        (settings.features).retain(|feature| match feature.split_once('/') {
            Some((package, _)) => package == unit.name,
            None => unit.features.contains(feature),
        });
    }
    let command = ["clippy", "--no-deps", "--package", &unit.id];
    let mut spec = checking(project, &command, settings, configuration)?;
    spec.args.extend(ALL_LINTS.map(str::to_owned));
    pinned(spec, toolchain)
}

/// Runs `command` on all targets with the `settings` of `configuration`, in the folder for
/// checks.
fn checking(
    project: &Project,
    command: &[&str],
    settings: Option<CargoSettings>,
    configuration: Option<&BuildConfiguration>,
) -> Result<ProcessSpec, String> {
    let details = project.workspace.as_ref();
    let details = details.ok_or("the folder with the build output is not known")?;
    let folder = details.build_folder.join(CHECK_FOLDER);
    let mut spec = ProcessSpec::new(CARGO, &project.root)
        .args(command.iter().copied())
        .args(["--all-targets", MESSAGE_FORMAT, COLOR]);
    if let Some(mut settings) = settings {
        settings.cargo_arguments.clear();
        spec.args.extend(settings.options());
    }
    if let Some(configuration) = configuration {
        spec.env.clone_from(&configuration.environment);
    }
    let target = folder
        .to_str()
        .ok_or("check build directory is not valid UTF-8")?;
    spec.args.extend([
        format!("--target-dir={target}"),
        format!("--config=build.build-dir={}", quoted(target)),
    ]);
    Ok(spec)
}

fn pinned(spec: ProcessSpec, toolchain: Option<&Toolchain>) -> Result<ProcessSpec, String> {
    match toolchain {
        Some(toolchain) => toolchain.pin(spec),
        None => Ok(without_install(spec)),
    }
}

/// Keeps a displayed line within the task line budget, including the cut marker.
fn displayed_line(mut line: TextLine, truncated: bool) -> TextLine {
    const CUT: &str = " …";
    if truncated || line.text.len() > MAX_LINE_BYTES {
        let end = line.text.floor_char_boundary(MAX_LINE_BYTES - CUT.len());
        line.crop(0..end);
        line.text.push_str(CUT);
    }
    line
}

/// The tone of a plain output line, from the conventions of Cargo and the
/// test harness. A line with colours of its own keeps them.
fn line_tone(line: &OutputLine) -> Tone {
    let text = line.text.trim_start();
    if !line.styles.is_empty() {
        Tone::Normal
    } else if text.starts_with("error")
        || text.ends_with("... FAILED")
        || text.starts_with("test result: FAILED")
    {
        Tone::Error
    } else if text.starts_with("warning") {
        Tone::Warning
    } else if text.starts_with("test result: ok") {
        Tone::Info
    } else if line.stream == Stream::Stderr {
        Tone::Muted
    } else {
        Tone::Normal
    }
}

/// The target selected by its provider identity, never its visible label.
fn find_target<'a>(project: &'a Project, unit: &str, id: &str) -> Result<&'a Target, String> {
    project
        .unit(unit)
        .ok_or_else(|| format!("the project has no package `{unit}`"))?
        .targets
        .iter()
        .find(|target| target.id == id)
        .ok_or_else(|| format!("package `{unit}` has no target `{id}`"))
}

/// Matches an artifact to its discovered target, including targets sharing a source file.
fn is_artifact_target(target: &Target, built: &Value) -> bool {
    built["name"] == target.name
        && built["src_path"]
            .as_str()
            .map(Path::new)
            .zip(target.source.as_deref())
            .is_some_and(|(reported, discovered)| reported == discovered)
        && metadata::target_kind(
            built["kind"]
                .get(0)
                .and_then(Value::as_str)
                .map(cargo_metadata::TargetKind::from)
                .as_ref(),
        ) == target.kind
}

/// Associates Cargo's test executable with its owning workspace target.
fn test_executable(project: &Project, artifact: &Value) -> Option<(PathBuf, Scope)> {
    if artifact["profile"]["test"] != true {
        return None;
    }
    let path = PathBuf::from(artifact["executable"].as_str()?);
    if !path.is_absolute() {
        return None;
    }
    let manifest = Path::new(artifact["manifest_path"].as_str()?);
    let unit = project
        .units
        .iter()
        .find(|unit| unit.manifest == manifest)?;
    let target = unit
        .targets
        .iter()
        .find(|target| is_artifact_target(target, &artifact["target"]))?;
    let scope = Scope::Target {
        unit: unit.id.clone(),
        target: target.id.clone(),
    };
    Some((path, scope))
}

const MAX_HARNESS_ARGUMENTS: usize = 128;

/// Checks program or test harness arguments: bounded and without NUL.
fn check_arguments(arguments: &[String]) -> Result<(), String> {
    if arguments.len() > MAX_HARNESS_ARGUMENTS
        || (arguments.iter()).any(|argument| argument.len() > 8192 || argument.contains('\0'))
    {
        return Err("too many or oversized program arguments".into());
    }
    Ok(())
}

/// Reads what Cargo and the programs that it runs print.
struct CargoOutputReader<'a> {
    files: &'a Files,
    project: &'a Project,
    tests: Tests<'a>,
}

impl CargoOutputReader<'_> {
    /// What a line means besides the tests.
    fn interpret(&mut self, line: &OutputLine) -> Vec<Interpretation> {
        if line.stream == Stream::Stdout
            && line.text.starts_with('{')
            && let Ok(message) = serde_json::from_str::<Value>(&line.text)
        {
            return match message.get("reason").and_then(Value::as_str) {
                Some("compiler-message") => message
                    .get("message")
                    .map(|inner| compiler_message(Sources::of(self.files, self.project), inner))
                    .unwrap_or_default(),
                // Build progress is reported by Cargo's status lines.
                Some("compiler-artifact" | "build-script-executed" | "build-finished") => {
                    if !line.truncated
                        && let Some((program, scope)) = test_executable(self.project, &message)
                    {
                        self.tests.built(program, scope);
                    }
                    Vec::new()
                }
                _ => {
                    let record =
                        displayed_line(TextLine::output(line, Tone::Normal), line.truncated);
                    vec![Interpretation::Line(record)]
                }
            };
        }
        let truncated = line.truncated || line.text.len() > MAX_LINE_BYTES;
        let shown = displayed_line(TextLine::output(line, line_tone(line)), truncated);
        vec![Interpretation::Line(shown)]
    }
}

impl OutputReader for CargoOutputReader<'_> {
    fn read(&mut self, line: &OutputLine) -> Vec<Interpretation> {
        if let Some(message) = coverage::install_hint(&line.text) {
            return vec![Interpretation::Line(TextLine::new(message, Tone::Error))];
        }
        let mut items = self.interpret(line);
        let shown: Vec<_> = (items.iter())
            .filter_map(|item| match item {
                Interpretation::Line(line) => Some(line),
                _ => None,
            })
            .collect();
        if !shown.is_empty() {
            let events = self.tests.read(line, &shown);
            items.extend(events.into_iter().map(Interpretation::Test));
        }
        items
    }

    fn finish(&mut self) -> Vec<Interpretation> {
        let events = self.tests.finish().into_iter();
        events.map(Interpretation::Test).collect()
    }
}

impl ProjectProvider for CargoProvider {
    fn actions(&self) -> &'static [retrowork_projects::ActionDefinition] {
        const ACTIONS: &[retrowork_projects::ActionDefinition] = &[
            retrowork_projects::STANDARD_ACTIONS[0],
            retrowork_projects::STANDARD_ACTIONS[1],
            retrowork_projects::STANDARD_ACTIONS[2],
            retrowork_projects::ActionDefinition {
                id: "cargo.debug",
                title: "Debug build",
            },
            retrowork_projects::ActionDefinition {
                id: "debug-test",
                title: "Debug test build",
            },
            retrowork_projects::ActionDefinition {
                id: CHECK,
                title: "Check",
            },
            retrowork_projects::ActionDefinition {
                id: CLIPPY,
                title: "Clippy",
            },
            retrowork_projects::ActionDefinition {
                id: CLEAN,
                title: "Clean",
            },
            retrowork_projects::ActionDefinition {
                id: DOC,
                title: "Build Documentation",
            },
            retrowork_projects::ActionDefinition {
                id: "cargo.coverage",
                title: "Test with Coverage",
            },
        ];
        ACTIONS
    }

    fn action_in_project_context(&self, action: &ActionId) -> bool {
        matches!(action.as_str(), CHECK | CLIPPY | CLEAN | DOC)
    }

    fn action_shortcut(&self, action: &ActionId) -> Option<&'static str> {
        match action.as_str() {
            CHECK => Some("ctrl-shift-f8"),
            CLIPPY => Some("ctrl-shift-f9"),
            CLEAN => Some("ctrl-shift-f11"),
            DOC => Some("ctrl-shift-f12"),
            _ => None,
        }
    }

    fn reads_sources(&self, action: &ActionId) -> bool {
        *action == ActionId::COVERAGE || matches!(action.as_str(), CHECK | CLIPPY | DOC)
    }

    fn id(&self) -> &'static str {
        "cargo"
    }

    fn name(&self) -> &'static str {
        "Cargo"
    }

    fn detect(&self, files: &Files, directory: &Path) -> bool {
        files.is_file(&directory.join("Cargo.toml"))
    }

    fn opens_without_configuration(&self) -> bool {
        true
    }

    fn affects_discovery(&self, path: &Path) -> bool {
        path.file_name().is_some_and(|name| name == "Cargo.toml")
    }

    fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
        ["Cargo.lock", ".cargo/config", ".cargo/config.toml"]
            .map(|name| project.root.join(name))
            .into_iter()
            .chain(project.root.ancestors().flat_map(|directory| {
                ["rust-toolchain", "rust-toolchain.toml"].map(|name| directory.join(name))
            }))
            .collect()
    }

    fn workspace_manifest(&self, root: &Path) -> Option<PathBuf> {
        Some(root.join("Cargo.toml"))
    }

    fn manifest_candidates(
        &self,
        files: &Files,
        root: &Path,
        open_paths: &[PathBuf],
        unsaved_paths: &BTreeSet<PathBuf>,
        cancellation: &Cancellation,
    ) -> Result<Option<BTreeSet<PathBuf>>, String> {
        workspace_manifests::candidates(files, root, open_paths, unsaved_paths, cancellation)
    }

    fn discovery(&self, directory: &Path) -> ProcessSpec {
        ProcessSpec::new(CARGO, directory).args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--color",
            "never",
        ])
    }

    fn prepare_discovery(&self, root: &Path, tools: &mut Tools<'_>) -> Result<ProcessSpec, String> {
        toolchain::check_cargo(root, tools, self.discovery(root))
    }

    fn describe_discovery_failure(
        &self,
        root: &Path,
        reason: String,
        tools: &mut Tools<'_>,
    ) -> String {
        let (toolchain, _) = toolchain::inspect(root, tools);
        let reason = reason.lines().map(str::trim).collect::<Vec<_>>().join(" ");
        let mut lines = vec![
            reason.clone(),
            format!("Rust toolchain: {}", toolchain.summary()),
        ];
        lines.extend(
            toolchain
                .problems()
                .into_iter()
                .map(|detail| detail.lines().map(str::trim).collect::<Vec<_>>().join(" "))
                .filter(|detail| detail != &reason),
        );
        lines.join("\n")
    }

    fn parse_discovery(
        &self,
        files: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String> {
        metadata::workspace(files, directory, metadata::read(output)?)
    }

    fn enrich_discovery(
        &self,
        project: &mut Project,
        mut invocation: ProcessSpec,
        tools: &mut Tools<'_>,
    ) {
        let files = tools.files();
        let library = toolchain::library_source(files, &invocation);
        let caches = cargo_home(|name| {
            invocation
                .env
                .get(name)
                .map(std::ffi::OsString::from)
                .or_else(|| {
                    if invocation.env_remove.iter().any(|removed| removed == name) {
                        None
                    } else {
                        std::env::var_os(name)
                    }
                })
        })
        .map(|home| cache_roots(files, &invocation.cwd.join(home)));
        if let Some(roots) = &caches
            && let Some(workspace) = &mut project.workspace
        {
            workspace.cache_roots.extend(roots.iter().cloned());
        }
        let result = if files.is_file(&project.root.join("Cargo.lock")) {
            let checkouts = caches.as_ref().map(|[_, checkouts]| checkouts.as_path());
            invocation.args.retain(|arg| arg != "--no-deps");
            (tools.query(&invocation.args(LOCKED_METADATA_ARGS)))
                .and_then(|output| metadata::read(&output))
                .and_then(|metadata| metadata::resolve(files, project, metadata, checkouts))
        } else {
            Err("Cargo.lock is missing. Create it with Cargo, then reload to see resolved dependencies.".into())
        };
        if let Some(workspace) = &mut project.workspace {
            if let Err(reason) = result {
                workspace.warning = Some(reason);
            }
            // Names lead there from every package.
            if let Some(library) = library {
                workspace.cache_roots.insert(library.clone());
                (workspace.source_roots).insert(library, "Rust standard library".into());
            }
        }
    }

    fn logical_roots(&self, project: &Project) -> Vec<retrowork_projects::config::LogicalRoot> {
        use retrowork_projects::config::{Group, LogicalRoot, conventional_roots};
        let mut roots = conventional_roots(project);
        roots.extend(["Cargo.toml", "Cargo.lock"].map(|path| LogicalRoot {
            group: Group::ProjectFiles,
            path: path.into(),
        }));
        roots
    }

    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        if !self
            .actions()
            .iter()
            .any(|definition| definition.id == action.as_str())
        {
            return Err(format!("unsupported Cargo action `{}`", action.as_str()));
        }
        if action.is_debug() && !matches!(scope, Scope::Target { .. }) {
            return Err("select one Cargo target to debug".into());
        }
        match scope {
            Scope::Project if *action == ActionId::RUN => {
                // Cargo runs a binary of the default members, or of any member
                // when it does not report default members.
                let defaults = (project.workspace.as_ref())
                    .map(|details| &details.default_members)
                    .filter(|members| !members.is_empty());
                let runnable = (project.units.iter())
                    .filter(|unit| defaults.is_none_or(|members| members.contains(&unit.id)))
                    .any(|unit| {
                        (unit.targets.iter()).any(|target| target.kind == TargetKind::Binary)
                    });
                if !runnable {
                    return Err(format!(
                        "project `{}` has no binary to run; select an example explicitly",
                        project.name
                    ));
                }
            }
            Scope::Project => {}
            Scope::Unit(unit) => {
                let package = project
                    .unit(unit)
                    .ok_or_else(|| format!("the project has no package `{unit}`"))?;
                if *action == ActionId::RUN
                    && !package
                        .targets
                        .iter()
                        .any(|target| target.kind == TargetKind::Binary)
                {
                    return Err(format!(
                        "package `{unit}` has no binary to run; select an example explicitly"
                    ));
                }
            }
            Scope::Units(units) => {
                if let Some(unit) = units.iter().find(|unit| project.unit(unit).is_none()) {
                    return Err(format!("the project has no package `{unit}`"));
                }
                if *action == ActionId::RUN {
                    return Err("select a single package to run".into());
                }
            }
            Scope::Target { unit, target } => {
                let target = find_target(project, unit, target)?;
                let (kind, name) = (&target.kind, &target.name);
                if matches!(kind, TargetKind::BuildScript | TargetKind::Other(_)) {
                    return Err(format!(
                        "{} {name} cannot be selected independently; select its package",
                        kind.label()
                    ));
                }
                if action.as_str() == DOC
                    && matches!(kind, TargetKind::Test | TargetKind::Benchmark)
                {
                    return Err(format!(
                        "Cargo cannot document {} {name}; select its package",
                        kind.label()
                    ));
                }
                if *action == ActionId::DEBUG_TEST
                    && !matches!(
                        kind,
                        TargetKind::Library
                            | TargetKind::Binary
                            | TargetKind::Example
                            | TargetKind::Test
                    )
                {
                    return Err("select a unit or integration test to debug".into());
                }
                if (*action == ActionId::RUN || *action == ActionId::DEBUG)
                    && (!matches!(kind, TargetKind::Binary | TargetKind::Example)
                        || project.workspace.as_ref().is_some_and(|details| {
                            details
                                .non_executable_examples
                                .contains(&(unit.clone(), target.id.clone()))
                        }))
                {
                    return Err(format!(
                        "{} {name} cannot be run; select a binary or an example",
                        kind.label()
                    ));
                }
            }
        }
        Ok(())
    }

    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        let Request {
            action,
            scope,
            arguments,
            build,
            working_directory,
            in_terminal,
            facts,
        } = *request;
        self.availability(project, action, scope)?;
        let coverage = *action == ActionId::COVERAGE;
        let testing = *action == ActionId::TEST || coverage;
        if !arguments.is_empty() && *action != ActionId::RUN && !testing {
            return Err(if *action == ActionId::BUILD {
                "Build does not accept program arguments"
            } else {
                "this action does not accept program arguments"
            }
            .into());
        }
        check_arguments(arguments)?;
        let settings = match build {
            Some(build) => CargoSettings::of(build)?,
            None => CargoSettings::default(),
        };
        if *action == ActionId::BUILD || action.as_str() == CHECK {
            settings.check_verification_scope()?;
        }
        if (*action == ActionId::TEST || *action == ActionId::DEBUG_TEST)
            && matches!(scope, Scope::Target { .. })
        {
            let checked = settings.check_verification_scope().and_then(|()| {
                match settings
                    .cargo_arguments
                    .iter()
                    .find(|argument| matches!(argument.as_str(), "--doc" | "--no-run"))
                {
                    Some(argument) => Err(format!(
                        "Cargo argument `{argument}` prevents running the selected test target"
                    )),
                    None => Ok(()),
                }
            });
            checked.map_err(|reason| {
                format!(
                    "build configuration `{}`: {reason}",
                    build.map_or("", |build| build.name.as_str())
                )
            })?;
        }
        let debug = action.is_debug();
        let debug_test = *action == ActionId::DEBUG_TEST;
        let subcommand = match action.as_str() {
            CHECK => "check",
            CLIPPY => "clippy",
            CLEAN => "clean",
            DOC => "doc",
            _ if coverage => "test",
            _ if debug_test => "test",
            _ if debug => "rustc",
            other => other,
        };
        let clean = action.as_str() == CLEAN;
        let mut args = if coverage {
            coverage::check_options(&settings.cargo_arguments)?;
            vec![
                "llvm-cov".into(),
                subcommand.into(),
                "--json".into(),
                "--skip-functions".into(),
            ]
        } else {
            vec![subcommand.to_owned()]
        };
        match scope {
            Scope::Project if coverage || action.as_str() == CHECK => {
                args.push("--workspace".into())
            }
            Scope::Project => {}
            Scope::Unit(_) | Scope::Units(_) => {
                for unit in scope.units() {
                    args.extend(["-p".to_owned(), unit.clone()]);
                }
            }
            Scope::Target { unit, target } => {
                args.extend(["-p".to_owned(), unit.clone()]);
                // Cargo clean accepts only package selectors.
                if !clean {
                    let target = find_target(project, unit, target)?;
                    if let Some(flag) = target_flag(&target.kind) {
                        args.extend([flag.to_owned(), target.name.clone()]);
                    } else if target.kind == TargetKind::Library {
                        args.push("--lib".to_owned());
                    }
                }
            }
        }
        if clean {
            args.extend(settings.clean_options()?);
        } else {
            if action.as_str() == DOC {
                if settings.cargo_arguments.iter().any(|arg| arg == "--open") {
                    return Err("remove --open from Cargo arguments; open the generated index from the Run menu".into());
                }
                if !settings
                    .cargo_arguments
                    .iter()
                    .any(|arg| arg == "--no-deps")
                {
                    args.push("--no-deps".into());
                }
            }
            args.extend(settings.options());
            let several = !matches!(scope, Scope::Target { .. });
            if *action == ActionId::TEST && several && !args.iter().any(|arg| arg == KEEP_TESTING) {
                args.push(KEEP_TESTING.into());
            }
            if !coverage && !in_terminal {
                args.push(MESSAGE_FORMAT.into());
            }
        }
        if in_terminal {
            // Only the program writes there. The build before told the warnings.
            args.extend(["--quiet", r#"--config=build.warnings="allow""#].map(Into::into));
        } else {
            args.push(COLOR.into());
        }
        if debug_test {
            let profile = settings.profile.as_deref().unwrap_or("test");
            args.extend([
                "--no-run".into(),
                format!("--config=profile.{profile}.debug=2"),
                format!("--config=profile.{profile}.strip=\"none\""),
            ]);
        }
        let cwd = match working_directory.filter(|_| !debug) {
            // Cargo starts test executables in their package's folder, so a
            // runner changes directory before starting each of them. It is
            // set for the exact target triple, which takes precedence over
            // the `cfg` runners a user may have instead of conflicting, and
            // the command names that triple, so a target chosen in Cargo's
            // own configuration cannot start the tests without the runner.
            Some(directory) if testing => {
                let triple = settings::target_triple(&settings, facts).map_err(|reason| {
                    let name = build.map_or("", |build| build.name.as_str());
                    format!(
                        "build configuration `{name}`: tests cannot start in {}: {reason}",
                        directory.display()
                    )
                })?;
                if settings.target.is_none() {
                    args.push(format!("--target={triple}"));
                }
                // Written without spaces, so the command line reads as typed.
                let runner = ["sh", "-c", CHANGE_FOLDER, &directory.to_string_lossy()];
                let runner: Vec<String> = runner.map(quoted).to_vec();
                args.push(format!(
                    "--config=target.{}.runner=[{}]",
                    quoted(&triple),
                    runner.join(",")
                ));
                project.root.clone()
            }
            // Cargo runs a program in its own working directory and finds the
            // workspace from there, so it is given the manifest.
            Some(directory) => {
                let manifest = project.root.join("Cargo.toml");
                args.push(format!("--manifest-path={}", manifest.display()));
                directory.to_owned()
            }
            None => project.root.clone(),
        };
        if *action == ActionId::DEBUG {
            args.extend(["--", "-Cdebuginfo=2", "-Cstrip=none"].map(str::to_owned));
        } else if !arguments.is_empty() {
            args.push("--".into());
            args.extend(arguments.iter().cloned());
        }
        let mut spec = ProcessSpec::new(CARGO, cwd).args(args);
        // Test results follow Cargo's suite lines only when both streams
        // keep their order.
        spec.merge_output = *action == ActionId::TEST;
        if coverage {
            spec.env.insert("CARGO_LLVM_COV_SETUP".into(), "no".into());
        }
        match Toolchain::from_facts(facts) {
            _ if in_terminal => Ok(spec),
            Some(toolchain) => toolchain.pin(spec),
            None => Ok(without_install(spec)),
        }
    }

    fn plan_source_test(
        &self,
        project: &Project,
        request: &Request<'_>,
        features: &[String],
    ) -> Result<ProcessSpec, String> {
        if features.is_empty() {
            return self.plan(project, request);
        }
        let mut build = request
            .build
            .cloned()
            .unwrap_or_else(|| BuildConfiguration {
                name: "Default".into(),
                environment: Default::default(),
                settings: Default::default(),
            });
        let mut enabled = CargoSettings::of(&build)?.features;
        for feature in features {
            if !enabled.contains(feature) {
                enabled.push(feature.clone());
            }
        }
        build
            .settings
            .insert("features".into(), serde_json::json!(enabled));
        self.plan(
            project,
            &Request {
                build: Some(&build),
                ..*request
            },
        )
    }

    fn prepare_coverage(
        &self,
        files: &Files,
        project: &Project,
        build: Option<&BuildConfiguration>,
        spec: &mut ProcessSpec,
    ) -> Result<retrowork_projects::CoverageRead, String> {
        coverage::prepare(files, project, build, spec)
    }

    fn covering_tests(
        &self,
        place: &Place,
        asked: &retrowork_projects::FindCoveringTests,
        stop: &Cancellation,
        tell: &(dyn Fn(retrowork_projects::CoveringNews) + Sync),
    ) -> Result<(), String> {
        covering::Covering::new(place, asked)?.run(stop, tell)
    }

    fn output_reader<'a>(
        &'a self,
        files: &'a Files,
        project: &'a Project,
    ) -> Box<dyn OutputReader + 'a> {
        Box::new(CargoOutputReader {
            files,
            project,
            tests: Tests::new(project),
        })
    }

    fn collect_dependency_files(
        &self,
        project: &Project,
        line: &OutputLine,
        files: &mut DependencyFiles,
    ) {
        collect_dependency_files(project, line, files);
    }

    fn tests_print_records(&self) -> bool {
        true
    }

    fn split_test_name<'a>(&self, name: &'a str) -> (&'a str, &'a str) {
        test_output::split_name(name)
    }

    fn debug_test(&self, scope: Option<&Scope>, test: &str) -> Result<DebugTest, String> {
        let scope = scope.ok_or(
            "this result has no Cargo test executable; open a unit or integration test in the editor",
        )?;
        if test.is_empty() || test.starts_with('-') || test.len() > 8192 || test.contains('\0') {
            return Err("the selected test has an invalid harness name".into());
        }
        Ok(DebugTest {
            scope: scope.clone(),
            arguments: vec![
                test.to_owned(),
                "--exact".into(),
                "--include-ignored".into(),
            ],
        })
    }

    fn debug_artifact(
        &self,
        action: &ActionId,
        project: &Project,
        scope: &Scope,
        line: &OutputLine,
    ) -> Option<PathBuf> {
        if line.stream != Stream::Stdout || line.truncated || !line.text.starts_with('{') {
            return None;
        }
        let Scope::Target { unit, target } = scope else {
            return None;
        };
        let target = find_target(project, unit, target).ok()?;
        let message: Value = serde_json::from_str(&line.text).ok()?;
        if message["reason"] != "compiler-artifact"
            || (*action == ActionId::DEBUG_TEST && message["profile"]["test"] != true)
            || !is_artifact_target(target, &message["target"])
            || Path::new(message["manifest_path"].as_str()?) != project.unit(unit)?.manifest
        {
            return None;
        }
        let path = PathBuf::from(message["executable"].as_str()?);
        path.is_absolute().then_some(path)
    }

    fn produces_documentation(&self, action: &ActionId) -> bool {
        action.as_str() == DOC
    }

    fn documentation_index(
        &self,
        project: &Project,
        scope: &Scope,
        line: &OutputLine,
    ) -> Option<PathBuf> {
        if line.stream != Stream::Stdout || line.truncated || !line.text.starts_with('{') {
            return None;
        }
        let message: Value = serde_json::from_str(&line.text).ok()?;
        if message["reason"] != "compiler-artifact" {
            return None;
        }
        let manifest = Path::new(message["manifest_path"].as_str()?);
        let belongs = match scope {
            Scope::Project => project.units.iter().any(|unit| unit.manifest == manifest),
            Scope::Unit(_) | Scope::Units(_) => (scope.units().iter())
                .filter_map(|unit| project.unit(unit))
                .any(|unit| unit.manifest == manifest),
            Scope::Target { unit, target } => {
                let target = find_target(project, unit, target).ok()?;
                project.unit(unit)?.manifest == manifest
                    && is_artifact_target(target, &message["target"])
            }
        };
        if !belongs {
            return None;
        }
        message["filenames"].as_array()?.iter().find_map(|file| {
            let path = Path::new(file.as_str()?);
            (path.is_absolute() && path.ends_with("index.html")).then(|| path.to_owned())
        })
    }

    fn plan_test_module(&self, spec: &ProcessSpec) -> Result<ProcessSpec, String> {
        let (cargo, _) = harness_arguments(&spec.args);
        let mut listing = spec.clone();
        listing.args.truncate(cargo.len());
        // A coverage run has no report before it has run tests.
        coverage::leave_out_report(&mut listing.args);
        listing.args.extend(["--".to_owned(), "--list".to_owned()]);
        listing.merge_output = false;
        Ok(listing)
    }

    fn listed_test<'a>(&self, line: &'a OutputLine) -> Option<&'a str> {
        (line.text.strip_suffix(": test")).filter(|_| line.stream == Stream::Stdout)
    }

    fn is_test_in_module(&self, module: &str, test: &str) -> bool {
        let mut parts = test.split("::");
        let mut module = module
            .split("::")
            .map(|part| part.strip_prefix("r#").unwrap_or(part));
        module.all(|part| parts.next() == Some(part)) && parts.next().is_some()
    }

    fn plan_exact_test_batches(
        &self,
        spec: &ProcessSpec,
        tests: &[String],
    ) -> Result<std::collections::VecDeque<Vec<String>>, String> {
        exact_test_batches(spec, tests)
    }

    fn select_tests(
        &self,
        arguments: &[String],
        _scope: &Scope,
        tests: &[String],
    ) -> Result<Vec<String>, String> {
        // The harness runs a test matching any filter, so the run's own
        // filters are replaced, not extended.
        let mut arguments = without_filters(arguments.to_vec());
        // The harness cannot match documentation tests by exact name, so a
        // selection with one of them matches names by substring.
        let exact = !tests.iter().any(|name| test_output::is_doc_test(name))
            && !arguments.iter().any(|argument| argument == "--exact");
        arguments.extend(tests.iter().cloned());
        if exact {
            arguments.push("--exact".into());
        }
        check_arguments(&arguments)?;
        Ok(arguments)
    }

    fn source_test_arguments(
        &self,
        configured: &[String],
        scope: &Scope,
        runnable: &[String],
    ) -> Result<Vec<String>, String> {
        let (name, flags) = runnable.split_first().ok_or("missing source test name")?;
        let options = without_filters(configured.to_vec());
        let mut remaining = options.as_slice();
        while let Some((option, rest)) = remaining.split_first() {
            let (flag, value) = option.split_once('=').unwrap_or((option, ""));
            match flag {
                "--exact" | "--include-ignored" | "--show-output" | "--nocapture"
                | "--no-capture" | "--shuffle"
                    if value.is_empty() =>
                {
                    remaining = rest
                }
                "--test-threads" | "--shuffle-seed" | "--color" if !value.is_empty() => {
                    remaining = rest
                }
                "--test-threads" | "--shuffle-seed" | "--color" if !rest.is_empty() => {
                    remaining = &rest[1..]
                }
                _ => {
                    return Err(format!(
                        "harness argument `{option}` cannot be used for a source test"
                    ));
                }
            }
        }
        let mut arguments = options;
        for flag in flags {
            if !arguments.contains(flag) {
                arguments.push(flag.clone());
            }
        }
        self.select_tests(&arguments, scope, std::slice::from_ref(name))
    }

    fn default_build_configurations(&self, _project: &Project) -> Vec<BuildConfiguration> {
        settings::defaults()
    }

    fn configuration_facts(
        &self,
        project: &Project,
        tools: &mut Tools<'_>,
    ) -> Result<Value, String> {
        let profiles = settings::read_profiles(tools.files(), &project.root)?;
        settings::facts(&project.root, profiles, tools)
    }

    fn refresh_configuration_facts(
        &self,
        project: &Project,
        previous: &Value,
        tools: &mut Tools<'_>,
    ) -> Result<Value, String> {
        settings::facts(&project.root, settings::previous_profiles(previous), tools)
    }

    fn configuration_inputs(&self, facts: &Value) -> Vec<PathBuf> {
        Toolchain::from_facts(facts).map_or_else(Vec::new, |toolchain| toolchain.inputs())
    }

    fn terminal_environment(
        &self,
        root: &Path,
        facts: &Value,
    ) -> Result<std::collections::BTreeMap<&'static str, Option<std::ffi::OsString>>, String> {
        Toolchain::from_facts(facts)
            .ok_or_else(|| {
                "Cargo toolchain information is unavailable. Reload the project.".to_owned()
            })?
            .terminal_environment(root, std::env::var_os("PATH").as_deref())
    }

    fn typed(&self, spec: &ProcessSpec) -> ProcessSpec {
        toolchain::typed(spec)
    }

    fn project_details(&self, facts: &Value) -> Vec<String> {
        Toolchain::from_facts(facts).map_or_else(Vec::new, |toolchain| {
            std::iter::once(format!("Rust toolchain: {}", toolchain.summary()))
                .chain(toolchain.problems())
                .collect()
        })
    }

    fn build_settings(&self, project: &Project, facts: &Value) -> Vec<SettingField> {
        settings::fields(project, facts)
    }

    fn check_build_configuration(
        &self,
        project: &Project,
        facts: &Value,
        configuration: &BuildConfiguration,
    ) -> Result<(), String> {
        settings::check(project, facts, configuration)
    }
}

/// Separates Cargo arguments from the executable arguments after `--`.
fn harness_arguments(arguments: &[String]) -> (&[String], &[String]) {
    match arguments.iter().position(|argument| argument == "--") {
        Some(split) => (&arguments[..split], &arguments[split + 1..]),
        None => (arguments, &[]),
    }
}

/// Partitions exact names so each invocation stays within the argument limits. A coverage
/// report is about one invocation, so that takes as many names as a command line may have.
fn exact_test_batches(
    spec: &ProcessSpec,
    tests: &[String],
) -> Result<std::collections::VecDeque<Vec<String>>, String> {
    const MAX_NAME_BYTES_PER_BATCH: usize = 64 * 1024;
    const MAX_NAME_BYTES_OF_COVERAGE: usize = 512 * 1024;
    if (tests.iter()).any(|name| name.is_empty() || name.starts_with('-'))
        || tests
            .chunks(MAX_HARNESS_ARGUMENTS)
            .any(|names| check_arguments(names).is_err())
    {
        return Err("invalid exact test name".into());
    }
    let (cargo, options) = harness_arguments(&spec.args);
    let add_exact = !options.iter().any(|option| option == "--exact");
    check_arguments(options)?;
    let (names_per_batch, bytes_per_batch) = if coverage::has_report(cargo) {
        (usize::MAX, MAX_NAME_BYTES_OF_COVERAGE)
    } else {
        let names = MAX_HARNESS_ARGUMENTS
            .checked_sub(options.len() + usize::from(add_exact))
            .filter(|count| *count > 0)
            .ok_or("too many test harness options for exact selection")?;
        (names, MAX_NAME_BYTES_PER_BATCH)
    };
    let mut batches = std::collections::VecDeque::new();
    let mut remaining = tests;
    while !remaining.is_empty() {
        let mut bytes = 0;
        let count = remaining
            .iter()
            .take(names_per_batch)
            .take_while(|name| {
                bytes += name.len() + 1;
                bytes <= bytes_per_batch
            })
            .count();
        if count == 0 {
            return Err("an exact test name exceeds the batch size".into());
        }
        let (names, rest) = remaining.split_at(count);
        let mut arguments = options.to_vec();
        arguments.extend_from_slice(names);
        if add_exact {
            arguments.push("--exact".into());
        }
        let mut args = cargo.to_vec();
        args.push("--".into());
        args.extend(arguments);
        batches.push_back(args);
        remaining = rest;
    }
    Ok(batches)
}

/// Test harness options whose value is the next argument.
const VALUE_OPTIONS: [&str; 7] = [
    "--skip",
    "--test-threads",
    "--color",
    "--format",
    "--logfile",
    "--shuffle-seed",
    "-Z",
];

/// `arguments` of the test harness without its test-name filters, keeping
/// every option and its value, written as `--option value` or
/// `--option=value`.
fn without_filters(arguments: Vec<String>) -> Vec<String> {
    let mut value_follows = false;
    (arguments.into_iter())
        .filter(|argument| {
            let keep = value_follows || argument.starts_with('-');
            value_follows = !value_follows && VALUE_OPTIONS.contains(&argument.as_str());
            keep
        })
        .collect()
}

fn cargo_home(environment: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    environment("CARGO_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| environment("HOME").map(|home| PathBuf::from(home).join(".cargo")))
}

fn cache_roots(files: &Files, home: &Path) -> [PathBuf; 2] {
    ["registry/src", "git/checkouts"].map(|name| identity(files, &home.join(name)))
}

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    works::add_to(works);
}

#[cfg(test)]
mod tests {
    use retrowork_platform::here;
    use retrowork_projects::{TestCounts, TestEvent, TestOutcome};
    use serde_json::json;

    use super::*;

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn chosen_tests_are_selected_by_exact_name_except_documentation_tests() {
        let select = |arguments: &[&str], tests: &[&str]| {
            CargoProvider.select_tests(&words(arguments), &Scope::Project, &words(tests))
        };
        assert_eq!(
            select(&["--nocapture"], &["a", "b"]),
            Ok(words(&["--nocapture", "a", "b", "--exact"]))
        );
        assert_eq!(select(&["--exact"], &["a"]), Ok(words(&["--exact", "a"])));
        assert_eq!(
            select(&[], &["a", "src/lib.rs - f (line 3)"]),
            Ok(words(&["a", "src/lib.rs - f (line 3)"]))
        );
        let many: Vec<String> = (0..200).map(|n| n.to_string()).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(select(&[], &many).is_err());
    }

    #[test]
    fn a_strict_look_is_at_one_package_and_changes_nothing_of_the_checks() {
        let mut project = project();
        let build =
            configuration(json!({ "features": ["fast", "app/fast", "other/slow", "slow"] }));
        assert!(plan_lints(&project, &project.units[0], None, Some(&build)).is_err());
        project.workspace = Some(retrowork_projects::model::WorkspaceDetails {
            build_folder: "/work/target".into(),
            ..Default::default()
        });
        let spec = plan_lints(&project, &project.units[0], None, Some(&build)).unwrap();
        assert_eq!(spec.args[..4], ["clippy", "--no-deps", "--package", "app"]);
        assert!(spec.args.contains(&"--features=fast,app/fast".to_owned()));
        assert!(spec.args.ends_with(&words(&ALL_LINTS)));
        let folder = "--target-dir=/work/target/retrowork-check".to_owned();
        assert!(spec.args.contains(&folder));
        let check = CheckTool::Clippy
            .plan(&project, None, Some(&build))
            .unwrap();
        assert_eq!(check.args[..2], ["clippy", "--workspace"]);
        assert!(check.args.contains(&folder) && !check.args.contains(&"--".to_owned()));
    }

    #[test]
    fn a_module_has_the_tests_below_its_whole_name() {
        let has = |module, test| CargoProvider.is_test_in_module(module, test);
        assert!(has("a::r#match", "a::match::works"));
        assert!(has("a", "a::b::works"));
        assert!(!has("a", "a"));
        assert!(!has("a", "ab::works"));
        assert!(!has("a::b", "a::works"));
    }

    #[test]
    fn coverage_lists_a_module_without_a_report_and_measures_it_in_one_run() {
        let lib = target(TargetKind::Library, "app");
        let build = configuration(json!({ "features": ["fast"] }));
        let request = Request {
            action: &ActionId::COVERAGE,
            scope: &lib,
            arguments: &words(&["--include-ignored"]),
            build: Some(&build),
            working_directory: None,
            facts: &Value::Null,
            in_terminal: false,
        };
        let needed = words(&["slow"]);
        let spec = (CargoProvider.plan_source_test(&project(), &request, &needed)).unwrap();
        assert!(spec.args.contains(&"--features=fast,slow".to_owned()));
        let listing = CargoProvider.plan_test_module(&spec).unwrap();
        assert_eq!(
            listing.args[..3],
            words(&["llvm-cov", "test", "--no-report"])
        );
        assert_eq!(
            listing.args[listing.args.len() - 2..],
            words(&["--", "--list"])
        );
        assert!(!listing.args.contains(&"--skip-functions".to_owned()));

        // Several runs would each have a report of their own.
        let names: Vec<String> = (0..1_000).map(|n| format!("tests::case_{n}")).collect();
        let runs = CargoProvider
            .plan_exact_test_batches(&spec, &names)
            .unwrap();
        assert_eq!(runs.len(), 1);
        let (_, harness) = harness_arguments(&runs[0]);
        assert_eq!(harness.len(), 1_002);
        let test = plan(&ActionId::TEST, &lib, &[], None).unwrap();
        let runs = CargoProvider
            .plan_exact_test_batches(&test, &names)
            .unwrap();
        assert_eq!(runs.len(), 8);
        for name in ["", "-x", "a\0"] {
            assert!((CargoProvider.plan_exact_test_batches(&test, &words(&[name]))).is_err());
        }
    }

    #[test]
    fn a_rerun_replaces_the_run_filters_and_keeps_harness_options() {
        let arguments = words(&[
            "a",
            "b",
            "--exact",
            "--skip",
            "x",
            "--test-threads",
            "2",
            "--color=never",
            "-Z",
            "unstable-options",
            "--format",
            "pretty",
        ]);
        let rerun = CargoProvider
            .select_tests(&arguments, &Scope::Project, &words(&["a"]))
            .unwrap();
        assert_eq!(
            rerun,
            words(&[
                "--exact",
                "--skip",
                "x",
                "--test-threads",
                "2",
                "--color=never",
                "-Z",
                "unstable-options",
                "--format",
                "pretty",
                "a"
            ])
        );
    }

    fn project() -> Project {
        Project {
            workspace: None,
            provider: "cargo".into(),
            name: "workspace".into(),
            root: PathBuf::from("/work"),
            units: vec![retrowork_projects::Unit {
                id: "app".into(),
                name: "app".into(),
                version: Some("0.1.0".into()),
                manifest: PathBuf::from("/work/app/Cargo.toml"),
                targets: [
                    (TargetKind::Binary, "tool"),
                    (TargetKind::Example, "demo"),
                    (TargetKind::Test, "it"),
                    (TargetKind::Library, "app"),
                    (TargetKind::Benchmark, "speed"),
                    (TargetKind::BuildScript, "build"),
                    (TargetKind::Other("future".into()), "unknown"),
                ]
                .into_iter()
                .map(|(kind, name)| Target {
                    id: format!("{}:{name}", kind.label()),
                    kind,
                    name: name.into(),
                    source: Some(PathBuf::from("/work/app/src/lib.rs")),
                })
                .collect(),
                features: vec!["fast".into()],
            }],
        }
    }

    fn captured(stdout: &str, outcome: TaskOutcome, stderr: &str) -> Captured {
        Captured {
            stdout: stdout.into(),
            stderr: stderr.into(),
            outcome,
        }
    }

    fn plan(
        action: &ActionId,
        scope: &Scope,
        arguments: &[String],
        build: Option<&BuildConfiguration>,
    ) -> Result<ProcessSpec, String> {
        let request = Request {
            action,
            scope,
            arguments,
            build,
            working_directory: None,
            facts: &Value::Null,
            in_terminal: false,
        };
        CargoProvider.plan(&project(), &request)
    }

    fn args(action: ActionId, scope: Scope) -> Result<Vec<String>, String> {
        plan(&action, &scope, &[], None).map(|spec| spec.args)
    }

    fn configuration(settings: Value) -> BuildConfiguration {
        BuildConfiguration {
            name: "Custom".into(),
            environment: Default::default(),
            settings: settings.as_object().unwrap().clone(),
        }
    }

    fn target(kind: TargetKind, name: &str) -> Scope {
        Scope::Target {
            unit: "app".into(),
            target: format!("{}:{name}", kind.label()),
        }
    }

    const TAIL: [&str; 2] = [MESSAGE_FORMAT, COLOR];

    fn expect(parts: &[&str]) -> Vec<String> {
        parts
            .iter()
            .chain(TAIL.iter())
            .map(|part| (*part).to_owned())
            .collect()
    }

    #[test]
    fn coverage_rejects_a_manifest_override_in_the_build_configuration() {
        let build = configuration(json!({
            "cargo-arguments": ["-m", "../other/Cargo.toml"],
        }));
        let error = plan(&ActionId::COVERAGE, &Scope::Project, &[], Some(&build)).unwrap_err();
        assert_eq!(
            error,
            "Remove -m from extra Cargo arguments for Test with Coverage"
        );
    }

    #[test]
    fn build_settings_and_arguments_shape_the_command() {
        let release = configuration(json!({
            "profile": "release",
            "features": ["app/fast"],
            "no-default-features": true,
            "target": "x86_64-unknown-linux-gnu",
            "cargo-arguments": ["--locked"],
        }));
        let spec = plan(
            &ActionId::RUN,
            &Scope::Project,
            &words(&["--flag", "two words"]),
            Some(&release),
        )
        .unwrap();
        assert_eq!(
            spec.args,
            words(&[
                "run",
                "--release",
                "--features=app/fast",
                "--no-default-features",
                "--target=x86_64-unknown-linux-gnu",
                "--locked",
                "--message-format=json-diagnostic-rendered-ansi",
                "--color=always",
                "--",
                "--flag",
                "two words"
            ])
        );
        let custom = configuration(json!({"profile": "profiling", "all-features": true}));
        let spec = plan(&ActionId::BUILD, &Scope::Project, &[], Some(&custom)).unwrap();
        assert_eq!(
            spec.args,
            expect(&["build", "--profile=profiling", "--all-features"])
        );
        // An explicit dev profile is kept: Cargo would otherwise test with
        // its test profile.
        let debug = configuration(json!({"profile": "dev"}));
        let spec = plan(&ActionId::TEST, &Scope::Project, &[], Some(&debug)).unwrap();
        assert_eq!(spec.args, expect(&["test", "--profile=dev", KEEP_TESTING]));
        let unset = configuration(json!({}));
        let spec = plan(&ActionId::TEST, &Scope::Project, &[], Some(&unset)).unwrap();
        assert_eq!(spec.args, expect(&["test", KEEP_TESTING]));
        // A program that runs elsewhere names the workspace manifest.
        let host = json!({ "host": "x86_64-unknown-linux-gnu" });
        let elsewhere = Request {
            action: &ActionId::RUN,
            scope: &Scope::Project,
            arguments: &[],
            build: None,
            working_directory: Some(Path::new("/data")),
            facts: &host,
            in_terminal: false,
        };
        let spec = CargoProvider.plan(&project(), &elsewhere).unwrap();
        assert_eq!(spec.cwd, Path::new("/data"));
        // Run names no target of its own.
        assert!(!spec.args.iter().any(|arg| arg.starts_with("--target")));
        let typed = Request {
            in_terminal: true,
            ..elsewhere
        };
        let typed = CargoProvider.plan(&project(), &typed).unwrap();
        assert_eq!(typed.program, "cargo");
        assert_eq!(
            typed.args,
            words(&[
                "run",
                "--quiet",
                r#"--config=build.warnings="allow""#,
                "--manifest-path=/work/Cargo.toml"
            ])
        );
        // Tests run from Cargo in the workspace, and a runner for the exact
        // target triple starts each test executable in the directory. The
        // command names the host triple, so Cargo cannot pick another.
        let in_data = r#"["sh","-c",'cd "$0" && exec "$@"',"/data"]"#;
        let test = Request {
            action: &ActionId::TEST,
            ..elsewhere
        };
        let tested = CargoProvider.plan(&project(), &test).unwrap();
        assert_eq!(tested.cwd, Path::new("/work"));
        assert_eq!(
            tested.args,
            expect(&["test", KEEP_TESTING])
                .into_iter()
                .chain([
                    "--target=x86_64-unknown-linux-gnu".to_owned(),
                    format!("--config=target.\"x86_64-unknown-linux-gnu\".runner={in_data}")
                ])
                .collect::<Vec<_>>()
        );
        // Without a directory, Test and Build name no target.
        for action in [&ActionId::TEST, &ActionId::BUILD] {
            let plain = Request {
                action,
                working_directory: None,
                ..test
            };
            let planned = CargoProvider.plan(&project(), &plain).unwrap();
            assert!(
                !planned.args.iter().any(|arg| arg.starts_with("--target")),
                "{:?}",
                planned.args
            );
        }
        // A configuration's own triple names the runner's target.
        let wasm = configuration(json!({ "target": "wasm32-wasip1" }));
        let tested = CargoProvider
            .plan(
                &project(),
                &Request {
                    build: Some(&wasm),
                    ..test
                },
            )
            .unwrap();
        assert!((tested.args).contains(&format!(
            "--config=target.\"wasm32-wasip1\".runner={in_data}"
        )));
        let targets: Vec<&String> = (tested.args.iter())
            .filter(|arg| arg.starts_with("--target"))
            .collect();
        assert_eq!(targets, ["--target=wasm32-wasip1"]);
        // Without a known host triple the tests do not start.
        let unknown = json!({ "host_error": "rustc -vV failed: gone" });
        let debug = configuration(json!({ "profile": "dev" }));
        assert_eq!(
            CargoProvider
                .plan(
                    &project(),
                    &Request {
                        build: Some(&debug),
                        facts: &unknown,
                        ..test
                    }
                )
                .unwrap_err(),
            "build configuration `Custom`: tests cannot start in /data: the host target triple is unknown: rustc -vV failed: gone"
        );
        assert!(
            spec.args
                .contains(&"--manifest-path=/work/Cargo.toml".to_owned())
        );
        assert!(
            plan(&ActionId::BUILD, &Scope::Project, &words(&["arg"]), None)
                .unwrap_err()
                .contains("does not accept program arguments")
        );
        assert!(
            plan(&ActionId::RUN, &Scope::Project, &words(&["a\0b"]), None)
                .unwrap_err()
                .contains("oversized")
        );
        let unreadable = configuration(json!({"unknown": true}));
        assert!(
            plan(&ActionId::BUILD, &Scope::Project, &[], Some(&unreadable))
                .unwrap_err()
                .contains("invalid Cargo setting")
        );
        assert!(
            CargoProvider
                .availability(
                    &project(),
                    &ActionId::new("cargo.unknown").unwrap(),
                    &Scope::Project
                )
                .is_err()
        );
    }

    #[test]
    fn build_settings_are_checked_against_the_project() {
        let facts = json!({
            "profiles": ["profiling"],
            "targets": ["x86_64-unknown-linux-gnu"],
        });
        let check = |settings: Value| {
            CargoProvider.check_build_configuration(&project(), &facts, &configuration(settings))
        };
        assert_eq!(check(json!({"profile": "dev"})), Ok(()));
        assert_eq!(
            check(json!({
                "profile": "profiling",
                "features": ["app/fast", "fast"],
                "target": "x86_64-unknown-linux-gnu",
                "cargo-arguments": ["--locked", "-j", "2", "-j2", "--target-dir=out", "-v"],
            })),
            Ok(())
        );
        // `default` is valid only for a package that declares it.
        for feature in ["default", "app/default"] {
            assert_eq!(
                check(json!({"features": [feature]})).unwrap_err(),
                format!("unknown feature `{feature}`; no package declares it")
            );
        }
        let mut with_default = project();
        with_default.units[0].features.insert(0, "default".into());
        for feature in ["default", "app/default"] {
            assert_eq!(
                CargoProvider.check_build_configuration(
                    &with_default,
                    &facts,
                    &configuration(json!({"features": [feature]}))
                ),
                Ok(())
            );
        }
        let fields = CargoProvider.build_settings(&with_default, &facts);
        assert_eq!(
            fields[1].kind,
            retrowork_projects::SettingKind::AnyOf(words(&["app/fast"]))
        );
        // Extra arguments cannot set what the settings and the planner own.
        for (argument, option) in [
            ("--profile=missing", "--profile"),
            ("--profile", "--profile"),
            ("--release", "--release"),
            ("-r", "--release"),
            ("-qr", "--release"),
            ("--features=app/fast", "--features"),
            ("-F", "--features"),
            ("-Fapp/fast", "--features"),
            ("--all-features", "--all-features"),
            ("--no-default-features", "--no-default-features"),
            ("--target=wasm32-unknown-unknown", "--target"),
            ("--manifest-path=x/Cargo.toml", "--manifest-path"),
            ("--message-format=short", "--message-format"),
            ("--color=always", "--color"),
            ("--", "--"),
        ] {
            let error =
                check(json!({"cargo-arguments": ["--offline", argument, "x"]})).unwrap_err();
            assert!(
                error.starts_with(&format!(
                    "Cargo argument `{argument}` sets `{option}`; use "
                )),
                "{argument}: {error}"
            );
        }
        assert!(check(json!({"cargo-arguments": ["a\0b"]})).is_err());
        assert_eq!(
            check(json!({"profile": "fastest"})).unwrap_err(),
            "unknown profile `fastest`; the workspace has bench, dev, profiling, release, test"
        );
        for feature in ["app/slow", "slow", "other/fast"] {
            assert_eq!(
                check(json!({"features": [feature]})).unwrap_err(),
                format!("unknown feature `{feature}`; no package declares it")
            );
        }
        assert_eq!(
            check(json!({"target": "mips-unknown-nowhere"})).unwrap_err(),
            "unknown target triple `mips-unknown-nowhere`"
        );
        assert!(check(json!({"cargo-arguments": ["--"]})).is_err());
        assert!(check(json!({"profile": 3})).is_err());
        let unknown_targets =
            json!({"targets_error": "rustc --print target-list failed: no rustc"});
        assert_eq!(
            CargoProvider
                .check_build_configuration(
                    &project(),
                    &unknown_targets,
                    &configuration(json!({"target": "x86_64-unknown-linux-gnu"}))
                )
                .unwrap_err(),
            "cannot check target triple `x86_64-unknown-linux-gnu`: rustc --print target-list failed: no rustc"
        );
    }

    #[test]
    fn every_project_starts_with_debug_and_release() {
        let defaults = CargoProvider.default_build_configurations(&project());
        let names: Vec<&str> = defaults.iter().map(|build| build.name.as_str()).collect();
        assert_eq!(names, ["Debug", "Release"]);
        assert_eq!(defaults[0].settings["profile"], "dev");
        assert_eq!(defaults[1].settings["profile"], "release");
        let fields = CargoProvider.build_settings(&project(), &json!({"profiles": ["profiling"]}));
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "profile",
                "features",
                "all-features",
                "no-default-features",
                "target",
                "cargo-arguments"
            ]
        );
        assert_eq!(
            fields[0].kind,
            retrowork_projects::SettingKind::OneOf(words(&[
                "bench",
                "dev",
                "profiling",
                "release",
                "test"
            ]))
        );
        assert_eq!(
            fields[1].kind,
            retrowork_projects::SettingKind::AnyOf(words(&["app/fast"]))
        );
    }

    #[test]
    fn custom_profiles_are_read_from_the_manifest() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("Cargo.toml"),
            "[workspace]\n[profile.profiling]\ninherits = \"release\"\n",
        )
        .unwrap();
        assert_eq!(
            settings::read_profiles(here().files(), directory.path()).unwrap(),
            ["profiling"]
        );
        std::fs::write(directory.path().join("Cargo.toml"), "[broken").unwrap();
        assert!(
            settings::read_profiles(here().files(), directory.path())
                .unwrap_err()
                .contains("cannot read Cargo.toml")
        );
        std::fs::remove_file(directory.path().join("Cargo.toml")).unwrap();
        assert!(
            settings::read_profiles(here().files(), directory.path())
                .unwrap_err()
                .contains("cannot read")
        );
    }

    // Real metadata includes target and workspace fields omitted by these compact fixtures.
    fn complete_metadata(mut metadata: Value) -> Value {
        metadata["version"] = json!(1);
        metadata["target_directory"] = json!("/work/target");
        for package in metadata["packages"].as_array_mut().unwrap() {
            package["dependencies"] = json!([]);
            if package["features"].is_null() {
                package["features"] = json!({});
            }
            if package["name"].is_null() {
                package["name"] = json!("unrelated");
            }
            if package["version"].is_null() {
                package["version"] = json!("0.0.0");
            }
            if package["manifest_path"].is_null() {
                package["manifest_path"] = json!("/work/unrelated/Cargo.toml");
            }
            if let Some(targets) = package["targets"].as_array_mut() {
                for target in targets {
                    target["crate_types"] = target["kind"].clone();
                }
            } else {
                package["targets"] = json!([]);
            }
        }
        metadata
    }

    fn discovered(directory: &str, output: &Captured) -> Result<Project, String> {
        CargoProvider.parse_discovery(here().files(), Path::new(directory), output)
    }

    #[test]
    fn metadata_becomes_a_sorted_project() {
        let metadata = json!({
            "workspace_root": "/work",
            "workspace_members": ["id:zeta", "id:alpha"],
            "packages": [
                { "id": "non-member" },
                {
                    "id": "id:zeta", "name": "zeta", "version": "1.0.0",
                    "features": { "x": [], "default": ["x"] },
                    "manifest_path": "/work/zeta/Cargo.toml",
                    "targets": [
                        { "name": "zeta", "kind": ["bin"], "src_path": "/work/zeta/src/main.rs" },
                        { "name": "zeta", "kind": ["lib"], "src_path": "/work/zeta/src/lib.rs" },
                        { "name": "it", "kind": ["test"], "src_path": "/work/zeta/tests/it.rs" },
                        { "name": "build-script-build", "kind": ["custom-build"], "src_path": "/work/zeta/build.rs" },
                        { "name": "odd", "kind": ["weird"], "src_path": "/work/zeta/odd.rs" }
                    ]
                },
                {
                    "id": "id:alpha", "name": "alpha", "version": "0.2.0",
                    "manifest_path": "/work/alpha/Cargo.toml",
                    "targets": [
                        { "name": "alpha", "kind": ["proc-macro"], "src_path": "/work/alpha/src/lib.rs" }
                    ]
                }
            ]
        });
        let project = discovered(
            "/work",
            &captured(
                &complete_metadata(metadata).to_string(),
                TaskOutcome::Exited(0),
                "",
            ),
        )
        .unwrap();
        assert_eq!(project.name, "work");
        assert_eq!(project.root, PathBuf::from("/work"));
        let names: Vec<&str> = project
            .units
            .iter()
            .map(|unit| unit.name.as_str())
            .collect();
        assert_eq!(names, ["alpha", "zeta"]);
        // A declared `default` feature is kept, so configurations can be
        // checked against it.
        assert_eq!(project.units[1].features, ["default", "x"]);
        assert!(project.units[0].features.is_empty());
        let kinds: Vec<String> = project.units[1]
            .targets
            .iter()
            .map(|target| format!("{} {}", target.kind.label(), target.name))
            .collect();
        assert_eq!(
            kinds,
            [
                "lib zeta",
                "bin zeta",
                "test it",
                "build script build-script-build",
                "weird odd"
            ]
        );
        assert_eq!(project.units[0].targets[0].kind, TargetKind::Library);
    }

    #[test]
    fn a_single_package_at_the_root_names_the_project() {
        let metadata = json!({
            "workspace_root": "/work/hello",
            "workspace_members": ["id:hello"],
            "packages": [{
                "id": "id:hello", "name": "hello", "version": "0.1.0",
                "manifest_path": "/work/hello/Cargo.toml",
                "targets": [{ "name": "hello", "kind": ["bin"], "src_path": "/work/hello/src/main.rs" }]
            }]
        });
        let project = discovered(
            "/work/hello",
            &captured(
                &complete_metadata(metadata).to_string(),
                TaskOutcome::Exited(0),
                "",
            ),
        )
        .unwrap();
        assert_eq!(project.name, "hello");
    }

    #[test]
    fn discovery_failures_say_why() {
        let failed = discovered("/work",
                &captured(
                    "",
                    TaskOutcome::Exited(101),
                    "error: failed to parse manifest at `/work/Cargo.toml`\n\nCaused by:\n  missing field `name`\n",
                ),
            )
            .unwrap_err();
        assert_eq!(
            failed,
            "cargo metadata failed (exit code 101): error: failed to parse manifest at `/work/Cargo.toml` Caused by:   missing field `name`"
        );
        let silent = discovered("/w", &captured("", TaskOutcome::Signalled(9), "")).unwrap_err();
        assert_eq!(silent, "cargo metadata failed (signal 9)");
        let garbage =
            discovered("/w", &captured("not json", TaskOutcome::Exited(0), "")).unwrap_err();
        assert!(garbage.contains("invalid JSON"));
        let incomplete = discovered("/w", &captured("{}", TaskOutcome::Exited(0), "")).unwrap_err();
        assert!(incomplete.contains("packages"));
        let no_targets = json!({ "workspace_root": "/w", "workspace_members": ["x"], "packages": [{ "id": "x", "name": "x", "manifest_path": "/w/Cargo.toml" }] });
        assert!(
            discovered(
                "/w",
                &captured(
                    &complete_metadata(no_targets).to_string(),
                    TaskOutcome::Exited(0),
                    ""
                )
            )
            .unwrap_err()
            .contains("has no targets")
        );
    }

    #[test]
    fn actions_are_narrowed_to_the_selected_scope() {
        assert_eq!(
            args(ActionId::BUILD, Scope::Project).unwrap(),
            expect(&["build"])
        );
        assert_eq!(
            args(ActionId::TEST, Scope::Project).unwrap(),
            expect(&["test", KEEP_TESTING])
        );
        assert_eq!(
            args(ActionId::RUN, Scope::Project).unwrap(),
            expect(&["run"])
        );
        assert_eq!(
            args(ActionId::BUILD, Scope::Unit("app".into())).unwrap(),
            expect(&["build", "-p", "app"])
        );
        let units = |names: &[&str]| Scope::Units(names.iter().map(ToString::to_string).collect());
        assert_eq!(
            args(ActionId::TEST, units(&["app"])).unwrap(),
            expect(&["test", "-p", "app", KEEP_TESTING])
        );
        assert_eq!(
            args(ActionId::TEST, units(&["app", "ghost"])).unwrap_err(),
            "the project has no package `ghost`"
        );
        assert!(args(ActionId::RUN, units(&["app"])).is_err());
        assert_eq!(
            args(ActionId::RUN, target(TargetKind::Binary, "tool")).unwrap(),
            expect(&["run", "-p", "app", "--bin", "tool"])
        );
        assert_eq!(
            args(ActionId::RUN, target(TargetKind::Example, "demo")).unwrap(),
            expect(&["run", "-p", "app", "--example", "demo"])
        );
        assert_eq!(
            args(ActionId::TEST, target(TargetKind::Test, "it")).unwrap(),
            expect(&["test", "-p", "app", "--test", "it"])
        );
        assert_eq!(
            args(ActionId::TEST, target(TargetKind::Library, "app")).unwrap(),
            expect(&["test", "-p", "app", "--lib"])
        );
        assert_eq!(
            args(ActionId::BUILD, target(TargetKind::Benchmark, "speed")).unwrap(),
            expect(&["build", "-p", "app", "--bench", "speed"])
        );
        assert!(
            args(ActionId::BUILD, target(TargetKind::BuildScript, "build"))
                .unwrap_err()
                .contains("cannot be selected independently")
        );
        assert!(
            args(
                ActionId::BUILD,
                target(TargetKind::Other("future".into()), "unknown")
            )
            .unwrap_err()
            .contains("cannot be selected independently")
        );
        assert!(
            args(ActionId::RUN, target(TargetKind::Binary, "removed"))
                .unwrap_err()
                .contains("has no target")
        );
        assert!(
            args(
                ActionId::BUILD,
                Scope::Target {
                    unit: "removed".into(),
                    target: "bin:tool".into(),
                }
            )
            .unwrap_err()
            .contains("has no package")
        );
        let spec = plan(&ActionId::BUILD, &Scope::Project, &[], None).unwrap();
        assert_eq!(
            (spec.program.as_str(), spec.cwd.as_path()),
            (CARGO, Path::new("/work"))
        );
        // Only test runs merge Cargo's status lines with the program output.
        assert!(!spec.merge_output);
        let test = plan(&ActionId::TEST, &Scope::Project, &[], None).unwrap();
        assert!(test.merge_output);
    }

    #[test]
    fn impossible_actions_are_refused_with_a_reason() {
        assert_eq!(
            args(ActionId::RUN, target(TargetKind::Library, "app")).unwrap_err(),
            "lib app cannot be run; select a binary or an example"
        );
        assert_eq!(
            args(ActionId::BUILD, Scope::Unit("ghost".into())).unwrap_err(),
            "the project has no package `ghost`"
        );
    }

    #[test]
    fn verification_commands_refuse_scope_overrides_from_the_configuration() {
        for action in [ActionId::BUILD, ActionId::new(CHECK).unwrap()] {
            for options in [
                json!(["--exclude", "member_b"]),
                json!(["-qpmember_b"]),
                json!(["--bin=other"]),
            ] {
                let build = configuration(json!({ "cargo-arguments": options }));
                let error = plan(&action, &Scope::Project, &[], Some(&build)).unwrap_err();
                assert!(error.contains("changes the verification scope"), "{error}");
            }
            let build = configuration(json!({ "cargo-arguments": ["--offline", "-j2"] }));
            assert!(plan(&action, &Scope::Project, &[], Some(&build)).is_ok());
        }
    }

    #[test]
    fn project_actions_use_cargos_supported_scope_and_options() {
        for (id, command) in [(CHECK, "check"), (CLIPPY, "clippy")] {
            let action = ActionId::new(id).unwrap();
            let prefix = if id == CHECK {
                vec![command, "--workspace", MESSAGE_FORMAT]
            } else {
                vec![command, MESSAGE_FORMAT]
            };
            assert_eq!(
                &args(action.clone(), Scope::Project).unwrap()[..prefix.len()],
                prefix
            );
            assert_eq!(
                &args(action.clone(), Scope::Unit("app".into())).unwrap()[..3],
                [command, "-p", "app"]
            );
            assert_eq!(
                &args(action, target(TargetKind::Test, "it")).unwrap()[..5],
                [command, "-p", "app", "--test", "it"]
            );
        }
        let doc = ActionId::new(DOC).unwrap();
        assert_eq!(
            args(doc.clone(), target(TargetKind::Example, "demo")).unwrap(),
            [
                "doc",
                "-p",
                "app",
                "--example",
                "demo",
                "--no-deps",
                "--message-format=json-diagnostic-rendered-ansi",
                "--color=always"
            ]
        );
        for (kind, name) in [(TargetKind::Test, "it"), (TargetKind::Benchmark, "speed")] {
            assert!(
                args(doc.clone(), target(kind, name))
                    .unwrap_err()
                    .contains("select its package")
            );
        }
        let automatic = configuration(json!({"cargo-arguments": ["--open"]}));
        assert!(
            plan(&doc, &Scope::Project, &[], Some(&automatic))
                .unwrap_err()
                .contains("remove --open")
        );

        let clean = ActionId::new(CLEAN).unwrap();
        let build = configuration(json!({
            "profile": "release", "features": ["fast"], "target": "example-target",
            "cargo-arguments": ["--locked", "--target-dir", "artifact space", "--config=build.build-dir='build space'", "-j2"]
        }));
        let scope = target(TargetKind::Binary, "tool");
        assert_eq!(
            plan(&clean, &scope, &[], Some(&build)).unwrap().args,
            [
                "clean",
                "-p",
                "app",
                "--locked",
                "--target-dir",
                "artifact space",
                "--config=build.build-dir='build space'",
                "--color=always"
            ]
        );
        let incomplete = configuration(json!({"cargo-arguments": ["--target-dir"]}));
        assert!(
            plan(&clean, &scope, &[], Some(&incomplete))
                .unwrap_err()
                .contains("--target-dir needs a value")
        );
    }

    #[test]
    fn clippy_action_reports_the_install_command_for_the_selected_toolchain() {
        let action = ActionId::new(CLIPPY).unwrap();
        let facts = json!({
            "toolchain": {
                "name": "stable-fixture", "reason": "fixture", "rustup": "/tools/rustup",
                "custom": false, "missing": ["clippy"], "path_inputs": [], "path_tools": {}
            }
        });
        let error = CargoProvider
            .plan(
                &project(),
                &Request {
                    action: &action,
                    scope: &Scope::Project,
                    arguments: &[],
                    build: None,
                    working_directory: None,
                    facts: &facts,
                    in_terminal: false,
                },
            )
            .unwrap_err();
        assert!(
            error.contains("rustup component add clippy --toolchain stable-fixture"),
            "{error}"
        );
    }

    #[test]
    fn generated_index_must_belong_to_the_requested_documentation_target() {
        let project = project();
        let scope = target(TargetKind::Binary, "tool");
        let mut record = json!({
            "reason": "compiler-artifact",
            "manifest_path": "/work/app/Cargo.toml",
            "target": { "name": "tool", "src_path": "/work/app/src/lib.rs", "kind": ["bin"] },
            "filenames": ["/work/custom artifacts/doc/tool/index.html"]
        });
        let index = |scope: &Scope, record: &Value| {
            CargoProvider.documentation_index(&project, scope, &stdout(&record.to_string()))
        };
        let expected = Some(PathBuf::from("/work/custom artifacts/doc/tool/index.html"));
        assert_eq!(index(&scope, &record), expected);
        assert_eq!(index(&Scope::Project, &record), expected);
        assert_eq!(index(&Scope::Unit("app".into()), &record), expected);
        record["target"]["kind"] = json!(["example"]);
        assert_eq!(index(&scope, &record), None);
        record["manifest_path"] = json!("/dependency/Cargo.toml");
        assert_eq!(index(&Scope::Project, &record), None);
        record["manifest_path"] = json!("/work/app/Cargo.toml");
        record["filenames"] = json!(["doc/tool/index.html", "/work/src/index.css"]);
        assert_eq!(index(&Scope::Project, &record), None);
    }

    fn stdout(text: &str) -> OutputLine {
        OutputLine {
            stream: Stream::Stdout,
            text: text.into(),
            styles: Vec::new(),
            truncated: false,
        }
    }

    fn stderr(text: &str) -> OutputLine {
        OutputLine {
            stream: Stream::Stderr,
            ..stdout(text)
        }
    }

    fn interpret(line: OutputLine) -> Vec<Interpretation> {
        let (here, project) = (here(), project());
        let mut reader = CargoProvider.output_reader(here.files(), &project);
        reader.read(&line)
    }

    fn line(text: &str, tone: Tone) -> Interpretation {
        Interpretation::Line(TextLine::new(text, tone))
    }

    #[test]
    fn compiler_messages_become_rendered_lines_and_a_located_diagnostic() {
        const REPORT: &str =
            "\x1b[1m\x1b[91merror[E0308]\x1b[0m: mismatched types\n --> app/src/main.rs:2:22";
        let span = |line: u64, column: u64, primary: bool, label: Option<&str>| {
            json!({
                "file_name": "app/src/main.rs", "line_start": line, "line_end": line,
                "column_start": column, "column_end": column + 3, "is_primary": primary,
                "label": label, "suggested_replacement": null
            })
        };
        let mut suggestion = span(3, 32, true, None);
        suggestion["suggested_replacement"] = json!(".to_string()");
        suggestion["suggestion_applicability"] = json!("MaybeIncorrect");
        suggestion["text"] = json!([{ "text": "the line", "highlight_start": 32 }]);
        let message = json!({
            "reason": "compiler-message",
            "message": {
                "level": "error",
                "message": "mismatched types",
                "code": {
                    "code": "E0308",
                    "explanation": "Expected type did not match.\n\n```compile_fail,E0308\n# use std::fmt;\nlet x: u8 = \"a\";\n```\n\n```text\n# shown\n```\n"
                },
                "rendered": format!("{REPORT}\n\n"),
                "spans": [
                    span(2, 17, false, Some("arguments to this function are incorrect")),
                    span(2, 22, true, Some("expected `u32`, found floating-point number")),
                    span(2, 30, false, Some("")),
                ],
                "children": [
                    { "level": "note", "message": "function defined here",
                      "spans": [span(6, 9, false, Some("")), span(6, 4, true, None)] },
                    { "level": "help", "message": "try using a conversion method",
                      "spans": [suggestion] },
                    { "level": "note", "message": "required by a bound", "spans": [] },
                    { "level": "help", "spans": [],
                      "message": "for further information visit https://example.invalid/E0308" }
                ]
            }
        });
        let file = PathBuf::from("/work/app/src/main.rs");
        let remark =
            |kind: &str, message: &str, place: Option<(usize, usize)>| RelatedInformation {
                kind: kind.into(),
                message: message.into(),
                place: place
                    .map(|(line, column)| (file.clone().into(), TextPoint::new(line, column))),
            };
        let report = TextLine::styled(REPORT);
        assert_eq!(report[0].text, "error[E0308]: mismatched types");
        assert_eq!(report[0].styles.len(), 1);
        assert_eq!(
            interpret(stdout(&message.to_string())),
            [
                Interpretation::Line(report[0].clone()),
                line(" --> app/src/main.rs:2:22", Tone::Normal),
                line("", Tone::Normal),
                Interpretation::Diagnostic(Diagnostic {
                    severity: Severity::Error,
                    message: "mismatched types".into(),
                    location: Some(Location {
                        file: file.clone(),
                        line: 2,
                        column: 22,
                    }),
                    end: Some(TextPoint::new(2, 25)),
                    details: Arc::new(DiagnosticDetails {
                        code: Some("E0308".into()),
                        link: Some("https://example.invalid/E0308".into()),
                        explanation: Some(
                            "Expected type did not match.\n\n```rust\nlet x: u8 = \"a\";\n```\n\n```text\n# shown\n```"
                                .into()
                        ),
                        rendered: report,
                        related: vec![
                            remark(
                                "",
                                "arguments to this function are incorrect",
                                Some((2, 17))
                            ),
                            remark(
                                "",
                                "expected `u32`, found floating-point number",
                                Some((2, 22))
                            ),
                            remark("note", "function defined here", Some((6, 4))),
                            remark(
                                "help",
                                "try using a conversion method: `.to_string()`",
                                Some((3, 32))
                            ),
                            remark("note", "required by a bound", None),
                            remark(
                                "help",
                                "for further information visit https://example.invalid/E0308",
                                None
                            ),
                        ],
                        fixes: vec![Fix {
                            title: "try using a conversion method: `.to_string()`".into(),
                            parts: vec![FixPart {
                                start: TextPoint::new(3, 32),
                                end: TextPoint::new(3, 35),
                                lines: vec!["the line".into()],
                                text: ".to_string()".into(),
                            }],
                        }],
                    }),
                }),
            ]
        );
    }

    #[test]
    fn each_way_to_fix_a_problem_is_a_fix_of_its_own() {
        let span = |file: &str, column: u64, text: &str, applicability: &str| {
            json!({
                "file_name": file, "line_start": 1, "line_end": 1,
                "column_start": column, "column_end": column, "is_primary": true,
                "suggested_replacement": text, "suggestion_applicability": applicability,
                "text": [{ "text": "f(x)" }]
            })
        };
        let maybe = |column, text| span("a.rs", column, text, "MaybeIncorrect");
        let help = |message: &str, spans: Vec<Value>| json!({ "level": "help", "message": message, "spans": spans });
        let message = json!({
            "level": "error", "message": "wrong", "spans": [span("a.rs", 1, "", "")],
            "children": [
                help("import one", vec![maybe(1, "use a::f;\n\n"), maybe(1, "use b::f;\n\n")]),
                help("wrap it", vec![maybe(3, "("), maybe(4, ")")]),
                help("name it", vec![span("a.rs", 1, "/* name */", "HasPlaceholders")]),
                help("change another file", vec![maybe(1, "a"), span("b.rs", 1, "b", "MachineApplicable")]),
                help("no change", vec![json!({ "file_name": "a.rs" })]),
                help("no place", vec![]),
            ]
        });
        let here = here();
        let project = project();
        let sources = Sources::of(here.files(), &project);
        let found = compiler_diagnostic(sources, &message).unwrap();
        let fixes: Vec<_> = (found.details.fixes.iter())
            .map(|fix| (fix.title.as_str(), fix.parts.len()))
            .collect();
        assert_eq!(
            fixes,
            [
                ("import one: `use a::f;`", 1),
                ("import one: `use b::f;`", 1),
                ("wrap it: `(`, `)`", 2),
            ]
        );
    }

    #[test]
    fn messages_without_a_primary_span_are_only_output() {
        let summary = json!({
            "reason": "compiler-message",
            "message": { "level": "error", "message": "aborting", "rendered": "error: aborting due to 1 previous error\n", "spans": [] }
        });
        assert_eq!(
            interpret(stdout(&summary.to_string())),
            [line(
                "error: aborting due to 1 previous error",
                Tone::Normal
            )]
        );
        let unknown_level = json!({
            "reason": "compiler-message",
            "message": { "level": "failure-note", "message": "x", "rendered": "For more information…\n",
                         "spans": [{ "file_name": "a.rs", "line_start": 1, "column_start": 1, "is_primary": true }] }
        });
        assert_eq!(
            interpret(stdout(&unknown_level.to_string())),
            [line("For more information…", Tone::Normal)]
        );
        let warning = json!({
            "reason": "compiler-message",
            "message": { "level": "warning", "message": "unused", "rendered": "",
                         "spans": [{ "file_name": "/abs/lib.rs", "is_primary": true }] }
        });
        assert_eq!(
            interpret(stdout(&warning.to_string())),
            [Interpretation::Diagnostic(Diagnostic {
                severity: Severity::Warning,
                message: "unused".into(),
                location: Some(Location {
                    file: PathBuf::from("/abs/lib.rs"),
                    line: 1,
                    column: 1
                }),
                end: Some(TextPoint::default()),
                details: Arc::default(),
            })]
        );
    }

    #[test]
    fn oversized_text_stays_bounded_even_when_it_looks_structured() {
        let payload = "€".repeat(MAX_LINE_BYTES / 2);
        let test_result = format!("test {payload} ... ok");
        let application_json = json!({ "program": payload }).to_string();
        let compiler_json = json!({
            "reason": "compiler-message",
            "message": { "level": "warning", "rendered": payload }
        })
        .to_string();
        for input in [test_result, application_json, compiler_json] {
            let items = interpret(stdout(&input));
            let [Interpretation::Line(line)] = items.as_slice() else {
                panic!("expected just one rendered line");
            };
            assert_eq!(line.tone, Tone::Normal);
            assert!(line.text.len() <= MAX_LINE_BYTES);
            assert!(line.text.ends_with(" …"));
            assert!(!line.text.contains('�'));
        }
    }

    #[test]
    fn cargo_events_are_hidden_and_application_output_is_preserved() {
        for reason in [
            "compiler-artifact",
            "build-script-executed",
            "build-finished",
        ] {
            assert!(interpret(stdout(&json!({ "reason": reason }).to_string())).is_empty());
        }
        assert_eq!(
            interpret(stdout(r#"{"reason":"application-event","value":42}"#)),
            [line(
                r#"{"reason":"application-event","value":42}"#,
                Tone::Normal
            )]
        );
        assert_eq!(
            interpret(stdout(r#"{"program":"output"}"#)),
            [line(r#"{"program":"output"}"#, Tone::Normal)]
        );
        assert_eq!(
            interpret(stdout("{not json")),
            [line("{not json", Tone::Normal)]
        );
        assert_eq!(interpret(stdout("Hello")), [line("Hello", Tone::Normal)]);
        assert_eq!(
            interpret(stderr("   Compiling app v0.1.0")),
            [line("   Compiling app v0.1.0", Tone::Muted)]
        );
        // Cargo's own colours count more than what a line starts with.
        let colored = TextLine::styled("\x1b[1merror\x1b[0m: could not compile").remove(0);
        let output = OutputLine {
            styles: colored.styles.clone(),
            ..stderr(&colored.text)
        };
        assert_eq!(interpret(output), [Interpretation::Line(colored)]);
        assert_eq!(
            interpret(stderr("error: could not compile")),
            [line("error: could not compile", Tone::Error)]
        );
        assert_eq!(
            interpret(stderr("warning: unused")),
            [line("warning: unused", Tone::Warning)]
        );
        assert_eq!(
            interpret(stdout("test fails ... FAILED")),
            [
                line("test fails ... FAILED", Tone::Error),
                Interpretation::Test(TestEvent::Finished {
                    name: "fails".into(),
                    outcome: TestOutcome::Failed,
                    location: None
                })
            ]
        );
        let counts = |passed, failed| {
            let counts = TestCounts {
                passed,
                failed,
                ignored: 0,
            };
            Interpretation::Test(TestEvent::Summary(counts, None))
        };
        assert_eq!(
            interpret(stdout("test result: FAILED. 1 passed; 1 failed")),
            [
                line("test result: FAILED. 1 passed; 1 failed", Tone::Error),
                counts(1, 1)
            ]
        );
        assert_eq!(
            interpret(stdout("test result: ok. 2 passed")),
            [line("test result: ok. 2 passed", Tone::Info), counts(2, 0)]
        );
        let cut = OutputLine {
            truncated: true,
            ..stdout("long")
        };
        assert_eq!(interpret(cut), [line("long …", Tone::Normal)]);
    }

    #[test]
    fn one_test_is_debugged_in_the_target_of_its_suite() {
        let scope = Scope::Target {
            unit: "app".into(),
            target: "lib:app".into(),
        };
        let debug = |scope, test| CargoProvider.debug_test(scope, test);
        let one = debug(Some(&scope), "tests::adds").unwrap();
        assert_eq!(one.scope, scope);
        assert_eq!(
            one.arguments,
            ["tests::adds", "--exact", "--include-ignored"]
        );
        // Documentation tests have no program that a debugger can start.
        let refused = debug(None, "src/lib.rs - add (line 3)").unwrap_err();
        assert!(refused.contains("no Cargo test executable"), "{refused}");
        // A name must not turn into an option.
        assert!(debug(Some(&scope), "--list").is_err());
    }

    #[test]
    fn detection_looks_for_a_manifest() {
        let directory = tempfile::tempdir().unwrap();
        assert!(!CargoProvider.detect(here().files(), directory.path()));
        std::fs::write(directory.path().join("Cargo.toml"), "").unwrap();
        assert!(CargoProvider.detect(here().files(), directory.path()));
        assert_eq!(
            CargoProvider.discovery(directory.path()).command_line(),
            "cargo metadata --format-version 1 --no-deps --color never"
        );
    }
}
