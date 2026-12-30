//! Reads the line information produced by cargo-llvm-cov's LLVM JSON export.

use std::{
    env,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::{Files, TemporaryFolder},
    task::ProcessSpec,
};
use retrowork_platform::{MAX_GUTTER_SNAPSHOT_MARKS, document_file::identity};
use retrowork_projects::{
    BuildConfiguration, CoverageCounts, CoverageFile, CoverageRead, CoverageReport, Project,
    SourceLines,
};
use serde::Deserialize;

use crate::CargoSettings;

const MAX_REPORT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REPORT_LINES: usize = 500_000;
const MAX_FILES: usize = 10_000;

/// The options of an invocation that writes the report.
const REPORT: [&str; 2] = ["--json", "--skip-functions"];

/// Whether the Cargo arguments `arguments` write a coverage report.
pub(super) fn has_report(arguments: &[String]) -> bool {
    report_position(arguments).is_some()
}

/// Makes `arguments` run without a coverage report, if they write one.
pub(super) fn leave_out_report(arguments: &mut Vec<String>) {
    if let Some(at) = report_position(arguments) {
        arguments.splice(at..at + REPORT.len(), ["--no-report".to_owned()]);
    }
}

fn report_position(arguments: &[String]) -> Option<usize> {
    (arguments.windows(REPORT.len())).position(|options| options == REPORT)
}

/// Settings which could replace the report, change its labelled scope, or
/// allow publication even though the tests failed belong to the IDE.
pub(super) fn check_options(arguments: &[String]) -> Result<(), String> {
    let reserved = [
        "--all",
        "--workspace",
        "--manifest-path",
        "--package",
        "--exclude",
        "--exclude-from-test",
        "--exclude-from-report",
        "--dep-coverage",
        "--lib",
        "--bin",
        "--bins",
        "--example",
        "--examples",
        "--test",
        "--tests",
        "--bench",
        "--benches",
        "--all-targets",
        "--doc",
        "--json",
        "--lcov",
        "--cobertura",
        "--codecov",
        "--text",
        "--html",
        "--open",
        "--output-path",
        "--output-dir",
        "--summary-only",
        "--no-report",
        "--no-run",
        "--no-clean",
        "--ignore-run-fail",
        "--skip-functions",
        "--remap-path-prefix",
    ];
    for argument in arguments {
        let option = argument.split('=').next().unwrap_or_default();
        let short_selector = option
            .strip_prefix('-')
            .filter(|flags| !flags.starts_with('-'))
            .is_some_and(|flags| {
                matches!(
                    flags.chars().find(|flag| "mpFjZ".contains(*flag)),
                    Some('m' | 'p')
                )
            });
        if reserved.contains(&option) || short_selector {
            return Err(format!(
                "Remove {option} from extra Cargo arguments for Test with Coverage"
            ));
        }
    }
    Ok(())
}

pub(super) fn install_hint(line: &str) -> Option<String> {
    let line = line.trim();
    if line.starts_with("error: no such command: `llvm-cov`") {
        Some("cargo-llvm-cov is missing. Run `cargo install cargo-llvm-cov --locked --version '^0.9'`.".into())
    } else if line.starts_with("error: failed to find llvm-tools-preview") {
        if line.contains("rustup component add") {
            Some(line.to_owned())
        } else {
            Some(format!(
                "{line}. For a rustup toolchain, run `rustup component add llvm-tools-preview`."
            ))
        }
    } else {
        None
    }
}

pub(super) fn prepare(
    files: &Files,
    project: &Project,
    build: Option<&BuildConfiguration>,
    spec: &mut ProcessSpec,
) -> Result<CoverageRead, String> {
    let settings = build
        .map(CargoSettings::of)
        .transpose()?
        .unwrap_or_default();
    let mut features = vec![if settings.no_default_features {
        "no default features"
    } else {
        "default features enabled"
    }];
    if settings.all_features {
        features.push("all features");
    }
    // Tests can need more features than the build configuration has.
    let options = spec.args.iter().take_while(|argument| *argument != "--");
    let enabled = options.filter_map(|option| option.strip_prefix("--features="));
    features.extend(enabled.flat_map(|enabled| enabled.split(',')));
    let features = features.join(", ");
    let private = TemporaryFolder::new(files, &env::temp_dir(), "retrowork-coverage-")
        .map_err(|error| format!("Cannot create a private coverage report directory: {error}"))?;
    let path = private.path().join("coverage.json");
    let output = path
        .to_str()
        .ok_or("Coverage report path is not UTF-8")?
        .to_owned();
    // The pinned invocation can have a rustup and env prefix before Cargo.
    let position = spec
        .args
        .iter()
        .position(|argument| argument == "--json")
        .ok_or("Coverage invocation is missing its JSON output option")?;
    spec.args
        .splice(position..position, ["--output-path".into(), output]);
    let root = project.root.clone();
    Ok(Box::new(move |files| {
        let _private = private;
        let file =
            (files.open(&path)).map_err(|error| format!("Cannot open coverage report: {error}"))?;
        let size = file
            .metadata()
            .map_err(|error| format!("Cannot inspect coverage report: {error}"))?
            .size;
        if size > MAX_REPORT_BYTES {
            return Err("Coverage report exceeds 64 MiB".into());
        }
        let report = BufReader::new(file.take(MAX_REPORT_BYTES + 1));
        read(files, report, &root, features)
    }))
}

