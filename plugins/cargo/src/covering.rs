//! Finds out which tests run which lines. Cargo builds the tests with coverage
//! and only writes down how it would start their programs. Then each test runs by
//! itself, and its coverage tells which lines it ran.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet},
    env,
    ffi::OsStr,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::Duration,
};

use ignore::{DirEntry, WalkBuilder};
use retrowork_host::{
    files::{Files, TemporaryFolder},
    place::Place,
    task::{self, OutputLine, ProcessSpec, Stream},
    work::Cancellation,
};
use retrowork_projects::{
    CoveringNews, CoveringTest, Diagnostic, FindCoveringTests, Project, Scope, Severity,
    SourceLines, TestEvent,
};
use serde_json::Value;

use crate::{
    CargoSettings, Sources, Toolchain, compiler_diagnostic, coverage, quoted, settings,
    test_executable, without_install,
};

/// Takes the place of a program and writes down how it would start.
const RECORDER: &str =
    r#"d=$1; shift; printf '%s\0' "$PWD" "$@" > "$d/$$.run" && env -0 > "$d/$$.env""#;
/// How often the tests are built if sources change meanwhile.
const MAX_BUILDS: usize = 3;
/// How long a test may take, and a tool that reads its coverage.
const MAX_TIME: Duration = Duration::from_secs(120);
/// The most that one of them may write, in bytes.
const MAX_OUTPUT: usize = 64 << 20;
/// The largest source whose lines are looked at, in bytes.
const MAX_SOURCE: u64 = 2 << 20;
const STOPPED: &str = "This was stopped";

/// Finds out which tests run which lines of a package.
pub(crate) struct Covering<'a> {
    place: &'a Place,
    project: &'a Project,
    /// Has Cargo build the tests and start them.
    build: ProcessSpec,
    /// The Cargo setting for what starts the programs with tests.
    runner: String,
    /// Tells where the libraries of the compiler are. Its tools are beside them.
    libraries: ProcessSpec,
    /// A file of the package.
    file: &'a Path,
}

/// What Cargo tells while it builds the tests.
#[derive(Default)]
struct Log {
    /// The programs with tests.
    tests: Vec<(PathBuf, Scope)>,
    /// The other programs.
    others: BTreeSet<String>,
    /// Why the code does not compile.
    errors: Vec<Diagnostic>,
    /// What else is wrong.
    problem: Option<String>,
}

/// A program with tests, and how Cargo starts it.
struct Program {
    path: String,
    folder: PathBuf,
    environment: BTreeMap<String, String>,
    /// The variables that Cargo itself was started without.
    removed: Vec<String>,
    scope: Scope,
}

/// The tests that were built, and all that it takes to see what they run.
struct Built<'a> {
    place: &'a Place,
    programs: Vec<Program>,
    /// Other programs of the project, which tests can start.
    others: BTreeSet<String>,
    /// The sources whose lines are looked at, by their real paths.
    sources: BTreeMap<PathBuf, String>,
    /// The program that merges profiles, and the one that reads the result.
    merge: String,
    export: String,
    /// Where the tests write their profiles.
    space: PathBuf,
}

/// What Cargo does, if `line` tells that.
fn status(line: &str) -> Option<&str> {
    let line = line.trim();
    let doing = line.split(' ').next()?;
    let is_status = doing.starts_with(char::is_uppercase) && doing.ends_with("ing");
    // The folder of a package follows in parentheses. The programs with tests do
    // not run yet.
    (is_status && doing != "Running").then(|| line.split(" (").next().unwrap_or(line))
}

/// Tells how likely `test` runs the code of `file` by the modules that they share.
/// `main` is the first source of the target with the test.
fn nearness(test: &str, main: &Path, file: &Path) -> usize {
    let below = main
        .parent()
        .and_then(|folder| file.strip_prefix(folder).ok());
    let Some(below) = below else {
        return 0;
    };
    let path = below.with_extension("");
    let modules = path.iter().filter(|name| *name != "mod");
    let shared = (modules.zip(test.split("::"))).take_while(|(module, part)| module == part);
    1 + shared.count()
}

