//! Test events read from Cargo's test status lines and the human-readable
//! output of Rust's test harness.
//!
//! Stable Rust has no machine-readable test output: the harness's JSON format
//! needs a nightly toolchain. Only the stable lines below are read. Anything
//! else stays plain output, and the Test Results view reports suites whose
//! results do not match what they announced or reported.

use std::{
    collections::{BTreeMap, HashMap, btree_map::Entry},
    path::{Path, PathBuf},
    time::Duration,
};

use retrowork_host::task::{MAX_LINE_BYTES, OutputLine, Stream};

use retrowork_platform::{TextLine, TextLog};
use retrowork_projects::{Location, Project, Scope, TestCounts, TestEvent, TestOutcome};

/// The tests and test programs that are remembered of a run.
const MAX_KEPT: usize = 20_000;
/// The lines that are remembered while it is open whether a test printed them.
const MAX_HELD: usize = 1_000;

/// What one line of `cargo test` says by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Said {
    /// Something that needs no other line.
    Event(TestEvent),
    /// A suite starts.
    Suite {
        name: String,
        detail: String,
        /// The target, if only one has this name and source.
        scope: Option<Scope>,
        /// The program that runs it, unless these are documentation tests.
        program: Option<PathBuf>,
    },
    /// `failures:` or `successes:`, before what the tests printed and after it.
    Heading,
    /// What this test printed follows.
    Block(String),
    /// The thread with this name panicked.
    Panic(String, Location),
}

/// Reads the tests of one run of Cargo.
///
/// The harness lists what the tests printed after the results of a suite, and a test can
/// print lines that look like those of the harness. While the block of a test is open, a
/// line therefore belongs to it unless the layout of the harness confirms something else: a
/// block starts only for a test with a result that has none yet, after a blank line, and it
/// ends only when the names of tests and then the summary or another heading follow a
/// heading.
pub(crate) struct Tests<'a> {
    project: &'a Project,
    /// The targets of the test programs. One that is reported for several has none.
    programs: BTreeMap<PathBuf, Option<Scope>>,
    /// The tests of the suite with a result, and whether their block has started.
    finished: HashMap<String, bool>,
    /// Whether the suite has got to what the tests printed.
    lists_output: bool,
    /// The test whose block is open.
    open: Option<String>,
    /// Whether the last line of the block was blank.
    after_blank: bool,
    /// Whether the next line of the block tells why the test failed.
    awaits_reason: bool,
    /// What can be the end of the block.
    held: Option<HeldEnd>,
}

/// A heading in a block and what followed it, until it is known whether the test printed
/// this.
struct HeldEnd {
    lines: TextLog,
    /// Whether a line named a test of the suite, as the harness does.
    names: bool,
}

impl<'a> Tests<'a> {
    pub(crate) fn new(project: &'a Project) -> Self {
        Self {
            project,
            programs: BTreeMap::new(),
            finished: HashMap::new(),
            lists_output: false,
            open: None,
            after_blank: false,
            awaits_reason: false,
            held: None,
        }
    }

    /// Notes that Cargo has built `program` with the tests of `scope`. That tells suites
    /// apart that look the same otherwise.
    pub(crate) fn built(&mut self, program: PathBuf, scope: Scope) {
        let is_full = self.programs.len() >= MAX_KEPT;
        match self.programs.entry(program) {
            Entry::Occupied(mut known) if known.get().as_ref() != Some(&scope) => {
                known.insert(None);
            }
            Entry::Vacant(new) if !is_full => {
                new.insert(Some(scope));
            }
            _ => {}
        }
    }