#[derive(Deserialize)]
struct Export {
    #[serde(rename = "type")]
    kind: String,
    version: String,
    data: Vec<ExportData>,
}

#[derive(Deserialize)]
struct ExportData {
    files: Vec<ExportFile>,
    totals: Summary,
}

#[derive(Deserialize)]
struct ExportFile {
    filename: PathBuf,
    segments: Vec<Segment>,
    summary: Summary,
}

#[derive(Deserialize)]
struct Summary {
    lines: CoverageCounts,
}

#[derive(Clone, Copy, Deserialize)]
struct Segment(usize, usize, u64, bool, bool, bool);

impl Segment {
    fn starts_region(self) -> bool {
        self.3 && self.4 && !self.5
    }
}

/// Reads what an export says about lines, which are counted from zero and joined
/// to runs.
pub(super) fn lines_run(export: &str) -> Result<Vec<SourceLines>, String> {
    (parse(export.as_bytes())?.files.into_iter())
        .map(|file| {
            let measured = measured_lines(&file.segments, MAX_REPORT_LINES)?;
            let runs = measured
                .chunk_by(|above, below| (above.0 + 1, above.1) == *below)
                .map(|run| (run[0].0 - 1..run[run.len() - 1].0, run[0].1));
            Ok((file.filename, runs.collect()))
        })
        .collect()
}

fn parse(input: impl Read) -> Result<ExportData, String> {
    let export: Export = serde_json::from_reader(input)
        .map_err(|error| format!("Cannot read coverage JSON: {error}"))?;
    let supported_version =
        semver::Version::parse(&export.version).is_ok_and(|version| matches!(version.major, 2 | 3));
    if export.kind != "llvm.coverage.json.export" || !supported_version {
        return Err(format!(
            "Unsupported coverage export version {}",
            export.version
        ));
    }
    let [data]: [ExportData; 1] = export
        .data
        .try_into()
        .map_err(|_| "Expected one LLVM coverage export")?;
    if data.files.len() > MAX_FILES {
        return Err("Coverage report exceeds 10,000 files".into());
    }
    Ok(data)
}

fn read(
    files: &Files,
    input: impl Read,
    root: &Path,
    features: String,
) -> Result<CoverageReport, String> {
    let data = parse(input)?;
    let mut measured = Vec::with_capacity(data.files.len());
    let mut remaining = MAX_REPORT_LINES;
    for file in data.files {
        if file.filename.as_os_str().is_empty() {
            return Err("Coverage report contains an empty source path".into());
        }
        let lines = measured_lines(&file.segments, remaining.min(MAX_GUTTER_SNAPSHOT_MARKS))?;
        remaining -= lines.len();
        measured.push(CoverageFile {
            path: identity(files, &root.join(file.filename)),
            lines,
            counts: file.summary.lines,
        });
    }
    measured.sort_unstable_by(|left, right| left.path.cmp(&right.path));
    if measured.windows(2).any(|pair| pair[0].path == pair[1].path) {
        return Err("Coverage report contains duplicate source paths".into());
    }
    Ok(CoverageReport {
        features,
        files: measured,
        totals: data.totals.lines,
    })
}

/// The export records ordered transitions between counted and skipped regions.
/// A line can inherit a count from a preceding line or begin a counted region.
/// A region entry on the same line can cover it even when another entry did not run.
fn measured_lines(segments: &[Segment], limit: usize) -> Result<Vec<(usize, bool)>, String> {
    if segments.iter().any(|segment| segment.0 == 0)
        || segments
            .windows(2)
            .any(|pair| (pair[0].0, pair[0].1) > (pair[1].0, pair[1].1))
    {
        return Err("Coverage report contains unordered or invalid source positions".into());
    }
    let mut measured = Vec::new();
    let mut previous: Option<Segment> = None;
    for row in segments.chunk_by(|left, right| left.0 == right.0) {
        let first = row[0];
        if let Some(previous) = previous.filter(|segment| segment.3) {
            append(
                &mut measured,
                previous.0 + 1..first.0,
                previous.2 > 0,
                limit,
            )?;
        }
        let starts_skipped = !first.3 && first.4;
        let inherits_count = previous.is_some_and(|segment| segment.3) && !starts_skipped;
        if inherits_count || row.iter().any(|segment| segment.3 && segment.4) {
            let covered = previous.is_some_and(|segment| segment.2 > 0)
                || row
                    .iter()
                    .any(|segment| segment.starts_region() && segment.2 > 0);
            append(&mut measured, std::iter::once(first.0), covered, limit)?;
        }
        previous = row.last().copied();
    }
    Ok(measured)
}