/// Runs a program and returns what it wrote.
fn ask(place: &Place, spec: &ProcessSpec, stop: &Cancellation) -> Result<String, String> {
    let answer = task::capture_with_cancel(place, spec, MAX_OUTPUT, MAX_TIME, stop)?;
    if answer.outcome.succeeded() {
        return Ok(answer.stdout);
    }
    let last = answer.stderr.lines().rfind(|line| !line.trim().is_empty());
    let reason = last.unwrap_or("it did not say why");
    Err(format!("{} failed: {reason}", spec.program))
}

impl Log {
    /// Takes in a line of Cargo. Returns what Cargo does, if the line tells that.
    fn read<'a>(
        &mut self,
        files: &Files,
        project: &Project,
        line: &'a OutputLine,
    ) -> Option<&'a str> {
        if line.stream == Stream::Stderr {
            if let Some(hint) = coverage::install_hint(&line.text) {
                self.problem = Some(hint);
            } else if self.problem.is_none() && line.text.starts_with("error") {
                self.problem = Some(line.text.clone());
            }
            return status(&line.text);
        }
        let message: Value = serde_json::from_str(&line.text).ok()?;
        match message["reason"].as_str()? {
            "compiler-artifact" => match test_executable(project, &message) {
                Some(TestEvent::Executable { path, scope }) => self.tests.push((path, scope)),
                _ => (self.others).extend(message["executable"].as_str().map(str::to_owned)),
            },
            "compiler-message" => {
                let sources = Sources::of(files, project);
                let problem = compiler_diagnostic(sources, &message["message"]);
                (self.errors).extend(problem.filter(|it| it.severity == Severity::Error));
            }
            _ => {}
        }
        None
    }

    /// Why the tests could not be built.
    fn failure(self) -> String {
        let Some(error) = self.errors.first() else {
            let problem = self
                .problem
                .unwrap_or_else(|| "Cargo did not say why".into());
            return format!("The tests could not be built: {problem}");
        };
        let place = error.location.as_ref().map_or_else(String::new, |place| {
            let file = place.file.file_name().unwrap_or_default();
            format!(" ({}:{})", file.display(), place.line)
        });
        format!("The code does not compile: {}{place}", error.message)
    }
}

impl Program {
    /// Reads what was written down into `file` about one of the programs in `tests`,
    /// which `build` had started.
    fn recorded(
        files: &Files,
        file: &Path,
        tests: &[(PathBuf, Scope)],
        build: &ProcessSpec,
    ) -> Option<Self> {
        // Each part ends with a zero byte.
        let read = |file: &Path| {
            let written = files.read(file).ok()?;
            let parts = written.split_inclusive(|byte| *byte == 0);
            Some(
                parts
                    .map(|part| part[..part.len() - 1].to_vec())
                    .collect::<Vec<_>>(),
            )
        };
        let started = read(file)?;
        let [folder, program, ..] = started.as_slice() else {
            return None;
        };
        let folder = PathBuf::from(OsStr::from_bytes(folder));
        let path = folder.join(OsStr::from_bytes(program));
        let (_, scope) = tests.iter().find(|(test, _)| *test == path)?;
        let variable = |entry: Vec<u8>| {
            let entry = String::from_utf8(entry).ok()?;
            let (name, value) = entry.split_once('=')?;
            Some((name.to_owned(), value.to_owned()))
        };
        let environment = read(&file.with_extension("env"))?;
        Some(Self {
            path: path.to_str()?.to_owned(),
            folder,
            environment: environment.into_iter().filter_map(variable).collect(),
            removed: build.env_remove.clone(),
            scope: scope.clone(),
        })
    }

    /// Starts the program with `arguments`. It writes down in `profile` what it ran.
    fn start(&self, arguments: &[&str], profile: &Path) -> ProcessSpec {
        let mut spec = ProcessSpec::new(&self.path, &self.folder).args(arguments.iter().copied());
        spec.env_remove.clone_from(&self.removed);
        spec.env.clone_from(&self.environment);
        let profile = profile.to_string_lossy().into_owned();
        spec.env.insert("LLVM_PROFILE_FILE".into(), profile);
        spec
    }