    /// Reads the next line, which is shown as `shown`.
    pub(crate) fn read(&mut self, line: &OutputLine, shown: &[&TextLine]) -> Vec<TestEvent> {
        let said = said(self.project, line);
        let mut events = Vec::new();
        // Cargo writes there, unless both streams are one. Then its lines can come before
        // earlier ones of the tests.
        if line.stream == Stream::Stderr {
            events.extend(said.and_then(|said| self.event(said)));
        } else if self.open.is_some() {
            self.read_block(said, shown, &mut events);
        } else {
            match &said {
                Some(Said::Suite { .. }) => {
                    self.finished.clear();
                    self.lists_output = false;
                }
                Some(Said::Event(TestEvent::Finished { name, .. })) => self.finish_test(name),
                Some(Said::Heading) => self.lists_output = true,
                Some(Said::Block(name)) => {
                    self.open_block(name);
                }
                _ => {}
            }
            events.extend(said.and_then(|said| self.event(said)));
        }
        events
    }

    /// What is still to be told at the end of the run.
    pub(crate) fn finish(&mut self) -> Vec<TestEvent> {
        let mut events = Vec::new();
        self.release(&mut events);
        events
    }

    /// What a line means outside of a block.
    fn event(&self, said: Said) -> Option<TestEvent> {
        match said {
            Said::Event(event) => Some(event),
            Said::Suite {
                name,
                detail,
                scope,
                program,
            } => {
                let built = program.and_then(|program| self.programs.get(&program));
                Some(TestEvent::Suite {
                    name,
                    detail,
                    scope: built.cloned().unwrap_or(scope),
                })
            }
            // Outside of a block, the name of a thread does not tell for sure which test
            // failed there.
            Said::Heading | Said::Block(_) | Said::Panic(..) => None,
        }
    }

    fn finish_test(&mut self, name: &str) {
        if let Some(has_block) = self.finished.get_mut(name) {
            *has_block = false;
        } else if self.finished.len() < MAX_KEPT {
            self.finished.insert(name.to_owned(), false);
        }
    }

    /// Opens the block of the test `name`, if it can have one now.
    fn open_block(&mut self, name: &str) -> bool {
        let block = self.finished.get_mut(name).filter(|_| self.lists_output);
        let Some(has_block) = block.filter(|has_block| !**has_block) else {
            return false;
        };
        *has_block = true;
        self.open = Some(name.to_owned());
        self.after_blank = false;
        self.awaits_reason = false;
        true
    }

    /// Reads a line while a block is open.
    fn read_block(&mut self, said: Option<Said>, shown: &[&TextLine], events: &mut Vec<TestEvent>) {
        if self.held.is_some() && self.confirm_end(said.as_ref(), shown, events) {
            return;
        }
        match &said {
            Some(Said::Heading) => {
                let mut lines = TextLog::with_limit(MAX_HELD);
                lines.extend(shown.iter().copied().cloned());
                self.held = Some(HeldEnd {
                    lines,
                    names: false,
                });
                return;
            }
            Some(Said::Block(name)) if self.after_blank && self.open_block(name) => return,
            _ => {}
        }
        self.keep(shown.iter().copied().cloned().collect(), events);
        // What a test prints while others run can also have the panic of another one in it.
        if let Some(Said::Panic(thread, location)) = said
            && let Some(test) = &self.open
            && (thread == *test || !self.finished.contains_key(&thread))
        {
            events.push(TestEvent::Failure {
                test: test.clone(),
                location: Some(location),
                reason: None,
            });
            self.awaits_reason = true;
        }
    }

    /// Reads a line while a possible end of the block is held. Returns whether the line was
    /// taken: as one of the names, or as the summary or heading that confirms the end. Any
    /// other line shows that the test printed what was held.
    fn confirm_end(
        &mut self,
        said: Option<&Said>,
        shown: &[&TextLine],
        events: &mut Vec<TestEvent>,
    ) -> bool {
        let has_names = self.held.as_ref().is_some_and(|held| held.names);
        match said {
            Some(Said::Event(summary @ TestEvent::Summary(..))) if has_names => {
                (self.held, self.open) = (None, None);
                events.push(summary.clone());
                return true;
            }
            // The failures follow the successes.
            Some(Said::Heading) if has_names => {
                (self.held, self.open) = (None, None);
                return true;
            }
            None => {
                let is_blank = |line: &&TextLine| line.text.trim().is_empty();
                let is_listed = shown.iter().all(|line| {
                    let name = line.text.strip_prefix("    ");
                    is_blank(line) || name.is_some_and(|name| self.finished.contains_key(name))
                });
                if let Some(held) = self.held.as_mut().filter(|_| is_listed) {
                    held.names |= !shown.iter().all(is_blank);
                    held.lines.extend(shown.iter().copied().cloned());
                    return true;
                }
            }
            _ => {}
        }
        self.release(events);
        false
    }

