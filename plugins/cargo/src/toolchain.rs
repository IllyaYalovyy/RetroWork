//! Resolves Rust tools without installing toolchains or components.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::Files,
    place::Place,
    task::{ProcessSpec, shell_word},
    work::Cancellation,
};
use retrowork_platform::document_file::identity;
use retrowork_projects::Tools;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{COLOR, MESSAGE_FORMAT, ask_shortly};

const COMPONENTS: [(&str, &str); 5] = [
    ("cargo", "bin/cargo"),
    ("rust-analyzer", "bin/rust-analyzer"),
    ("rust-src", "lib/rustlib/src/rust/library/Cargo.toml"),
    ("rustfmt", "bin/rustfmt"),
    ("clippy", "bin/cargo-clippy"),
];

const PROGRAMS: [&str; 7] = [
    "rustc",
    "cargo",
    "rust-analyzer",
    "rustfmt",
    "cargo-clippy",
    "clippy-driver",
    "rustdoc",
];
const RUST_SOURCE: &str = "lib/rustlib/src/rust/library";

/// The selection at the workspace root and the installed tools it provides.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Toolchain {
    name: Option<String>,
    reason: String,
    version: Option<String>,
    rustup: Option<PathBuf>,
    home: Option<PathBuf>,
    sysroot: Option<PathBuf>,
    custom: bool,
    missing: Vec<String>,
    path_inputs: Vec<PathBuf>,
    path_tools: BTreeMap<String, PathBuf>,
    /// The folder of Cargo's cache and settings, if the user has chosen one.
    cargo_home: Option<String>,
    error: Option<String>,
}

impl Toolchain {
    /// Inspects the workspace toolchain before a project is open.
    pub fn probe(place: &Place, root: &Path, cancellation: &Cancellation) -> Self {
        let mut query = |spec: &ProcessSpec| ask_shortly(place, spec, cancellation);
        inspect(root, &mut Tools::new(place.files(), &mut query)).0
    }

    /// Reads the toolchain recorded by the Cargo provider.
    pub fn from_facts(facts: &Value) -> Option<Self> {
        serde_json::from_value(facts.get("toolchain")?.clone()).ok()
    }

    /// The selected toolchain, compiler version and selection reason.
    pub fn summary(&self) -> String {
        let name = self.name.as_deref().unwrap_or(if self.rustup.is_some() {
            "Unknown"
        } else {
            "PATH"
        });
        let version = self
            .version
            .as_deref()
            .unwrap_or("rustc version unavailable");
        format!("{name} · {version} · {}", self.reason)
    }

    /// Describes each missing tool and its manual recovery.
    pub fn problems(&self) -> Vec<String> {
        self.error
            .iter()
            .cloned()
            .chain(self.rustup.is_none().then(|| {
                "rustup is missing from PATH. Install rustup from https://rustup.rs/ to manage Rust components.".into()
            }))
            .chain(self.missing.iter().map(|name| self.missing_message(name)))
            .collect()
    }

    fn missing_message(&self, name: &str) -> String {
        match &self.name {
            Some(toolchain) if self.custom => {
                format!(
                    "{name} is missing from custom toolchain {toolchain}. Add it to that toolchain's installation."
                )
            }
            Some(toolchain) => format!(
                "{name} is missing. Run `rustup component add {name} --toolchain {}`.",
                shell_word(toolchain)
            ),
            None => format!(
                "{name} is missing from the PATH toolchain. Install it with your Rust distribution, or set up rustup and run `rustup component add {name}`."
            ),
        }
    }

