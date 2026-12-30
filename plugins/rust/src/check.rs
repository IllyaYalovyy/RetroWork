//! Runs Cargo's checks of a project beside its files.

use std::{path::Path, sync::Arc};

use retrowork_cargo::{CheckTool, Toolchain, check_diagnostic, collect_dependency_files};
use retrowork_host::{
    RunEvent,
    files::{Files, TemporaryFolder},
    place::Place,
    run,
    task::{MAX_STDOUT_RECORD_BYTES, OutputLine, ProcessSpec, Stream, TaskOutcome},
    work::{Link, Lost, Work},
};
use retrowork_platform::Severity;
use retrowork_projects::{
    BuildConfiguration, CargoOutput, CompilerInputs, DependencyFiles, Diagnostic, Project,
    VerificationOutcome,
};
use serde::{Deserialize, Serialize};

const MAX_DIAGNOSTICS: usize = 1_000;

/// Checks the sources of one project, each time it is told to.
///
/// Cargo keeps what it builds for that in a folder of its own, so that the next check is
/// quick and an ordinary build can run beside it. The folder goes away with this work.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CheckProject;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Order {
    /// Begins a check. The one before must have ended.
    Check(Box<Wanted>),
    /// Asks Cargo to stop.
    Stop,
}

/// What to check, and how.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Wanted {
    pub(crate) project: Arc<Project>,
    pub(crate) tool: CheckTool,
    pub(crate) toolchain: Option<Toolchain>,
    pub(crate) build: Option<BuildConfiguration>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Said {
    /// Cargo is started like this.
    Starts(Box<ProcessSpec>),
    /// Cargo runs, and this is new.
    News {
        progress: Option<String>,
        /// The first error in a source.
        error: Option<Diagnostic>,
    },
    /// The check has ended. It fails when Cargo cannot start.
    Checked(Result<Box<Checked>, String>),
}

/// What a check has found.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Checked {
    pub(crate) verdict: VerificationOutcome,
    pub(crate) diagnostics: Vec<Diagnostic>,
    pub(crate) inputs: CompilerInputs,
}