    /// Gives what was held to the test that printed it.
    fn release(&mut self, events: &mut Vec<TestEvent>) {
        if let Some(held) = self.held.take() {
            self.keep(held.lines.iter().cloned().collect(), events);
        }
    }

    /// Tells that the test of the open block printed `lines`.
    fn keep(&mut self, lines: Vec<TextLine>, events: &mut Vec<TestEvent>) {
        let (Some(test), Some(last)) = (&self.open, lines.last()) else {
            return;
        };
        self.after_blank = last.text.trim().is_empty();
        let mut texts = lines.iter().map(|line| line.text.trim());
        let reason = texts.find(|text| self.awaits_reason && !text.is_empty());
        let reason = reason.map(str::to_owned);
        events.push(TestEvent::Output {
            test: test.clone(),
            lines,
        });
        if reason.is_some() {
            self.awaits_reason = false;
            events.push(TestEvent::Failure {
                test: test.clone(),
                location: None,
                reason,
            });
        }
    }
}

/// What one complete line of `cargo test` says. Test runs merge Cargo's standard error into
/// standard output, so that each suite's start comes before its results. Cargo's status
/// lines are told from those of the harness by their indentation.
fn said(project: &Project, line: &OutputLine) -> Option<Said> {
    if line.truncated || line.text.len() > MAX_LINE_BYTES {
        return None;
    }
    if is_end(&line.text) {
        return Some(Said::Event(TestEvent::AllRan));
    }
    suite(project, &line.text).or_else(|| match line.stream {
        Stream::Stdout => harness(project, &line.text),
        Stream::Stderr => None,
    })
}

/// Whether Cargo says which targets failed, as in `error: 2 targets failed:`.
/// It does so once it has run all of them.
fn is_end(text: &str) -> bool {
    let counted = (text.strip_prefix("error: ")).and_then(|rest| rest.strip_suffix(" failed:"));
    counted.is_some_and(|counted| counted == "1 target" || counted.ends_with(" targets"))
}

/// What contains the test `name`, its module or the file of a documentation test, and the
/// rest of the name.
pub(crate) fn split_name(name: &str) -> (&str, &str) {
    (name.split_once(" - "))
        .or_else(|| name.rsplit_once("::"))
        .unwrap_or(("", name))
}

/// Whether `name` is a documentation test, such as
/// `greeter/src/lib.rs - greeting (line 3)`.
pub(crate) fn is_doc_test(name: &str) -> bool {
    doc_test_place(name).is_some()
}

/// Cargo's `     Running unittests src/lib.rs (target/debug/deps/app-1a2b)`
/// and `   Doc-tests app` lines, which start a suite. Cargo right-aligns its
/// status words to twelve columns.
fn suite(project: &Project, text: &str) -> Option<Said> {
    if let Some(name) = text.strip_prefix("   Doc-tests ") {
        // No target scope runs only documentation tests.
        return Some(Said::Suite {
            name: name.to_owned(),
            detail: "documentation".to_owned(),
            scope: None,
            program: None,
        });
    }
    let (what, executable) = text
        .strip_prefix("     Running ")?
        .strip_suffix(')')?
        .rsplit_once(" (")?;
    let file = Path::new(executable).file_stem()?.to_str()?;
    // Test executables are named `<crate>-<hash>`.
    let name = file.rsplit_once('-').map_or(file, |(name, _)| name);
    let source = what.strip_prefix("unittests ").unwrap_or(what);
    Some(Said::Suite {
        name: name.to_owned(),
        detail: source.to_owned(),
        scope: target_scope(project, name, source),
        program: Some(project.root.join(executable)),
    })
}