    /// Applies the root selection to a process that may run in another folder.
    pub fn pin(&self, mut spec: ProcessSpec) -> Result<ProcessSpec, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let clippy =
            spec.program == "cargo" && spec.args.first().is_some_and(|arg| arg == "clippy");
        let component = if clippy { "clippy" } else { &spec.program };
        if self.missing.iter().any(|name| name == component) {
            return Err(self.missing_message(component));
        }
        let binary = if clippy {
            "cargo-clippy"
        } else {
            &spec.program
        };
        let program = self
            .program(binary)
            .ok_or_else(|| self.missing_message(component))?;
        if clippy {
            let cargo = self
                .program("cargo")
                .ok_or_else(|| self.missing_message("cargo"))?;
            spec.env.insert("CARGO".into(), path_string(&cargo)?);
        }
        spec.path_tools.clone_from(&self.path_tools);
        if let (Some(rustup), Some(name)) = (&self.rustup, &self.name) {
            spec.args.splice(
                ..0,
                [
                    "run".into(),
                    name.clone(),
                    "/usr/bin/env".into(),
                    path_string(&program)?,
                ],
            );
            spec.path_assignment = Some(3);
            spec.program = path_string(rustup)?;
            spec.env.insert("RUSTUP_TOOLCHAIN".into(), name.clone());
            if let Some(home) = &self.home {
                spec.env.insert("RUSTUP_HOME".into(), path_string(home)?);
            }
        } else {
            spec.program = path_string(&program)?;
        }
        Ok(without_install(spec))
    }

    fn program(&self, name: &str) -> Option<PathBuf> {
        self.path_tools.get(name).cloned()
    }

    /// Pins the root toolchain in an interactive shell, including one started
    /// by a server with a different PATH or rustup selection.
    pub(super) fn terminal_environment(
        &self,
        root: &Path,
        path: Option<&std::ffi::OsStr>,
    ) -> Result<BTreeMap<&'static str, Option<std::ffi::OsString>>, String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let toolchain_bin = self
            .sysroot
            .as_ref()
            .filter(|_| self.rustup.is_some())
            .map(|root| root.join("bin"));
        let inherited = path_directories(root, path);
        let mut paths = toolchain_bin.into_iter().chain(inherited).peekable();
        let path = if paths.peek().is_some() {
            Some(
                std::env::join_paths(paths)
                    .map_err(|error| format!("Cannot pass the project toolchain PATH: {error}"))?,
            )
        } else {
            None
        };
        let mut environment = BTreeMap::from([
            ("PATH", path),
            ("RUSTUP_AUTO_INSTALL", Some("0".into())),
            ("RUSTUP_TOOLCHAIN", self.name.as_deref().map(Into::into)),
            ("RUSTUP_TOOLCHAIN_SOURCE", None),
        ]);
        if let Some(home) = &self.home {
            environment.insert("RUSTUP_HOME", Some(home.as_os_str().to_owned()));
        }
        Ok(environment)
    }

    /// Pins analyzer launch and records the source tree that it may load, and the Cargo
    /// home for the commands that it runs.
    pub fn analyzer(&self, root: &Path) -> Result<ProcessSpec, String> {
        let mut spec = self.analysis_command(ProcessSpec::new("rust-analyzer", root))?;
        if let Some(home) = &self.cargo_home {
            spec.env.insert("CARGO_HOME".into(), home.clone());
        }
        // The analyzer looks in CARGO_HOME/bin before using the pinned CARGO. So it gets
        // another folder there, and its workspace commands the original one separately.
        spec.tool_path_env = Some("CARGO_HOME".into());
        Ok(spec)
    }

    /// Pins a workspace analysis command and the Cargo and Rust tools it invokes.
    pub fn analysis_command(&self, spec: ProcessSpec) -> Result<ProcessSpec, String> {
        let mut spec = self.pin(spec)?;
        for (variable, program) in [
            ("CARGO", "cargo"),
            ("RUSTC", "rustc"),
            ("RUSTFMT", "rustfmt"),
            ("RUSTDOC", "rustdoc"),
        ] {
            if let Some(path) = self.program(program) {
                spec.env.insert(variable.into(), path_string(&path)?);
            } else {
                spec.env_remove.push(variable.into());
            }
        }
        if let Some(sources) = self
            .sysroot
            .as_ref()
            .filter(|_| !self.missing.iter().any(|name| name == "rust-src"))
        {
            spec.env.insert(
                "RUST_SRC_PATH".into(),
                path_string(&sources.join(RUST_SOURCE))?,
            );
        } else {
            spec.env_remove.push("RUST_SRC_PATH".into());
        }
        Ok(spec)
    }

    pub(super) fn inputs(&self) -> Vec<PathBuf> {
        let mut inputs = Vec::new();
        if let Some(home) = &self.home {
            inputs.push(home.join("settings.toml"));
            if let Some(name) = &self.name
                && !Path::new(name).is_absolute()
            {
                inputs.push(home.join("toolchains").join(name));
            }
        }
        if let Some(sysroot) = &self.sysroot {
            inputs.extend(["bin/rustc", "bin/clippy-driver"].map(|name| sysroot.join(name)));
            inputs.extend(COMPONENTS.map(|(_, path)| sysroot.join(path)));
        }
        inputs.extend(self.rustup.iter().cloned());
        inputs.extend(self.path_inputs.iter().cloned());
        inputs
    }
}