    /// The names of its tests, without those that are ignored. There are none if it
    /// has a test harness of its own, which does not answer in the same way.
    fn tests(&self, place: &Place, space: &Path, stop: &Cancellation) -> Vec<String> {
        let list = |options: &[&str]| -> Vec<String> {
            let arguments = [&["--list", "--format", "terse"][..], options].concat();
            let spec = self.start(&arguments, &space.join("list.profraw"));
            let listed = ask(place, &spec, stop).unwrap_or_default();
            let names = listed
                .lines()
                .filter_map(|line| line.strip_suffix(": test"));
            names.map(str::to_owned).collect()
        };
        let mut tests = list(&[]);
        if !tests.is_empty() {
            let ignored: HashSet<_> = list(&["--ignored"]).into_iter().collect();
            tests.retain(|name| !ignored.contains(name));
        }
        tests
    }
}

impl<'a> Covering<'a> {
    pub(crate) fn new(place: &'a Place, asked: &'a FindCoveringTests) -> Result<Self, String> {
        let project = &*asked.project;
        let settings = asked.build.as_ref().map(CargoSettings::of).transpose()?;
        let triple = settings::target_triple(&settings.unwrap_or_default(), &asked.facts)?;
        let mut build = asked.spec.clone();
        let report = ["--json", "--skip-functions"];
        let at = (build.args.windows(report.len())).position(|arguments| arguments == report);
        let at = at.ok_or("Coverage invocation is missing its JSON output option")?;
        let messages = ["--no-report", "--message-format=json"].map(str::to_owned);
        build.args.splice(at..at + report.len(), messages);
        let libraries = ProcessSpec::new("rustc", &project.root).args(["--print", "target-libdir"]);
        Ok(Self {
            place,
            project,
            build,
            runner: format!("target.{}.runner", quoted(&triple)),
            libraries: match Toolchain::from_facts(&asked.facts) {
                Some(toolchain) => toolchain.pin(libraries)?,
                None => without_install(libraries),
            },
            file: &asked.file,
        })
    }