/// The target whose test executable is crate `name` built from `source`, a
/// path relative to its package, when exactly one target matches.
fn target_scope(project: &Project, name: &str, source: &str) -> Option<Scope> {
    let mut found = project.units.iter().flat_map(|unit| {
        let file = unit.manifest.parent().map(|package| package.join(source));
        (unit.targets.iter())
            .filter(move |target| {
                target.name.replace('-', "_") == name
                    && target.source.is_some()
                    && target.source == file
            })
            .map(|target| Scope::Target {
                unit: unit.id.clone(),
                target: target.id.clone(),
            })
    });
    let scope = found.next()?;
    found.next().is_none().then_some(scope)
}

fn harness(project: &Project, text: &str) -> Option<Said> {
    if let Some(rest) = text.strip_prefix("running ") {
        let count = rest
            .strip_suffix(" tests")
            .or_else(|| rest.strip_suffix(" test"))?;
        let count = count.parse().ok()?;
        return Some(Said::Event(TestEvent::Planned(count)));
    }
    if let Some(rest) = text.strip_prefix("test result: ") {
        let (counts, time) = summary(rest)?;
        return Some(Said::Event(TestEvent::Summary(counts, time)));
    }
    if let Some(rest) = text.strip_prefix("test ")
        && let Some(event) = result(project, rest)
    {
        return Some(Said::Event(event));
    }
    if let Some(name) = text
        .strip_prefix("---- ")
        .and_then(|rest| rest.strip_suffix(" stdout ----"))
    {
        return Some(Said::Block(name.to_owned()));
    }
    if text == "failures:" || text == "successes:" {
        return Some(Said::Heading);
    }
    panic(project, text.strip_prefix("thread '")?)
}

/// `NAME ... ok`, `NAME ... FAILED` or `NAME ... ignored, REASON`, or
/// `NAME ... ` alone when the test's own output follows before its result.
fn result(project: &Project, rest: &str) -> Option<TestEvent> {
    let (name, result) = match rest.split_once(" ... ") {
        Some(parts) => parts,
        None => (rest.strip_suffix(" ...")?, ""),
    };
    let name = name.strip_suffix(" - should panic").unwrap_or(name);
    let outcome = match result {
        "" => return Some(TestEvent::Started(name.to_owned())),
        "ok" => TestOutcome::Passed,
        "FAILED" => TestOutcome::Failed,
        text if text == "ignored" || text.starts_with("ignored, ") => TestOutcome::Ignored,
        // Benchmark measurements and unknown results are not test outcomes.
        _ => return None,
    };
    let location = doc_test_place(name).map(|(file, line)| Location {
        file: project.root.join(file),
        line,
        column: 1,
    });
    Some(TestEvent::Finished {
        name: name.to_owned(),
        outcome,
        location,
    })
}

/// The file and line in a documentation test's name.
fn doc_test_place(name: &str) -> Option<(&str, usize)> {
    let (file, item) = name.split_once(" - ")?;
    let line = item.rsplit_once("(line ")?.1.split(')').next()?;
    Some((file, line.parse().ok()?))
}

/// `ok. 2 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s`.
fn summary(rest: &str) -> Option<(TestCounts, Option<Duration>)> {
    let (_, parts) = rest.split_once(". ")?;
    let mut counts = TestCounts::default();
    let mut time = None;
    for part in parts.split("; ") {
        if let Some(seconds) = part.strip_prefix("finished in ") {
            let seconds = seconds.strip_suffix('s').and_then(|text| text.parse().ok());
            time = seconds.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
        }
        let Some((Ok(number), word)) = part
            .split_once(' ')
            .map(|(number, word)| (number.parse(), word))
        else {
            continue;
        };
        match word {
            "passed" => counts.passed = number,
            "failed" => counts.failed = number,
            "ignored" => counts.ignored = number,
            _ => {}
        }
    }
    Some((counts, time))
}

