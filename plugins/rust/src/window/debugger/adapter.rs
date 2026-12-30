//! Rust debugger commands and launch arguments.

use std::{collections::BTreeMap, path::Path};

use retrowork_host::task::ProcessSpec;
use retrowork_platform::dap::requests::{AttachRequestArguments, Command, LaunchRequestArguments};
use retrowork_projects::DebugProgram;
use serde_json::{Value, json};

/// A configured local adapter and its executable override.
pub(super) struct Adapter {
    pub(super) name: String,
    pub(super) executable: String,
}

impl Adapter {
    pub(super) fn run(&self, program: &DebugProgram) -> Result<(ProcessSpec, Command), String> {
        if program.executable.to_str().is_none() || program.directory.to_str().is_none() {
            return Err("the debugger requires UTF-8 program and working directory paths".into());
        }
        let mut config = json!({
            "program": program.executable,
            "cwd": program.directory,
            "args": program.arguments,
            "env": program.environment,
        });
        if self.name != "gdb" {
            config["terminal"] = Value::String("console".into());
            config["sourceLanguages"] = json!(["rust"]);
        }
        let spec = if self.name == "gdb" {
            self.gdb(&program.root)
        } else {
            ProcessSpec::new(self.executable("codelldb"), &program.root)
        };
        Ok((
            spec,
            Command::Launch(LaunchRequestArguments {
                additional_data: Some(config),
                ..Default::default()
            }),
        ))
    }

    /// Builds a local attach request. GDB resolves the executable from the PID.
    pub(super) fn attach(&self, root: &Path, pid: u32) -> (ProcessSpec, Command) {
        (
            self.gdb(root),
            Command::Attach(AttachRequestArguments {
                additional_data: Some(json!({"pid": pid})),
                ..Default::default()
            }),
        )
    }

    fn executable<'a>(&'a self, default: &'a str) -> &'a str {
        if self.executable.is_empty() {
            default
        } else {
            &self.executable
        }
    }

    fn gdb(&self, root: &Path) -> ProcessSpec {
        let mut spec = ProcessSpec::new(self.executable("rust-gdb"), root).args([
            "-nx",
            "-q",
            "-iex",
            "set debuginfod enabled off",
            "-iex",
            "set disable-randomization off",
            "-iex",
            "set startup-with-shell off",
            "-iex",
            "set style enabled off",
            // GDB writes where the program does, such as a line for each breakpoint.
            "-iex",
            "set logging file /dev/null",
            "-iex",
            "set logging redirect on",
            "-iex",
            "python gdb.execute('set logging enabled on', to_string=True)",
            "-iex",
            &python(include_str!("versions.py")),
            "-iex",
            &python(include_str!("values.py")),
            "-iex",
            &python(include_str!("breakpoints.py")),
            "-iex",
            &python(include_str!("steps.py")),
            "-i",
            "dap",
        ]);
        spec.env.insert("RUSTUP_AUTO_INSTALL".into(), "0".into());
        // The shell that starts the program, if one has to.
        spec.env.insert("SHELL".into(), "/bin/sh".into());
        spec
    }
}

/// Adds to `start` the variables that a program has where `adapter` runs, if the adapter
/// would give it none but its own.
pub(super) fn complete(adapter: &str, start: &mut Command, inherited: BTreeMap<String, String>) {
    // GDB takes them as a replacement, unlike CodeLLDB.
    if adapter == "gdb"
        && let Command::Launch(launch) = start
        && let Some(config) = &mut launch.additional_data
        && let Some(own) = config["env"].as_object_mut()
    {
        for (name, value) in inherited {
            own.entry(name).or_insert_with(|| value.into());
        }
    }
}

/// What GDB lacks, if it could not even start because of that and `reason` is why it ended.
pub(super) fn lack(reason: &str) -> Option<&'static str> {
    let is = |end: &str| reason.ends_with(end);
    if is("gdb: not found") {
        Some("GDB is not installed")
    } else if is("Interpreter `dap' unrecognized") {
        Some("GDB has to be version 15 or a later one, with Python")
    } else {
        None
    }
}

/// What tells `adapter` to pass a breakpoint `count` times before it counts.
pub(super) fn after(adapter: &str, count: u32) -> String {
    match adapter {
        "gdb" => count.to_string(),
        _ => format!("> {count}"),
    }
}

/// The GDB command that runs `script` with names of its own.
fn python(script: &str) -> String {
    // A string in JSON is one in Python too.
    format!("python exec({}, {{}})", json!(script))
}