    /// Builds the tests and runs each of them by itself.
    pub(crate) fn run(
        &self,
        stop: &Cancellation,
        tell: &(dyn Fn(CoveringNews) + Sync),
    ) -> Result<(), String> {
        let files = self.place.files();
        let space = TemporaryFolder::new(files, &env::temp_dir(), "retrowork-covering-")
            .map_err(|error| format!("Cannot create a folder for the coverage: {error}"))?;
        let built = self.build(space.path(), stop, tell)?;
        let mut tests: Vec<_> = (built.programs.iter())
            .flat_map(|program| {
                let names = program.tests(self.place, space.path(), stop);
                names.into_iter().map(move |name| (program, name))
            })
            .collect();
        if stop.is_cancelled() {
            return Err(STOPPED.into());
        }
        // The user is waiting for those of the file.
        tests.sort_by_cached_key(|(program, name)| {
            let main = self.main_source(&program.scope);
            Reverse(main.map_or(0, |main| nearness(name, main, self.file)))
        });
        tell(CoveringNews::Built {
            tests: tests.len(),
            sources: built.sources.clone().into_iter().collect(),
        });
        // The other half of the cores is for the user.
        let workers = thread::available_parallelism().map_or(1, |cores| cores.get().div_ceil(2));
        let next = AtomicUsize::new(0);
        thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let number = next.fetch_add(1, Ordering::Relaxed);
                        let Some((program, name)) = tests.get(number) else {
                            break;
                        };
                        let ran = built.run(program, name, number, stop);
                        if stop.is_cancelled() {
                            break;
                        }
                        tell(CoveringNews::Ran(ran));
                    }
                });
            }
        });
        if stop.is_cancelled() {
            return Err(STOPPED.into());
        }
        Ok(())
    }

    /// The first source of a target.
    fn main_source(&self, scope: &Scope) -> Option<&Path> {
        let Scope::Target { unit, target } = scope else {
            return None;
        };
        let mut targets = self.project.unit(unit)?.targets.iter();
        targets.find(|it| it.id == *target)?.source.as_deref()
    }

    /// Builds the tests, and once more if sources change meanwhile.
    fn build(
        &self,
        space: &Path,
        stop: &Cancellation,
        tell: &(dyn Fn(CoveringNews) + Sync),
    ) -> Result<Built<'a>, String> {
        let mut sources = self.sources();
        for number in 0..MAX_BUILDS {
            let records = space.join(format!("records-{number}"));
            (self.place.files().create_dir(&records))
                .map_err(|error| format!("Cannot create {}: {error}", records.display()))?;
            let log = self.build_once(&records, stop, tell)?;
            let before = std::mem::replace(&mut sources, self.sources());
            if before != sources {
                continue;
            }
            let programs = self.programs(&records, &log.tests)?;
            let chosen =
                |variable: &str| Some(programs.first()?.environment.get(variable)?.clone());
            let libraries = ask(self.place, &self.libraries, stop)?;
            let tools = Path::new(libraries.trim()).with_file_name("bin");
            let tool = |name: &str| tools.join(name).to_string_lossy().into_owned();
            return Ok(Built {
                place: self.place,
                // cargo-llvm-cov looks at the same variables.
                merge: chosen("LLVM_PROFDATA").unwrap_or_else(|| tool("llvm-profdata")),
                export: chosen("LLVM_COV").unwrap_or_else(|| tool("llvm-cov")),
                programs,
                others: log.others,
                sources,
                space: space.to_owned(),
            });
        }
        Err("The sources change while the tests are built".into())
    }

    /// Has Cargo build the tests and write down in `records` how it would start them.
    fn build_once(
        &self,
        records: &Path,
        stop: &Cancellation,
        tell: &(dyn Fn(CoveringNews) + Sync),
    ) -> Result<Log, String> {
        let records = records.to_string_lossy();
        let recorder = ["sh", "-c", RECORDER, "record", &records]
            .map(quoted)
            .join(",");
        let mut spec = self.build.clone();
        spec.args
            .push(format!("--config={}=[{recorder}]", self.runner));
        let mut log = Log::default();
        let outcome = task::follow(self.place, &spec, task::MAX_STDOUT_RECORD_BYTES, |line| {
            let files = self.place.files();
            if let Some(doing) = line.and_then(|line| log.read(files, self.project, line)) {
                tell(CoveringNews::Building(doing.to_owned()));
            }
            !stop.is_cancelled()
        })?;
        match outcome {
            _ if stop.is_cancelled() => Err(STOPPED.into()),
            outcome if outcome.succeeded() => Ok(log),
            _ => Err(log.failure()),
        }
    }

    /// The programs with tests that Cargo would have started, in the order of their
    /// targets.
    fn programs(&self, records: &Path, tests: &[(PathBuf, Scope)]) -> Result<Vec<Program>, String> {
        let files = self.place.files();
        let written = (files.read_dir(records)).map_err(|error| error.to_string())?;
        let mut programs: Vec<_> = (written.flatten())
            .map(|entry| records.join(entry.name))
            .filter(|path| path.extension().is_some_and(|extension| extension == "run"))
            .filter_map(|path| Program::recorded(files, &path, tests, &self.build))
            .collect();
        if programs.is_empty() && !tests.is_empty() {
            return Err(
                "Cargo does not start the tests as expected. Does its configuration set another \
                 target?"
                    .into(),
            );
        }
        let position = |program: &Program| {
            let Scope::Target { unit, target } = &program.scope else {
                return None;
            };
            let mut targets = (self.project.units.iter()).flat_map(|unit| {
                unit.targets
                    .iter()
                    .map(move |target| (&unit.id, &target.id))
            });
            targets.position(|place| place == (unit, target))
        };
        programs.sort_by_cached_key(position);
        Ok(programs)
    }

    /// The sources of the package, by their real paths.
    fn sources(&self) -> BTreeMap<PathBuf, String> {
        let files = self.place.files();
        let unit = self.project.unit_of(self.file);
        let Some(folder) = unit.and_then(|unit| unit.manifest.parent()) else {
            return BTreeMap::new();
        };
        // Folders that tools build into have this file.
        let built = {
            let files = Files::clone(files);
            move |entry: &DirEntry| files.exists(&entry.path().join("CACHEDIR.TAG"))
        };
        let found = (WalkBuilder::new(folder))
            .filter_entry(move |entry| !built(entry))
            .build();
        (found.flatten().map(DirEntry::into_path))
            .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
            // Another package can be in a folder below.
            .filter(|path| self.project.unit_of(path) == unit)
            .filter_map(|path| {
                let text = files.read_to_string_up_to(&path, MAX_SOURCE).ok()?;
                Some((files.canonicalize(&path).ok()?, text))
            })
            .collect()
    }
}