fn path_string(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("Rust tool path is not UTF-8: {}", path.display()))
}

/// Disables rustup's automatic installation even for unpinned PATH commands.
pub fn without_install(mut spec: ProcessSpec) -> ProcessSpec {
    spec.env.insert("RUSTUP_AUTO_INSTALL".into(), "0".into());
    spec
}

fn executable(files: &Files, path: &Path) -> bool {
    (files.metadata(path)).is_ok_and(|found| found.is_file() && found.mode & 0o111 != 0)
}

/// A missing PATH supplies no entries. An explicit empty entry means the working directory.
fn path_directories<'a>(
    root: &'a Path,
    path: Option<&'a OsStr>,
) -> impl Iterator<Item = PathBuf> + 'a {
    path.into_iter()
        .flat_map(std::env::split_paths)
        .map(move |entry| root.join(entry))
}

pub(super) fn ask(tools: &mut Tools<'_>, spec: ProcessSpec) -> Result<String, String> {
    let spec = without_install(spec);
    let failure = |reason: &str| format!("{} failed: {reason}", spec.command_line());
    let output = (tools.query(&spec)).map_err(|reason| failure(&reason))?;
    if output.outcome.succeeded() {
        Ok(output.stdout)
    } else {
        Err(failure(output.stderr.trim()))
    }
}

/// Rustup knows the precedence of files, directory overrides and the default.
/// Keep its reason intact, including the path of the winning file or override.
fn active(output: &str) -> Option<(&str, &str)> {
    let (name, reason) = output.trim().strip_suffix(')')?.split_once(" (")?;
    Some((name, reason))
}

fn selection_reason(root: &Path, reason: &str) -> String {
    if let Some(path) = reason
        .strip_prefix("overridden by '")
        .and_then(|reason| reason.strip_suffix("'"))
    {
        let path = Path::new(path);
        if let Some(name @ ("rust-toolchain" | "rust-toolchain.toml")) =
            path.file_name().and_then(|name| name.to_str())
        {
            return if path.parent() == Some(root) {
                name.to_owned()
            } else {
                format!("{name} at {}", path.display())
            };
        }
    }
    reason.to_owned()
}

