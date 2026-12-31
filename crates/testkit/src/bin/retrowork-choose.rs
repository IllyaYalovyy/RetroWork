//! Chooses the tests that a change can break.
//!
//! Usage: `retrowork-choose (--unknown | [<PATH>]...)`
//!
//! Each path names a file, relative to the workspace, that differs from main.
//! With `--unknown` nobody can tell which files do. The folder of a package, what
//! depends on it and the packages that each UI test names decide what is chosen.
//! Everything is chosen for a file that belongs to no package, and when no file
//! differs.
//!
//! Standard output has a line for each choice: `changed <PACKAGE>` for the packages
//! whose own tests run, `dependent <PACKAGE>` for those that use them,
//! `headless <FILTER>` with a filter of `cargo nextest`, and `native <SCENARIO>`.
//! Standard error says the same to people, with the reasons. The tests of the test
//! kit itself are not named: they always run.
//!
//! Exit status: 0, or 1 when the choice cannot be made, such as when a UI test
//! names a package that does not exist.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::{Command, ExitCode},
};

use retrowork_testkit::scenarios::{self, HEADLESS, HEADLESS_TESTS, IN_EVERY_SCENARIO, NATIVE};
use serde_json::Value;

const TESTKIT: &str = "retrowork-testkit";
const SUITE: &str = "crates/testkit/tests/headless";

/// Files that no test reads, apart from the source rules, which always run.
const WITHOUT_TESTS: &[&str] = &[".gitignore", "AGENTS.md", "LICENSE", "README.md"];

/// The scripts that only an installation runs.
const INSTALLATION: &[&str] = &["scripts/build-helpers.sh", "scripts/install.sh"];

/// Sources of the helper that the application is built with as well.
const SHARED_SOURCES: &str = "apps/helper/sources.rs";

/// Sources in the tests of a plugin, with the other package whose tests are built from
/// them as well.
const SHARED_TESTS: &[(&str, &str)] = &[("plugins/projects/tests/fake/", "retrowork-git")];

/// A package of the workspace.
struct Package {
    name: String,
    /// Relative to the workspace.
    folder: String,
    /// The names of all its dependencies, also those of its tests.
    dependencies: BTreeSet<String>,
}

/// What the changed files mean for the tests.
#[derive(Default)]
struct Change {
    /// Packages whose tests run, by name, with one changed file each.
    packages: BTreeMap<String, String>,
    /// Those of them of which more than their own tests changed.
    used: BTreeSet<String>,
    /// UI tests that changed themselves: scenarios by name, or modules of the suite.
    ui_tests: BTreeSet<String>,
    /// Why every UI test runs.
    all_ui: Option<String>,
    /// Why the tests of every package run.
    all_packages: Option<String>,
    /// Why the installed application is checked.
    installation: Option<String>,
}

fn main() -> ExitCode {
    let paths: Vec<String> = std::env::args().skip(1).collect();
    match choose(&paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("retrowork-choose: {message}");
            ExitCode::FAILURE
        }
    }
}

fn choose(paths: &[String]) -> Result<(), String> {
    let packages = packages()?;
    let modules = suite_modules()?;
    check_names(&packages, &modules)?;

    let mut change = Change::default();
    match paths {
        [flag] if flag == "--unknown" => {
            let reason = "nobody can tell what changed since main".to_owned();
            change.installation = Some(reason.clone());
            change.everything(reason);
        }
        [] => change.everything("nothing differs from main".to_owned()),
        paths => {
            for path in paths {
                change.add(path, &packages);
            }
        }
    }
    let everywhere = |name: &&String| IN_EVERY_SCENARIO.contains(&name.as_str());
    if let Some(name) = change.used.iter().find(everywhere) {
        change
            .all_ui
            .get_or_insert(format!("all go through {name}, which changed"));
    }
    if let Some(name) = change.used.iter().find(|name| !is_named(name)) {
        change
            .all_ui
            .get_or_insert(format!("none of them names {name}, which changed"));
    }

    print_packages(&change, &packages);
    print_ui_tests(&change, &modules);
    Ok(())
}

impl Change {
    fn everything(&mut self, reason: String) {
        self.all_ui.get_or_insert(reason.clone());
        self.all_packages.get_or_insert(reason);
    }