impl Work for CheckProject {
    const NAME: &'static str = "check a project";
    type Request = Order;
    type Event = Said;
    /// Fails when Cargo's files have no folder.
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Order, Said>) -> Self::Answer {
        let temporary = std::env::temp_dir();
        let folder = TemporaryFolder::new(place.files(), &temporary, "retrowork-save-check-")
            .map_err(|error| format!("cannot create check artifact directory: {error}"))?;
        for order in link.requests() {
            // A check may have ended before it was told to stop.
            if let Order::Check(wanted) = order {
                let checked = wanted.check(place, folder.path(), link);
                link.tell(Said::Checked(checked.map(Box::new)));
            }
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

impl Wanted {
    fn check(
        &self,
        place: &Place,
        folder: &Path,
        link: &Link<Order, Said>,
    ) -> Result<Checked, String> {
        let (toolchain, build) = (self.toolchain.as_ref(), self.build.as_ref());
        let spec = (self.tool).plan(&self.project, toolchain, build, folder)?;
        link.tell(Said::Starts(Box::new(spec.clone())));
        let mut reader = Reader::new(place.files(), &self.project);
        let end = run(place, &spec, MAX_STDOUT_RECORD_BYTES, link, |event| {
            if let RunEvent::Output(lines) = event
                && let Some(news) = reader.read(&lines)
            {
                link.tell(news);
            }
        })?;
        Ok(reader.finish(self.tool, &end.outcome))
    }
}

/// Reads what Cargo prints.
struct Reader<'a> {
    files: &'a Files,
    project: &'a Project,
    output: CargoOutput,
    dependencies: DependencyFiles,
    diagnostics: Vec<Diagnostic>,
    /// Whether an error with a place in a source is among them.
    has_source_error: bool,
    /// Whether there were more than are kept.
    has_more: bool,
    /// Whether a record was too long to be read.
    is_cut: bool,
    /// The last lines on standard error, the first one of them with an error.
    last_error: Option<String>,
    last_line: Option<String>,
}

impl<'a> Reader<'a> {
    fn new(files: &'a Files, project: &'a Project) -> Self {
        Self {
            files,
            project,
            output: CargoOutput::default(),
            dependencies: DependencyFiles::default(),
            diagnostics: Vec::new(),
            has_source_error: false,
            has_more: false,
            is_cut: false,
            last_error: None,
            last_line: None,
        }
    }

    fn read(&mut self, lines: &[OutputLine]) -> Option<Said> {
        let (mut progress, mut error) = (None, None);
        for line in lines {
            progress = self.output.observe(line).or(progress);
            if line.stream == Stream::Stderr {
                self.keep_for_failure(&line.text);
                continue;
            }
            collect_dependency_files(self.project, line, &mut self.dependencies);
            let is_artifact = line.text.starts_with("{\"reason\":\"compiler-artifact\"");
            self.is_cut |= line.truncated && !is_artifact;
            // Only an error in a source still counts when the list is full.
            if (!self.has_more || !self.has_source_error)
                && let Some(found) = check_diagnostic(self.files, self.project, line)
            {
                error = self.keep(found).or(error);
            }
        }
        let is_new = progress.is_some() || error.is_some();
        is_new.then_some(Said::News { progress, error })
    }

    fn keep_for_failure(&mut self, line: &str) {
        if line.starts_with("error:") {
            self.last_error = Some(line.to_owned());
        }
        if !line.is_empty() {
            self.last_line = Some(line.to_owned());
        }
    }

    /// Lists a diagnostic, and returns it if it is the first error in a source.
    fn keep(&mut self, found: Diagnostic) -> Option<Diagnostic> {
        let is_first =
            !self.has_source_error && found.severity == Severity::Error && found.location.is_some();
        self.has_source_error |= is_first;
        if self.diagnostics.len() == MAX_DIAGNOSTICS {
            self.has_more = true;
            if !is_first {
                return None;
            }
            self.diagnostics.pop();
        }
        self.diagnostics.push(found.clone());
        is_first.then_some(found)
    }

    fn finish(self, tool: CheckTool, outcome: &TaskOutcome) -> Checked {
        let verdict = self.output.verdict(outcome, self.has_source_error);
        let inputs = if verdict == VerificationOutcome::Passed {
            self.dependencies.read(self.files, &self.project.root)
        } else {
            CompilerInputs::default()
        };
        let mut diagnostics = self.diagnostics;
        let has_error =
            (diagnostics.iter()).any(|diagnostic| diagnostic.severity == Severity::Error);
        if !outcome.succeeded() && *outcome != TaskOutcome::Cancelled && !has_error {
            let reason = self.last_error.or(self.last_line);
            let reason = reason.unwrap_or_else(|| format!("{outcome:?}"));
            diagnostics.push(failure(tool, &reason));
        }
        if self.is_cut {
            diagnostics.push(incomplete("a Cargo output record exceeded the size limit"));
        }
        if self.has_more {
            let reason = format!("Cargo reported more than {MAX_DIAGNOSTICS} diagnostics");
            diagnostics.push(incomplete(&reason));
        }
        Checked {
            verdict,
            diagnostics,
            inputs,
        }
    }
}

pub(crate) fn failure(tool: CheckTool, reason: &str) -> Diagnostic {
    remark(Severity::Error, format!("{}: {reason}", tool.label()))
}

fn incomplete(reason: &str) -> Diagnostic {
    let message = format!("Cargo diagnostics are incomplete because {reason}.");
    remark(Severity::Warning, message)
}

/// A problem with the check itself, which has no place in a file.
fn remark(severity: Severity, message: String) -> Diagnostic {
    Diagnostic {
        severity,
        message,
        location: None,
        end: None,
        details: Arc::default(),
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::mpsc, time::Duration};

    use retrowork_host::{
        files::Memory,
        work::{Told, Works},
    };

    use super::*;

    fn project() -> Arc<Project> {
        Arc::new(Project {
            provider: "cargo".into(),
            name: "sample".into(),
            root: "/sample".into(),
            units: Vec::new(),
            workspace: None,
        })
    }

    #[test]
    fn the_folder_with_what_cargo_built_is_kept_until_the_work_ends() {
        let files: Files = Arc::new(Memory::new());
        files.create_dir_all(&std::env::temp_dir()).unwrap();
        let mut works = Works::default();
        works.add::<CheckProject>();
        // Cargo cannot start here.
        let place = Place::without_programs(Arc::clone(&files), works);
        let (send, told) = mpsc::channel();
        let checking = place
            .start(CheckProject, Arc::new(move |news| send.send(news).is_ok()))
            .unwrap();
        let check = || {
            let wanted = Wanted {
                project: project(),
                tool: CheckTool::Check,
                toolchain: None,
                build: None,
            };
            assert!(checking.send(Order::Check(Box::new(wanted))));
            let next = || match told.recv_timeout(Duration::from_secs(20)).unwrap() {
                Told::Event(said) => said,
                Told::Ended(ended) => panic!("it has ended: {ended:?}"),
            };
            let Said::Starts(spec) = next() else {
                panic!("nobody told how Cargo is started");
            };
            assert!(matches!(next(), Said::Checked(Err(_))));
            let folder = (spec.args.iter()).find_map(|it| it.strip_prefix("--target-dir="));
            PathBuf::from(folder.unwrap())
        };
        let folder = check();
        assert!(files.is_dir(&folder));
        // It is too late to stop that one, and the next one is not stopped by it.
        assert!(checking.send(Order::Stop));
        assert_eq!(check(), folder);
        assert!(files.is_dir(&folder));
        drop(checking);
        assert!(place.close(Duration::from_secs(20)));
        assert!(!files.exists(&folder));
    }

    /// What is told of a check whose Cargo printed these lines and ended like that.
    fn read(lines: Vec<OutputLine>, outcome: &TaskOutcome) -> (Vec<Said>, Checked) {
        let files: Files = Arc::new(Memory::new());
        let project = project();
        let mut reader = Reader::new(&files, &project);
        let news = lines.chunks(100).filter_map(|lines| reader.read(lines));
        let news = news.collect();
        (news, reader.finish(CheckTool::Check, outcome))
    }

    fn line(stream: Stream, text: String) -> OutputLine {
        OutputLine {
            stream,
            text,
            styles: Vec::new(),
            truncated: false,
        }
    }

    fn message(level: &str, text: &str) -> OutputLine {
        let message = serde_json::json!({
            "reason": "compiler-message",
            "message": {
                "level": level,
                "message": text,
                "spans": [{
                    "is_primary": true,
                    "file_name": "lib.rs",
                    "line_start": 1,
                    "line_end": 1,
                    "column_start": 1,
                    "column_end": 2,
                }],
            },
        });
        line(Stream::Stdout, message.to_string())
    }

    #[test]
    fn the_first_error_is_told_at_once_and_is_never_left_out() {
        let warnings = (0..=MAX_DIAGNOSTICS).map(|it| message("warning", &format!("unused {it}")));
        let errors = ["first", "second"].map(|text| message("error", text));
        let lines = warnings.chain(errors).collect();
        let (news, checked) = read(lines, &TaskOutcome::Exited(101));
        let errors: Vec<_> = (news.into_iter())
            .filter_map(|said| match said {
                Said::News { error, .. } => error,
                _ => None,
            })
            .map(|error| error.message)
            .collect();
        assert_eq!(errors, ["first"]);
        assert_eq!(checked.verdict, VerificationOutcome::SourceErrors);
        // The list was full, so the error took the place of a warning.
        let last: Vec<_> = (checked.diagnostics.iter().rev().take(2))
            .map(|diagnostic| &*diagnostic.message)
            .collect();
        let incomplete = "Cargo diagnostics are incomplete because Cargo reported more than \
                          1000 diagnostics.";
        assert_eq!(last, [incomplete, "first"]);
        assert_eq!(checked.diagnostics.len(), MAX_DIAGNOSTICS + 1);
    }

    #[test]
    fn a_failure_without_an_error_in_a_source_has_the_reason_of_cargo() {
        let stderr = |text: &str| line(Stream::Stderr, text.into());
        let failed = TaskOutcome::Exited(101);
        let reason = |lines: &[&str]| {
            let lines = lines.iter().map(|text| stderr(text)).collect();
            let (_, checked) = read(lines, &failed);
            let [problem] = &*checked.diagnostics else {
                panic!("not one problem: {:?}", checked.diagnostics);
            };
            problem.message.clone()
        };
        assert_eq!(
            reason(&["error: no such command", "", "help: try another", ""]),
            "cargo check: error: no such command"
        );
        assert_eq!(reason(&["it is broken", ""]), "cargo check: it is broken");
        assert_eq!(reason(&[]), "cargo check: Exited(101)");
        let (_, stopped) = read(vec![stderr("it is broken")], &TaskOutcome::Cancelled);
        assert_eq!(stopped.verdict, VerificationOutcome::Cancelled);
        assert!(stopped.diagnostics.is_empty());

        let cut = OutputLine {
            truncated: true,
            ..line(Stream::Stdout, "{\"reason\":\"compiler-message\"".into())
        };
        let (_, checked) = read(vec![cut], &TaskOutcome::Exited(0));
        let messages: Vec<_> = (checked.diagnostics.iter())
            .map(|diagnostic| (diagnostic.severity, &*diagnostic.message))
            .collect();
        let incomplete = "Cargo diagnostics are incomplete because a Cargo output record \
                          exceeded the size limit.";
        assert_eq!(messages, [(Severity::Warning, incomplete)]);
    }
}
