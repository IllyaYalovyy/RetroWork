//! Test events read from Cargo's test status lines and the human-readable
//! output of Rust's test harness.
//!
//! Stable Rust has no machine-readable test output: the harness's JSON format
//! needs a nightly toolchain. Only the stable lines below are read. Anything
//! else stays plain output, and the Test Results view reports suites whose
//! results do not match what they announced or reported.

use std::{path::Path, time::Duration};

use retrowork_platform::task::{OutputLine, Stream};
use retrowork_projects::{Location, Project, Scope, TestCounts, TestEvent, TestOutcome};

/// The test event one complete output line of `cargo test` stands for.
/// Test runs merge Cargo's standard error into standard output, so that
/// each suite's start comes before its results; Cargo's status lines are
/// told from harness lines by their indentation.
pub(crate) fn event(project: &Project, line: &OutputLine) -> Option<TestEvent> {
    if line.truncated {
        return None;
    }
    if is_end(&line.text) {
        return Some(TestEvent::AllRan);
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

/// Whether `name` is a documentation test, such as
/// `greeter/src/lib.rs - greeting (line 3)`.
pub(crate) fn is_doc_test(name: &str) -> bool {
    doc_test_place(name).is_some()
}

/// Cargo's `     Running unittests src/lib.rs (target/debug/deps/app-1a2b)`
/// and `   Doc-tests app` lines, which start a suite. Cargo right-aligns its
/// status words to twelve columns.
fn suite(project: &Project, text: &str) -> Option<TestEvent> {
    if let Some(name) = text.strip_prefix("   Doc-tests ") {
        // No target scope runs only documentation tests.
        return Some(TestEvent::Suite {
            name: name.to_owned(),
            detail: "documentation".to_owned(),
            scope: None,
            executable: None,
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
    Some(TestEvent::Suite {
        name: name.to_owned(),
        detail: source.to_owned(),
        scope: target_scope(project, name, source),
        executable: Some(project.root.join(executable)),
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

fn harness(project: &Project, text: &str) -> Option<TestEvent> {
    if let Some(rest) = text.strip_prefix("running ") {
        let count = rest
            .strip_suffix(" tests")
            .or_else(|| rest.strip_suffix(" test"))?;
        return count.parse().ok().map(TestEvent::Planned);
    }
    if let Some(rest) = text.strip_prefix("test result: ") {
        return summary(rest).map(|(counts, time)| TestEvent::Summary(counts, time));
    }
    if let Some(rest) = text.strip_prefix("test ")
        && let Some(event) = result(project, rest)
    {
        return Some(event);
    }
    if let Some(name) = text
        .strip_prefix("---- ")
        .and_then(|rest| rest.strip_suffix(" stdout ----"))
    {
        return Some(TestEvent::OutputStart(name.to_owned()));
    }
    if text == "failures:" || text == "successes:" {
        return Some(TestEvent::OutputEnd);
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
fn panic(project: &Project, rest: &str) -> Option<TestEvent> {
    let (test, rest) = rest.split_once('\'')?;
    let (_, place) = rest.split_once(" panicked at ")?;
    let place = place.strip_suffix(':').unwrap_or(place);
    let place = place.rsplit_once(", ").map_or(place, |(_, place)| place);
    let mut parts = place.rsplitn(3, ':');
    let column = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    Some(TestEvent::Panicked {
        test: test.to_owned(),
        location: Location {
            file: project.root.join(parts.next()?),
            line,
            column,
        },
    })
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

    fn read(stream: Stream, text: &str) -> Option<TestEvent> {
        event(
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

    fn finished(name: &str, outcome: TestOutcome, location: Option<Location>) -> TestEvent {
        TestEvent::Finished {
            name: name.into(),
            outcome,
            location,
        }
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
        for (line, (name, detail), scope, executable) in [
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
                    event(&project, &line),
                    Some(TestEvent::Suite {
                        name: name.into(),
                        detail: detail.into(),
                        scope: scope.clone(),
                        executable: executable.map(|path| project.root.join(path)),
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
            ("running 2 tests", Some(TestEvent::Planned(2))),
            ("running 1 test", Some(TestEvent::Planned(1))),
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
                Some(TestEvent::Started("tests::prints".into())),
            ),
            (
                "test tests::prints ...",
                Some(TestEvent::Started("tests::prints".into())),
            ),
            ("test speed ... bench:      1,234 ns/iter (+/- 5)", None),
            ("test tests::odd ... unknown", None),
            ("test without a result", None),
            (
                "---- tests::fails stdout ----",
                Some(TestEvent::OutputStart("tests::fails".into())),
            ),
            ("failures:", Some(TestEvent::OutputEnd)),
            ("successes:", Some(TestEvent::OutputEnd)),
            (
                "thread 'tests::fails' (2874153) panicked at checks/src/lib.rs:14:9:",
                Some(TestEvent::Panicked {
                    test: "tests::fails".into(),
                    location: place("checks/src/lib.rs", 14, 9),
                }),
            ),
            (
                "thread 'old' panicked at 'not equal, really', src/lib.rs:3:5",
                Some(TestEvent::Panicked {
                    test: "old".into(),
                    location: place("src/lib.rs", 3, 5),
                }),
            ),
            ("thread 'main' panicked at somewhere", None),
            ("thread 'main' has overflowed its stack", None),
            (
                "test result: FAILED. 1 passed; 1 failed; 2 ignored; 0 measured; 0 filtered out; finished in 1.25s",
                Some(TestEvent::Summary(
                    TestCounts {
                        passed: 1,
                        failed: 1,
                        ignored: 2,
                    },
                    Some(Duration::from_millis(1_250)),
                )),
            ),
            ("test result: odd", None),
            ("error: 1 target failed:", Some(TestEvent::AllRan)),
            ("error: 12 targets failed:", Some(TestEvent::AllRan)),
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
        assert_eq!(event(&project(), &cut), None);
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
}