    /// Adds what the changed file at `path` can break.
    fn add(&mut self, path: &str, packages: &[Package]) {
        let manifest = path.ends_with("Cargo.toml") || path.ends_with("Cargo.lock");
        let installed = INSTALLATION.contains(&path)
            || path.starts_with("apps/")
            || (manifest && !path.starts_with("fixtures/"));
        if installed {
            self.installation.get_or_insert(format!("{path} changed"));
        }
        if INSTALLATION.contains(&path)
            || WITHOUT_TESTS.contains(&path)
            || path.starts_with("docs/")
            || path.starts_with("perf/")
        {
            return;
        }
        let owner = packages.iter().find(|package| {
            path.strip_prefix(&package.folder)
                .is_some_and(|rest| rest.starts_with('/'))
        });
        match owner {
            None => self.everything(format!("{path} belongs to no package")),
            Some(owner) if owner.name == TESTKIT && manifest => {
                self.everything(format!("{path} changed"));
            }
            Some(owner) if owner.name == TESTKIT => self.add_ui_test(path),
            Some(owner) => {
                self.add_package(&owner.name, path);
                // Apart from `SHARED_TESTS`, the tests of a plugin use no sources in the
                // tests of another package.
                let tests = format!("{}/tests/", owner.folder);
                if !path.starts_with("plugins/") || !path.starts_with(&tests) {
                    self.used.insert(owner.name.clone());
                }
                for (_, user) in
                    (SHARED_TESTS.iter()).filter(|(shared, _)| path.starts_with(shared))
                {
                    self.add_package(user, path);
                }
                if path == SHARED_SOURCES {
                    self.add_package("retrowork-demo", path);
                    self.used.insert("retrowork-demo".to_owned());
                }
            }
        }
    }

    fn add_package(&mut self, name: &str, path: &str) {
        (self.packages.entry(name.to_owned())).or_insert_with(|| path.to_owned());
    }

    /// Adds what a changed file of the test kit can break.
    fn add_ui_test(&mut self, path: &str) {
        let module = path
            .strip_prefix(SUITE)
            .and_then(|rest| rest.strip_prefix('/')?.split('/').next())
            .map(|module| module.strip_suffix(".rs").unwrap_or(module))
            .filter(|module| !matches!(*module, "main" | "window"));
        let scenario = scenarios::declared_in(path);
        if path == "crates/testkit/tests/source_rules.rs" {
            // It runs for every change.
        } else if path.starts_with("crates/testkit/src/bin/retrowork-e2e/packaging") {
            self.installation.get_or_insert(format!("{path} changed"));
        } else if let Some(name) = module.or(scenario) {
            self.ui_tests.insert(name.to_owned());
        } else {
            self.all_ui
                .get_or_insert(format!("{path} changed, which they share"));
        }
    }

    /// Why the UI test `name`, which checks `crates`, is chosen.
    fn ui_reason(&self, name: &str, crates: &[&str]) -> Option<String> {
        self.all_ui
            .clone()
            .or_else(|| self.own_reason(name, crates))
    }

    /// Why this UI test is chosen even when others are not.
    fn own_reason(&self, name: &str, crates: &[&str]) -> Option<String> {
        if self.ui_tests.contains(name) {
            return Some("they changed themselves".to_owned());
        }
        let changed: Vec<&str> = (crates.iter().copied())
            .filter(|name| self.used.contains(*name))
            .collect();
        (!changed.is_empty()).then(|| format!("they check {}", changed.join(", ")))
    }
}

/// Chooses the packages whose tests run.
fn print_packages(change: &Change, packages: &[Package]) {
    let mut reached = change.used.clone();
    loop {
        let before = reached.len();
        for package in packages {
            if !package.dependencies.is_disjoint(&reached) {
                reached.insert(package.name.clone());
            }
        }
        if reached.len() == before {
            break;
        }
    }
    eprintln!("Packages that changed:");
    for (name, path) in &change.packages {
        eprintln!("  {name}, such as {path}");
        println!("changed {name}");
    }
    if change.packages.is_empty() {
        eprintln!("  none");
    }
    let others: Vec<&str> = (packages.iter())
        .map(|package| package.name.as_str())
        .filter(|name| *name != TESTKIT && !change.packages.contains_key(*name))
        .filter(|name| change.all_packages.is_some() || reached.contains(*name))
        .collect();
    match &change.all_packages {
        Some(reason) => eprintln!("All other packages, because {reason}:"),
        None => eprintln!("Packages that depend on them ({}):", others.len()),
    }
    eprintln!("  {}", listed(&others));
    for name in others {
        println!("dependent {name}");
    }
}