/// `NAME' (ID) panicked at FILE:LINE:COLUMN:`, and the older
/// `NAME' panicked at 'MESSAGE', FILE:LINE:COLUMN`. Paths are relative to
/// the workspace root, where Cargo runs the compiler.
fn panic(project: &Project, rest: &str) -> Option<Said> {
    let (test, rest) = rest.split_once('\'')?;
    let (_, place) = rest.split_once(" panicked at ")?;
    let place = place.strip_suffix(':').unwrap_or(place);
    let place = place.rsplit_once(", ").map_or(place, |(_, place)| place);
    let mut parts = place.rsplitn(3, ':');
    let column = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    let location = Location {
        file: project.root.join(parts.next()?),
        line,
        column,
    };
    Some(Said::Panic(test.to_owned(), location))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use retrowork_projects::{Target, TargetKind, Unit};

    use super::*;

    fn project() -> Project {
        Project {
            workspace: None,
            provider: "cargo".into(),
            name: "work".into(),
            root: PathBuf::from("/work"),
            units: Vec::new(),
        }
    }

    fn read(stream: Stream, text: &str) -> Option<Said> {
        said(
            &project(),
            &OutputLine {
                stream,
                text: text.into(),
                styles: Vec::new(),
                truncated: false,
            },
        )
    }

    fn place(file: &str, line: usize, column: usize) -> Location {
        Location {
            file: PathBuf::from("/work").join(file),
            line,
            column,
        }
    }

    fn finished(name: &str, outcome: TestOutcome, location: Option<Location>) -> Said {
        Said::Event(TestEvent::Finished {
            name: name.into(),
            outcome,
            location,
        })
    }

    #[test]
    fn cargo_status_lines_start_suites_with_the_target_they_run() {
        let target = |kind: TargetKind, unit: &str, name: &str, source: &str| Target {
            id: format!("{}:{name}", kind.label()),
            name: name.into(),
            kind,
            source: Some(PathBuf::from(format!("/work/{unit}/{source}"))),
        };
        let unit = |name: &str, targets: Vec<Target>| Unit {
            id: name.into(),
            name: name.into(),
            version: None,
            manifest: PathBuf::from(format!("/work/{name}/Cargo.toml")),
            targets,
            features: Vec::new(),
        };
        let project = Project {
            units: vec![
                unit(
                    "my-app",
                    vec![
                        target(TargetKind::Library, "my-app", "my_app", "src/lib.rs"),
                        target(TargetKind::Test, "my-app", "smoke", "tests/smoke.rs"),
                    ],
                ),
                unit(
                    "other",
                    vec![target(TargetKind::Test, "other", "smoke", "tests/smoke.rs")],
                ),
            ],
            ..project()
        };
        let scoped = |unit: &str, target: &str| {
            Some(Scope::Target {
                unit: unit.into(),
                target: target.into(),
            })
        };
        for (line, (name, detail), scope, program) in [
            (
                "     Running unittests src/lib.rs (target/debug/deps/my_app-dc9f059eeb8b14b8)",
                ("my_app", "src/lib.rs"),
                scoped("my-app", "lib:my_app"),
                Some("target/debug/deps/my_app-dc9f059eeb8b14b8"),
            ),
            (
                "     Running tests/smoke.rs (target/debug/deps/smoke-bacde9195f4e3d3c)",
                ("smoke", "tests/smoke.rs"),
                // Both packages have this target, so the header alone names neither.
                None,
                Some("target/debug/deps/smoke-bacde9195f4e3d3c"),
            ),
            (
                "     Running unittests src/main.rs (target/debug/deps/gone-1234)",
                ("gone", "src/main.rs"),
                None,
                Some("target/debug/deps/gone-1234"),
            ),
            (
                "   Doc-tests my_app",
                ("my_app", "documentation"),
                None,
                None,
            ),
        ] {
            // Test runs merge standard error into standard output.
            for stream in [Stream::Stdout, Stream::Stderr] {
                let line = OutputLine {
                    stream,
                    text: line.into(),
                    styles: Vec::new(),
                    truncated: false,
                };
                assert_eq!(
                    said(&project, &line),
                    Some(Said::Suite {
                        name: name.into(),
                        detail: detail.into(),
                        scope: scope.clone(),
                        program: program.map(|path| project.root.join(path)),
                    })
                );
            }
        }
        for line in [
            "     Running `target/debug/app`",
            "   Compiling app v0.1.0 (/work/app)",
            "running 2 tests",
        ] {
            assert_eq!(read(Stream::Stderr, line), None, "{line}");
        }
        // A program's own text is a suite line only with Cargo's indentation.
        for line in ["Running a (b)", "Doc-tests app"] {
            assert_eq!(read(Stream::Stdout, line), None, "{line}");
        }
    }

    #[test]
    fn harness_lines_become_results() {
        let cases = [
            ("running 2 tests", Some(Said::Event(TestEvent::Planned(2)))),
            ("running 1 test", Some(Said::Event(TestEvent::Planned(1)))),
            ("running many tests", None),
            ("running late", None),
            (
                "test tests::adds ... ok",
                Some(finished("tests::adds", TestOutcome::Passed, None)),
            ),
            (
                "test tests::fails ... FAILED",
                Some(finished("tests::fails", TestOutcome::Failed, None)),
            ),
            (
                "test tests::slow ... ignored, needs a network",
                Some(finished("tests::slow", TestOutcome::Ignored, None)),
            ),
            (
                "test tests::panics - should panic ... ok",
                Some(finished("tests::panics", TestOutcome::Passed, None)),
            ),
            (
                "test greeter/src/lib.rs - greeting (line 3) ... ok",
                Some(finished(
                    "greeter/src/lib.rs - greeting (line 3)",
                    TestOutcome::Passed,
                    Some(place("greeter/src/lib.rs", 3, 1)),
                )),
            ),
            (
                "test tests::prints ... ",
                Some(Said::Event(TestEvent::Started("tests::prints".into()))),
            ),
            (
                "test tests::prints ...",
                Some(Said::Event(TestEvent::Started("tests::prints".into()))),
            ),
            ("test speed ... bench:      1,234 ns/iter (+/- 5)", None),
            ("test tests::odd ... unknown", None),
            ("test without a result", None),
            (
                "---- tests::fails stdout ----",
                Some(Said::Block("tests::fails".into())),
            ),
            ("failures:", Some(Said::Heading)),
            ("successes:", Some(Said::Heading)),
            (
                "thread 'tests::fails' (2874153) panicked at checks/src/lib.rs:14:9:",
                Some(Said::Panic(
                    "tests::fails".into(),
                    place("checks/src/lib.rs", 14, 9),
                )),
            ),
            (
                "thread 'old' panicked at 'not equal, really', src/lib.rs:3:5",
                Some(Said::Panic("old".into(), place("src/lib.rs", 3, 5))),
            ),
            ("thread 'main' panicked at somewhere", None),
            ("thread 'main' has overflowed its stack", None),
            (
                "test result: FAILED. 1 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out; finished in 1.25s",
                Some(Said::Event(TestEvent::Summary(
                    TestCounts {
                        passed: 1,
                        failed: 1,
                        ignored: 2,
                    },
                    Some(Duration::from_millis(1_250)),
                ))),
            ),
            ("test result: odd", None),
            (
                "error: 1 target failed:",
                Some(Said::Event(TestEvent::AllRan)),
            ),
            (
                "error: 12 targets failed:",
                Some(Said::Event(TestEvent::AllRan)),
            ),
            ("error: test failed, to rerun pass `-p app --lib`", None),
            ("Hello, RetroWork!", None),
        ];
        for (line, expected) in cases {
            assert_eq!(read(Stream::Stdout, line), expected, "{line}");
        }
        let cut = OutputLine {
            stream: Stream::Stdout,
            text: "test tests::adds ... ok".into(),
            styles: Vec::new(),
            truncated: true,
        };
        assert_eq!(said(&project(), &cut), None);
    }

    #[test]
    fn documentation_tests_are_recognized_by_their_place() {
        assert!(is_doc_test("src/lib.rs - greeting (line 3)"));
        assert!(is_doc_test(
            "src/lib.rs - Thing::new (line 12) - compile fail"
        ));
        assert!(!is_doc_test("tests::adds"));
        assert!(!is_doc_test("a - b"));
    }

    /// Reads `lines` as those of one run whose streams are one.
    fn read_run(lines: &[&str]) -> Vec<TestEvent> {
        let project = project();
        let mut tests = Tests::new(&project);
        let mut events = Vec::new();
        for text in lines {
            let line = OutputLine {
                stream: Stream::Stdout,
                text: (*text).into(),
                styles: Vec::new(),
                truncated: false,
            };
            let shown = TextLine::output(&line, retrowork_platform::Tone::Normal);
            events.extend(tests.read(&line, &[&shown]));
        }
        events.extend(tests.finish());
        events
    }

    /// What the events say that `name` printed.
    fn printed(events: &[TestEvent], name: &str) -> Vec<String> {
        let lines = events.iter().filter_map(|event| match event {
            TestEvent::Output { test, lines } if test == name => Some(lines),
            _ => None,
        });
        lines.flatten().map(|line| line.text.clone()).collect()
    }

    fn summaries(events: &[TestEvent]) -> usize {
        let is_summary = |event: &&TestEvent| matches!(event, TestEvent::Summary(..));
        events.iter().filter(is_summary).count()
    }

    #[test]
    fn a_block_ends_at_its_boundary_and_keeps_lines_like_those_of_the_harness() {
        let of_a = [
            "a says hi",
            "test other ... ok",
            "running 3 tests",
            "",
            "---- phantom stdout ----",
            "",
            "failures:",
            "test result: ok. 9 passed; 0 failed",
            "     Running tests/other.rs (target/debug/deps/other-1)",
            "thread 'b' (2) panicked at src/lib.rs:3:5:",
            "of another test",
            "thread 'a' (1) panicked at src/lib.rs:7:5:",
            "  it broke",
            "",
        ];
        let start = [
            "     Running unittests src/lib.rs (target/debug/deps/unit-1)",
            "running 2 tests",
            "test a ... FAILED",
            "test b ... FAILED",
            "",
            "failures:",
            "",
            "---- a stdout ----",
        ];
        let end = [
            "---- b stdout ----",
            "b output",
            "",
            "failures:",
            "    a",
            "    b",
            "",
            "test result: FAILED. 0 passed; 2 failed",
        ];
        let events = read_run(&[&start[..], &of_a, &end].concat());
        assert_eq!(printed(&events, "a"), of_a);
        assert_eq!(printed(&events, "b"), ["b output", ""]);
        assert_eq!(summaries(&events), 1);
        let failures: Vec<_> = (events.iter())
            .filter(|event| matches!(event, TestEvent::Failure { .. }))
            .cloned()
            .collect();
        let failure = |location, reason: Option<&str>| TestEvent::Failure {
            test: "a".into(),
            location,
            reason: reason.map(str::to_owned),
        };
        assert_eq!(
            failures,
            [
                failure(Some(place("src/lib.rs", 7, 5)), None),
                failure(None, Some("it broke")),
            ]
        );
        let suites = |event: &&TestEvent| matches!(event, TestEvent::Suite { .. });
        assert_eq!(events.iter().filter(suites).count(), 1);
        assert!(!events.contains(&TestEvent::Planned(3)));
    }

    #[test]
    fn a_block_starts_only_for_a_test_with_a_result_after_a_heading() {
        let events = read_run(&[
            "test a ... FAILED",
            // Before the heading, and for a test without a result, this is the text of a
            // program.
            "---- a stdout ----",
            "early",
            "test slow ... ",
            "failures:",
            "---- slow stdout ----",
            "not captured",
            "---- a stdout ----",
            "first",
            // In a block it counts only after a blank line, and once for each test.
            "---- a stdout ----",
            "",
            "---- a stdout ----",
            "failures:",
            "    a",
        ]);
        // The run ends before it is clear what the last lines are.
        assert_eq!(
            printed(&events, "a"),
            [
                "first",
                "---- a stdout ----",
                "",
                "---- a stdout ----",
                "failures:",
                "    a"
            ]
        );
        assert!(printed(&events, "slow").is_empty());
    }

    /// The lines of `count` passed tests, with the block of the first one open.
    fn listing(count: usize) -> Vec<String> {
        let mut lines: Vec<_> = (0..count)
            .map(|test| format!("test t{test} ... ok"))
            .collect();
        lines.extend(["successes:", "---- t0 stdout ----", "printed"].map(str::to_owned));
        lines
    }

    fn read_lines(lines: &[String]) -> Vec<TestEvent> {
        read_run(&lines.iter().map(String::as_str).collect::<Vec<_>>())
    }

    #[test]
    fn a_list_of_names_ends_a_block_however_long_it_is() {
        let count = MAX_HELD + 10;
        let names: Vec<_> = (0..count).map(|test| format!("    t{test}")).collect();
        let mut lines = listing(count);
        lines.extend(["", "successes:"].map(str::to_owned));
        lines.extend(names.clone());
        lines.extend(["", "test result: ok. 1010 passed; 0 failed"].map(str::to_owned));
        let events = read_lines(&lines);
        assert_eq!(printed(&events, "t0"), ["printed", ""]);
        assert_eq!(summaries(&events), 1);

        // An ordinary line shows that the test printed the names itself.
        let mut lines = listing(count);
        lines.push("successes:".into());
        lines.extend(names.clone());
        lines.push("not a name".into());
        let of_test = printed(&read_lines(&lines), "t0");
        let expected = [
            &["printed".to_owned()],
            &names[10..],
            &["not a name".into()],
        ]
        .concat();
        assert_eq!(of_test, expected);
    }

    #[test]
    fn failures_follow_successes() {
        let events = read_run(&[
            "test good ... ok",
            "test bad ... FAILED",
            "successes:",
            "",
            "---- good stdout ----",
            "printed",
            "",
            "successes:",
            "    good",
            "",
            "failures:",
            "",
            "---- bad stdout ----",
            "panicked",
            "",
            "failures:",
            "    bad",
            "",
            "test result: FAILED. 1 passed; 1 failed",
            "error: test failed",
        ]);
        assert_eq!(printed(&events, "good"), ["printed", ""]);
        assert_eq!(printed(&events, "bad"), ["panicked", ""]);
    }

    #[test]
    fn the_program_tells_the_target_of_a_suite() {
        let scope = |unit: &str| Scope::Target {
            unit: unit.into(),
            target: "test:smoke".into(),
        };
        let project = project();
        let mut tests = Tests::new(&project);
        tests.built("/work/target/debug/deps/smoke-1".into(), scope("a"));
        tests.built("/work/target/debug/deps/smoke-2".into(), scope("a"));
        tests.built("/work/target/debug/deps/smoke-2".into(), scope("b"));
        let mut suite = |program: &str| {
            let line = OutputLine {
                stream: Stream::Stdout,
                text: format!("     Running tests/smoke.rs (target/debug/deps/{program})"),
                styles: Vec::new(),
                truncated: false,
            };
            match &tests.read(&line, &[])[..] {
                [TestEvent::Suite { scope, .. }] => scope.clone(),
                other => panic!("no suite: {other:?}"),
            }
        };
        assert_eq!(suite("smoke-1"), Some(scope("a")));
        assert_eq!(suite("smoke-2"), None);
        assert_eq!(suite("smoke-3"), None);
    }

    #[test]
    fn names_are_split_after_the_module_or_the_file() {
        assert_eq!(split_name("shapes::tests::ok"), ("shapes::tests", "ok"));
        assert_eq!(split_name("ok"), ("", "ok"));
        assert_eq!(
            split_name("src/lib.rs - Shape::area (line 3)"),
            ("src/lib.rs", "Shape::area (line 3)")
        );
    }
}