fn resolve(root: &Path, path: Option<&OsStr>, tools: &mut Tools<'_>) -> Toolchain {
    let files = tools.files();
    let rustup = path_directories(root, path)
        .map(|directory| directory.join("rustup"))
        .find(|path| executable(files, path));
    let mut toolchain = Toolchain {
        name: None,
        reason: if path.is_some() {
            "Found on PATH"
        } else {
            "PATH is unset"
        }
        .into(),
        version: None,
        home: None,
        rustup,
        sysroot: None,
        custom: false,
        missing: Vec::new(),
        path_inputs: Vec::new(),
        path_tools: BTreeMap::new(),
        cargo_home: std::env::var("CARGO_HOME").ok(),
        error: None,
    };
    if toolchain.rustup.is_none() {
        for directory in path_directories(root, path) {
            for program in PROGRAMS.into_iter().chain(["rustup"]) {
                if toolchain.path_tools.contains_key(program) {
                    continue;
                }
                let path = directory.join(program);
                toolchain.path_inputs.push(path.clone());
                if executable(files, &path) {
                    toolchain.path_tools.insert(program.to_owned(), path);
                }
            }
        }
    }
    if let Some(rustup) = &toolchain.rustup {
        let mut select = |args: &[&str]| {
            ask(
                tools,
                ProcessSpec::new(path_string(rustup)?, root).args(args.iter().copied()),
            )
        };
        toolchain.home = select(&["show", "home"])
            .ok()
            .map(|home| PathBuf::from(home.trim()))
            .filter(|home| home.is_absolute());
        let selected = select(&["show", "active-toolchain"]);
        match selected.as_deref().map(active) {
            Ok(Some((name, reason))) => {
                toolchain.name = Some(name.to_owned());
                toolchain.custom = Path::new(name).is_absolute()
                    || toolchain.home.as_ref().is_some_and(|home| {
                        let folder = home.join("toolchains").join(name);
                        (files.symlink_metadata(&folder)).is_ok_and(|found| found.is_symlink())
                    });
                toolchain.reason = selection_reason(root, reason);
                let path =
                    ProcessSpec::new(rustup.to_string_lossy(), root).args(["which", "rustc"]);
                let mut path = path;
                path.env.insert("RUSTUP_TOOLCHAIN".into(), name.to_owned());
                path.env_remove.push("RUSTUP_TOOLCHAIN_SOURCE".into());
                match ask(tools, path) {
                    Ok(path) => {
                        let compiler = Path::new(path.trim());
                        toolchain.sysroot = compiler
                            .parent()
                            .and_then(Path::parent)
                            .filter(|sysroot| sysroot.is_absolute())
                            .map(Path::to_owned);
                        if toolchain.sysroot.is_some() {
                            toolchain
                                .path_tools
                                .insert("rustc".into(), compiler.to_path_buf());
                        } else {
                            toolchain.error =
                                Some("rustup did not report an absolute compiler path.".into());
                        }
                    }
                    Err(reason) => {
                        toolchain.error =
                            Some(format!("{reason}. {}", toolchain.missing_message("rustc")));
                    }
                }
            }
            _ => {
                toolchain.reason = "Reported by rustup".into();
                let reason = selected
                    .err()
                    .unwrap_or_else(|| "No active toolchain".into());
                let missing = reason.split_once("toolchain '").and_then(|(_, tail)| {
                    let (name, rest) = tail.split_once('\'')?;
                    rest.starts_with(" is not installed").then_some(name)
                });
                toolchain.name = missing.map(str::to_owned);
                toolchain.error = Some(
                    if let Some(name) = missing.filter(|name| !Path::new(name).is_absolute()) {
                        format!(
                            "{reason}. Run `rustup toolchain install {}`.",
                            shell_word(name)
                        )
                    } else {
                        reason
                    },
                );
            }
        }
    }
    if let Some(root) = &toolchain.sysroot {
        toolchain
            .path_tools
            .extend(PROGRAMS.into_iter().filter_map(|name| {
                let path = root.join("bin").join(name);
                executable(files, &path).then_some((name.to_owned(), path))
            }));
    }
    toolchain
}

pub(super) fn inspect(root: &Path, tools: &mut Tools<'_>) -> (Toolchain, Result<String, String>) {
    let path = std::env::var_os("PATH");
    inspect_on_path(root, path.as_deref(), tools)
}

fn inspect_on_path(
    root: &Path,
    path: Option<&OsStr>,
    tools: &mut Tools<'_>,
) -> (Toolchain, Result<String, String>) {
    let files = tools.files();
    let mut toolchain = resolve(root, path, tools);
    let rustc = |args: &[&str]| ProcessSpec::new("rustc", root).args(args.iter().copied());
    let version = toolchain
        .pin(rustc(&["-vV"]))
        .and_then(|spec| ask(tools, spec));
    if let Ok(version) = &version {
        toolchain.version = version.lines().next().map(str::to_owned);
    }
    if toolchain.rustup.is_none() {
        toolchain.sysroot = toolchain
            .pin(rustc(&["--print", "sysroot"]))
            .and_then(|spec| ask(tools, spec))
            .ok()
            .map(|path| PathBuf::from(path.trim()))
            .filter(|path| path.is_absolute());
    }
    if toolchain.error.is_some() {
        return (toolchain, version);
    }
    let driver = toolchain
        .program("cargo-clippy")
        .and_then(|program| files.canonicalize(&program).ok())
        .map(|binary| binary.with_file_name("clippy-driver"));
    toolchain.path_inputs.extend(driver.iter().cloned());
    for (name, path) in COMPONENTS {
        let present = match name {
            "rust-src" => toolchain
                .sysroot
                .as_ref()
                .is_some_and(|root| files.is_file(&root.join(path))),
            "clippy" => (driver.as_deref()).is_some_and(|driver| executable(files, driver)),
            _ => toolchain.program(path.trim_start_matches("bin/")).is_some(),
        };
        if !present {
            toolchain.missing.push(name.to_owned());
        }
    }
    (toolchain, version)
}

/// The source of the standard library that `command` compiles with, if the
/// toolchain it is pinned to has the `rust-src` component.
pub(super) fn library_source(files: &Files, command: &ProcessSpec) -> Option<PathBuf> {
    let sysroot = command.path_tools.get("rustc")?.parent()?.parent()?;
    let library = sysroot.join(RUST_SOURCE);
    (files.is_dir(&library)).then(|| identity(files, &library))
}