/// Chooses the UI tests. `modules` are those of the headless suite with tests of
/// their own.
fn print_ui_tests(change: &Change, modules: &[String]) {
    let mut chosen = Reasons::new();
    let mut filters = Vec::new();
    let mut headless = |name: &str, crates: &[&str], filter: String| {
        if let Some(reason) = change.ui_reason(name, crates) {
            chosen.entry(reason).or_default().push(name.to_owned());
            filters.push(filter);
        }
    };
    for scenario in HEADLESS {
        let test = scenario.name.replace('-', "_");
        headless(scenario.name, scenario.crates, format!("test(={test})"));
    }
    for module in modules {
        let known = HEADLESS_TESTS.iter().find(|tests| tests.module == module);
        // Nobody can tell what tests check that the registry does not have.
        let crates = known.map_or_else(
            || change.used.iter().map(String::as_str).collect(),
            |tests| tests.crates.to_vec(),
        );
        headless(module, &crates, format!("test(/^{module}::/)"));
    }
    print_reasons("Headless UI tests", &chosen);
    if filters.is_empty() {
        filters.push("none()".to_owned());
    }
    println!("headless {}", filters.join(" | "));

    let mut chosen = Reasons::new();
    for scenario in NATIVE {
        let reason = if scenario.is_installed() {
            (change.own_reason(scenario.name, scenario.crates))
                .or_else(|| change.installation.clone())
        } else {
            change.ui_reason(scenario.name, scenario.crates)
        };
        if let Some(reason) = reason {
            let names = chosen.entry(reason).or_default();
            names.push(scenario.name.to_owned());
            println!("native {}", scenario.name);
        }
    }
    print_reasons("Native UI scenarios", &chosen);
}

/// Names of UI tests by the reason why they are chosen.
type Reasons = BTreeMap<String, Vec<String>>;

fn print_reasons(what: &str, chosen: &Reasons) {
    eprintln!("{what}:");
    for (reason, names) in chosen {
        eprintln!("  because {reason}: {}", names.join(", "));
    }
    if chosen.is_empty() {
        eprintln!("  none");
    }
}

fn listed(names: &[&str]) -> String {
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(", ")
    }
}

/// The packages that UI tests name.
fn names_in_ui_tests() -> impl Iterator<Item = &'static str> {
    let headless = HEADLESS.iter().flat_map(|scenario| scenario.crates);
    let modules = HEADLESS_TESTS.iter().flat_map(|tests| tests.crates);
    let native = NATIVE.iter().flat_map(|scenario| scenario.crates);
    headless.chain(modules).chain(native).copied()
}

/// Whether a UI test names the package, or all go through it.
fn is_named(package: &str) -> bool {
    IN_EVERY_SCENARIO.contains(&package) || names_in_ui_tests().any(|name| name == package)
}

/// Refuses names in the registry that nothing has, which would choose too little.
fn check_names(packages: &[Package], modules: &[String]) -> Result<(), String> {
    let exists = |name: &str| packages.iter().any(|package| package.name == name);
    let mut names = names_in_ui_tests().chain(IN_EVERY_SCENARIO.iter().copied());
    if let Some(name) = names.find(|name| !exists(name)) {
        return Err(format!(
            "a UI test names the package {name}, which does not exist"
        ));
    }
    let missing = |tests: &&scenarios::HeadlessTests| !modules.iter().any(|m| m == tests.module);
    match HEADLESS_TESTS.iter().find(missing) {
        Some(tests) => Err(format!("{SUITE} has no module {}", tests.module)),
        None => Ok(()),
    }
}

/// The modules of the headless suite that hold tests of their own.
fn suite_modules() -> Result<Vec<String>, String> {
    let entries = fs::read_dir(SUITE).map_err(|error| format!("{SUITE}: {error}"))?;
    let mut modules = Vec::new();
    for entry in entries {
        let path = entry.map_err(|error| format!("{SUITE}: {error}"))?.path();
        let name = path.file_stem().and_then(|name| name.to_str());
        modules.extend(
            name.filter(|name| !matches!(*name, "main" | "window"))
                .map(str::to_owned),
        );
    }
    modules.sort();
    Ok(modules)
}

/// Asks Cargo for the packages of the workspace.
fn packages() -> Result<Vec<Package>, String> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version=1", "--locked"])
        .output()
        .map_err(|error| format!("cannot run cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let metadata: Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let root = Path::new(text(&metadata["workspace_root"])?);
    (metadata["packages"].as_array().into_iter().flatten())
        .map(|package| {
            let manifest = Path::new(text(&package["manifest_path"])?);
            let folder = (manifest.parent())
                .and_then(|folder| folder.strip_prefix(root).ok()?.to_str())
                .ok_or_else(|| format!("{} is outside the workspace", manifest.display()))?;
            let dependencies = package["dependencies"].as_array().into_iter().flatten();
            Ok(Package {
                name: text(&package["name"])?.to_owned(),
                folder: folder.to_owned(),
                dependencies: dependencies
                    .map(|dependency| text(&dependency["name"]).map(str::to_owned))
                    .collect::<Result<_, String>>()?,
            })
        })
        .collect()
}

fn text(value: &Value) -> Result<&str, String> {
    value
        .as_str()
        .ok_or_else(|| "cargo metadata has an unknown form".to_owned())
}