fn append(
    measured: &mut Vec<(usize, bool)>,
    lines: impl ExactSizeIterator<Item = usize>,
    covered: bool,
    limit: usize,
) -> Result<(), String> {
    if lines.len() > limit - measured.len() {
        return Err("Coverage report exceeds the supported number of measured lines".into());
    }
    measured.extend(lines.map(|line| (line, covered)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use retrowork_platform::here;

    use super::*;

    fn read_export(export: &[u8], root: &Path) -> Result<CoverageReport, String> {
        read(here().files(), export, root, "defaults".into())
    }

    #[test]
    fn coverage_json_distinguishes_counted_regions_and_skipped_lines() {
        let root = Path::new("/example/workspace");
        let export = r#"{
            "type":"llvm.coverage.json.export","version":"3.1.0","data":[{"files":[
                {"filename":"src/lib.rs","summary":{"lines":{"count":7,"covered":4}},"segments":[
                    [2,1,1,true,true,false],
                    [4,1,0,false,true,false],
                    [5,1,0,true,true,false],
                    [6,4,1,true,true,false],
                    [6,8,0,true,false,false],
                    [8,2,0,false,false,false]
                ]},
                {"filename":"src/unused.rs","summary":{"lines":{"count":0,"covered":0}},"segments":[]}
            ],"totals":{"lines":{"count":8,"covered":5}}}]
        }"#;
        let report = read_export(export.as_bytes(), root).unwrap();
        assert_eq!(report.features, "defaults");
        assert_eq!(report.files[0].path, root.join("src/lib.rs"));
        assert_eq!(
            report.files[0].counts,
            CoverageCounts {
                count: 7,
                covered: 4
            }
        );
        assert_eq!(
            report.totals,
            CoverageCounts {
                count: 8,
                covered: 5
            }
        );
        assert_eq!(
            report.files[0].lines,
            [
                (2, true),
                (3, true),
                (5, false),
                (6, true),
                (7, false),
                (8, false)
            ]
        );
        assert!(report.files[1].lines.is_empty());
        let runs = [(1..3, true), (4..5, false), (5..6, true), (6..8, false)];
        let lines = lines_run(export).unwrap();
        assert_eq!(lines[0], ("src/lib.rs".into(), runs.into()));
        assert_eq!(lines[1], ("src/unused.rs".into(), Vec::new()));
    }

    #[test]
    fn invalid_or_excessive_regions_do_not_produce_a_partial_report() {
        assert!(read_export(b"{\"version\":", Path::new("/")).is_err());
        assert!(measured_lines(&[Segment(0, 1, 1, true, true, false)], 1).is_err());
        assert!(
            measured_lines(
                &[
                    Segment(3, 1, 1, true, true, false),
                    Segment(2, 1, 0, false, false, false)
                ],
                10,
            )
            .is_err()
        );
        assert!(
            measured_lines(
                &[
                    Segment(1, 1, 1, true, true, false),
                    Segment(usize::MAX, 1, 0, false, false, false)
                ],
                10,
            )
            .is_err()
        );
    }

    #[test]
    fn coverage_options_cannot_bypass_test_exit_or_replace_report_and_scope() {
        for option in [
            "--ignore-run-fail",
            "--output-path=other.json",
            "--no-clean",
            "-qpmetrics",
            "-m",
            "-qm../other/Cargo.toml",
            "--manifest-path=../other/Cargo.toml",
        ] {
            assert!(check_options(&[option.into()]).is_err());
        }
        assert!(check_options(&["--offline".into(), "-j2".into()]).is_ok());
    }

    #[test]
    fn missing_tools_name_the_exact_install_actions() {
        let hint = install_hint("error: no such command: `llvm-cov`").unwrap();
        assert!(hint.contains("cargo install cargo-llvm-cov --locked --version '^0.9'"));
        let pinned = "error: failed to find llvm-tools-preview, please install it with `rustup component add llvm-tools-preview --toolchain stable-x86_64-unknown-linux-gnu`";
        assert_eq!(install_hint(pinned).as_deref(), Some(pinned));
        assert!(
            install_hint("error: failed to find llvm-tools-preview")
                .unwrap()
                .contains("rustup component add llvm-tools-preview")
        );
        assert_eq!(install_hint("error: could not compile the tests"), None);
    }
}