/// The command that a person would type for `spec`: without what
/// [`Toolchain::pin`] added and the options for output that a program reads.
pub(super) fn typed(spec: &ProcessSpec) -> ProcessSpec {
    let mut typed = spec.clone();
    if let Some(program) = typed.path_assignment.take() {
        typed.program = typed.args.drain(..=program).next_back().unwrap_or_default();
    }
    if let Some(name) = Path::new(&typed.program).file_name() {
        typed.program = name.to_string_lossy().into_owned();
    }
    if typed.program == "cargo-clippy" {
        typed.program = "cargo".into();
        typed.env.remove("CARGO");
    }
    for name in ["RUSTUP_AUTO_INSTALL", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"] {
        typed.env.remove(name);
    }
    let end = typed.args.iter().position(|argument| argument == "--");
    let of_program = typed.args.split_off(end.unwrap_or(typed.args.len()));
    (typed.args).retain(|argument| argument != MESSAGE_FORMAT && argument != COLOR);
    typed.args.extend(of_program);
    typed
}

pub(super) fn check_cargo(
    root: &Path,
    tools: &mut Tools<'_>,
    spec: ProcessSpec,
) -> Result<ProcessSpec, String> {
    let path = std::env::var_os("PATH");
    let mut toolchain = resolve(root, path.as_deref(), tools);
    if toolchain.program("cargo").is_none() {
        toolchain.missing.push("cargo".into());
    }
    toolchain.pin(spec)
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _, time::Duration};

    use retrowork_host::task::{Captured, TaskOutcome, capture};
    use retrowork_platform::here;

    use super::*;

    /// The toolchain that is found on `path`, with `query` in place of the tools.
    fn found_on(
        root: &Path,
        path: Option<&OsStr>,
        query: &mut dyn FnMut(&ProcessSpec) -> Result<Captured, String>,
    ) -> Toolchain {
        inspect_on_path(root, path, &mut Tools::new(here().files(), query)).0
    }

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn path_tools_work_without_rustup() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin.join("rustc"), r#"exec "${0%/*}/real-rustc" "$@""#);
        script(
            &bin.join("real-rustc"),
            "if [ \"$1\" = -vV ]; then echo 'rustc 1.95.0'; else echo \"$PWD\"; fi",
        );
        script(&bin.join("cargo"), "echo PATH-Cargo; rustc -vV; cc");
        script(&bin.join("cc"), "echo toolchain compiler");
        let working_directory = root.join("run");
        let alternate = working_directory.join("bin");
        fs::create_dir_all(&alternate).unwrap();
        script(&alternate.join("cargo"), "echo other Cargo");
        script(&alternate.join("rustc"), "echo other compiler");
        script(&alternate.join("cc"), "echo SDK compiler");
        script(&bin.join("cargo-clippy"), "echo selected Clippy");
        script(&alternate.join("clippy-driver"), "echo unrelated driver");
        let mut query = |spec: &ProcessSpec| {
            assert_eq!(spec.env["RUSTUP_AUTO_INSTALL"], "0");
            capture(&here(), spec, 8192, Duration::from_secs(5))
        };
        let toolchain = found_on(root, Some("bin:run/bin".as_ref()), &mut query);
        assert_eq!(toolchain.summary(), "PATH · rustc 1.95.0 · Found on PATH");
        let environment = toolchain
            .terminal_environment(root, Some("bin:run/bin".as_ref()))
            .unwrap();
        assert_eq!(
            std::env::split_paths(environment["PATH"].as_deref().unwrap()).collect::<Vec<_>>(),
            [bin.clone(), alternate.clone()]
        );
        assert_eq!(environment["RUSTUP_TOOLCHAIN"], None);
        assert_eq!(environment["RUSTUP_TOOLCHAIN_SOURCE"], None);
        assert_eq!(
            toolchain.terminal_environment(root, None).unwrap()["PATH"],
            None
        );
        let empty_path = toolchain
            .terminal_environment(root, Some("".as_ref()))
            .unwrap();
        assert_eq!(
            std::env::split_paths(empty_path["PATH"].as_deref().unwrap()).collect::<Vec<_>>(),
            [root]
        );
        assert!(
            toolchain
                .problems()
                .iter()
                .any(|message| message.contains("rustup is missing from PATH"))
        );
        let mut spec = ProcessSpec::new("cargo", &working_directory);
        spec.env.insert("PATH".into(), "bin".into());
        let spec = toolchain.pin(spec).unwrap();
        assert_eq!(spec.program, bin.join("cargo").to_str().unwrap());
        assert_eq!(
            query(&spec).unwrap().stdout,
            "PATH-Cargo\nrustc 1.95.0\nSDK compiler\n"
        );
        assert!(
            toolchain
                .problems()
                .iter()
                .any(|problem| problem.contains("clippy is missing"))
        );
        script(&bin.join("clippy-driver"), "echo selected driver");
        let toolchain = found_on(root, Some("bin:run/bin".as_ref()), &mut query);
        let spec = toolchain
            .pin(ProcessSpec::new("cargo", root).args(["clippy", COLOR]))
            .unwrap();
        assert_eq!(query(&spec).unwrap().stdout, "selected Clippy\n");
        let clippy = typed(&spec);
        assert_eq!(clippy.command_line(), "cargo clippy");
        assert!(clippy.env.is_empty(), "{:?}", clippy.env);
        assert!(
            toolchain
                .pin(ProcessSpec::new("rust-analyzer", root))
                .unwrap_err()
                .contains("rust-analyzer is missing from the PATH toolchain")
        );
        assert!(toolchain.inputs().contains(&bin.join("rustup")));
    }

    #[test]
    fn custom_rustup_toolchain_preserves_sdk_tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let sysroot = root.join("linked");
        let bin = sysroot.join("bin");
        let sdk = root.join("sdk");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir(&sdk).unwrap();
        script(&bin.join("rustc"), "echo selected Rust");
        script(&bin.join("cargo"), "rustc -vV; cc");
        script(&bin.join("cc"), "echo toolchain compiler");
        script(&sdk.join("cc"), "echo SDK compiler");
        script(&sdk.join("rustc"), "echo SDK Rust");
        script(
            &root.join("rustup"),
            r#"case "$1 $2" in
                'show home') printf '%s\n' "$PWD" ;;
                'show active-toolchain') printf '%s (default)\n' "$PWD/linked" ;;
                'which rustc') printf '%s\n' "$PWD/linked/bin/rustc" ;;
                run*) shift 2; export PATH="$PWD/linked/bin:$PATH"; exec "$@" ;;
                *) exit 1 ;;
            esac"#,
        );
        let mut query = |spec: &ProcessSpec| capture(&here(), spec, 8192, Duration::from_secs(5));
        let toolchain = found_on(root, Some(root.as_os_str()), &mut query);
        let environment = toolchain
            .terminal_environment(root, Some(sdk.as_os_str()))
            .unwrap();
        assert_eq!(
            environment["RUSTUP_TOOLCHAIN"].as_deref(),
            Some(sysroot.as_os_str())
        );
        assert_eq!(environment["RUSTUP_TOOLCHAIN_SOURCE"], None);
        assert_eq!(
            environment["RUSTUP_HOME"].as_deref(),
            Some(root.as_os_str())
        );
        assert_eq!(
            environment["RUSTUP_AUTO_INSTALL"].as_deref(),
            Some("0".as_ref())
        );
        assert_eq!(
            std::env::split_paths(environment["PATH"].as_deref().unwrap()).collect::<Vec<_>>(),
            [bin.clone(), sdk.clone()]
        );
        script(&root.join("rustc"), "echo project-local Rust");
        script(&root.join("project-only-command"), "exit 0");
        let environment = toolchain.terminal_environment(root, None).unwrap();
        let path = environment["PATH"].as_deref().unwrap();
        assert_eq!(std::env::split_paths(path).collect::<Vec<_>>(), [bin]);
        let shell = std::process::Command::new("/bin/sh")
            .env_clear()
            .env("PATH", path)
            .current_dir(root)
            .args(["-c", "! command -v project-only-command && rustc"])
            .output()
            .unwrap();
        assert!(shell.status.success());
        assert_eq!(shell.stdout, b"selected Rust\n");

        let mut spec = ProcessSpec::new("cargo", root);
        spec.env.insert("PATH".into(), sdk.to_str().unwrap().into());
        let output = query(&toolchain.pin(spec).unwrap()).unwrap();
        assert!(output.outcome.succeeded());
        assert_eq!(output.stdout, "selected Rust\nSDK compiler\n");
    }

    #[test]
    fn rustup_selection_pins_commands_and_reports_each_missing_component_until_retry() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        let rustup = bin.join("rustup");
        script(&rustup, "exit 1");
        let sysroot = root.join("sysroot");
        fs::create_dir_all(sysroot.join("bin")).unwrap();
        let mut query = |spec: &ProcessSpec| {
            assert_eq!(spec.env["RUSTUP_AUTO_INSTALL"], "0");
            let output = match spec
                .args
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["show", "home"] => format!("{}\n", root.display()),
                ["show", "active-toolchain"] => {
                    "beta-fixture (directory override for '/project')\n".into()
                }
                ["which", "rustc"] => {
                    assert_eq!(spec.env["RUSTUP_TOOLCHAIN"], "beta-fixture");
                    format!("{}\n", sysroot.join("bin/rustc").display())
                }
                ["run", "beta-fixture", "/usr/bin/env", _, "-vV"] => {
                    "rustc 1.96.0\nhost: fixture-host\n".into()
                }
                other => panic!("unexpected tool query: {other:?}"),
            };
            Ok(Captured {
                outcome: TaskOutcome::Exited(0),
                stdout: output,
                stderr: String::new(),
            })
        };
        let toolchain = found_on(root, Some(bin.as_os_str()), &mut query);
        assert_eq!(
            toolchain.summary(),
            "beta-fixture · rustc 1.96.0 · directory override for '/project'"
        );
        for (component, _) in COMPONENTS {
            assert!(
                toolchain
                    .problems()
                    .iter()
                    .any(|message| message.contains(&format!(
                        "rustup component add {component} --toolchain beta-fixture"
                    )))
            );
        }
        let working_directory = root.join("work");
        let build = || {
            let mut spec = ProcessSpec::new("cargo", &working_directory);
            spec.env.insert("LEVEL".into(), "2".into());
            spec.args(["run", MESSAGE_FORMAT, COLOR, "--", COLOR])
        };
        assert!(
            toolchain
                .pin(build())
                .unwrap_err()
                .contains("cargo is missing")
        );
        script(&sysroot.join("bin/cargo"), "exit 0");
        let toolchain = found_on(root, Some(bin.as_os_str()), &mut query);
        let spec = toolchain.pin(build()).unwrap();
        assert_eq!(spec.program, rustup.to_str().unwrap());
        assert_eq!(
            spec.args,
            [
                "run",
                "beta-fixture",
                "/usr/bin/env",
                sysroot.join("bin/cargo").to_str().unwrap(),
                "run",
                MESSAGE_FORMAT,
                COLOR,
                "--",
                COLOR
            ]
        );
        let short = typed(&spec);
        assert_eq!(short.command_line(), "cargo run -- --color=always");
        assert_eq!(short.env.into_keys().collect::<Vec<_>>(), ["LEVEL"]);
        assert_eq!(spec.path_tools["cargo"], sysroot.join("bin/cargo"));
        assert_eq!(spec.cwd, working_directory);
        assert!(toolchain.inputs().contains(&root.join("settings.toml")));
        assert!(
            toolchain
                .pin(ProcessSpec::new("cargo", root).args(["clippy"]))
                .unwrap_err()
                .contains("clippy is missing")
        );
    }

    #[test]
    fn an_uninstalled_selected_toolchain_names_the_install_command() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        script(&root.join("rustup"), "exit 1");
        let mut query = |spec: &ProcessSpec| {
            assert_eq!(spec.env["RUSTUP_AUTO_INSTALL"], "0");
            assert_eq!(spec.args[0], "show");
            Ok(Captured {
                outcome: TaskOutcome::Exited(1),
                stdout: String::new(),
                stderr: "error: override toolchain 'nightly-fixture' is not installed: the toolchain file at '/project/rust-toolchain' specifies an uninstalled toolchain".into(),
            })
        };
        let toolchain = found_on(root, Some(root.as_os_str()), &mut query);
        assert!(toolchain.summary().starts_with("nightly-fixture"));
        assert_eq!(toolchain.problems().len(), 1);
        assert!(toolchain.problems()[0].contains("rustup toolchain install nightly-fixture"));
        assert!(toolchain.pin(ProcessSpec::new("cargo", root)).is_err());
    }
}