impl Built<'_> {
    /// Runs one test by itself. No other one has the same `number`.
    fn run(
        &self,
        program: &Program,
        name: &str,
        number: usize,
        stop: &Cancellation,
    ) -> CoveringTest {
        let files = self.place.files();
        let folder = self.space.join(number.to_string());
        let mut passed = false;
        let mut lines = || {
            (files.create_dir(&folder)).map_err(|error| error.to_string())?;
            // Each program that the test starts writes a file of its own.
            let spec = program.start(&["--exact", name], &folder.join("%p.profraw"));
            let ran = task::capture_with_cancel(self.place, &spec, MAX_OUTPUT, MAX_TIME, stop)?;
            passed = ran.outcome.succeeded();
            self.lines(program, &folder, stop)
        };
        let lines = lines();
        // The profiles are large. A folder that stays is deleted with the others.
        let _ = files.remove_dir_all(&folder);
        CoveringTest {
            name: name.to_owned(),
            scope: program.scope.clone(),
            passed,
            lines,
        }
    }

    /// Reads which lines were run from the profiles that a test left in `folder`.
    fn lines(
        &self,
        program: &Program,
        folder: &Path,
        stop: &Cancellation,
    ) -> Result<Vec<SourceLines>, String> {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let profiles = (self.place.files().read_dir(folder)).map_err(|error| error.to_string())?;
        let profiles: Vec<_> = (profiles.flatten())
            .map(|entry| text(&folder.join(entry.name)))
            .collect();
        if profiles.is_empty() {
            return Err("it ended without telling what it ran".into());
        }
        let merged = text(&folder.join("merged"));
        let merge = ProcessSpec::new(&self.merge, folder)
            .args(["merge", "-sparse", "-o", &merged])
            .args(&profiles);
        ask(self.place, &merge, stop)?;
        let mut export = ProcessSpec::new(&self.export, folder)
            .args([
                "export",
                "-format=text",
                "-skip-functions",
                "-skip-expansions",
            ])
            .args([format!("-instr-profile={merged}"), program.path.clone()]);
        if profiles.len() > 1 {
            // The test started other programs, which can have more of the lines.
            let others = self.others.iter().flat_map(|other| ["-object", other]);
            export = export.args(others);
        }
        let export = export.args(self.sources.keys().map(|path| text(path)));
        let mut lines = coverage::lines_run(&ask(self.place, &export, stop)?)?;
        lines.retain(|(path, runs)| !runs.is_empty() && self.sources.contains_key(path));
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_that_share_the_modules_of_a_file_are_near() {
        let near =
            |test: &str, main: &str, file: &str| nearness(test, Path::new(main), Path::new(file));
        let of_coins = |test: &str| near(test, "/shop/src/lib.rs", "/shop/src/till/coins.rs");
        assert_eq!(of_coins("till::coins::tests::few"), 3);
        assert_eq!(of_coins("till::tests::opens"), 2);
        assert_eq!(of_coins("tests::all"), 1);
        let test = "till::tests::opens";
        assert_eq!(near(test, "/shop/src/lib.rs", "/shop/src/till/mod.rs"), 2);
        assert_eq!(near(test, "/shop/src/lib.rs", "/shop/src/lib.rs"), 1);
        assert_eq!(near(test, "/shop/tests/all.rs", "/shop/src/lib.rs"), 0);
    }

    #[test]
    fn only_what_cargo_does_is_told_while_it_builds() {
        let doing = "   Compiling core v0.1.0 (/work/core)";
        assert_eq!(status(doing), Some("Compiling core v0.1.0"));
        let waiting = "    Blocking waiting for file lock on build directory";
        assert_eq!(status(waiting), Some(waiting.trim()));
        for other in [
            "",
            "warning: unused variable: `a`",
            "    Finished `test` profile in 0.1s",
            "     Running unittests src/lib.rs (target/debug/deps/core-1)",
        ] {
            assert_eq!(status(other), None);
        }
    }
}
