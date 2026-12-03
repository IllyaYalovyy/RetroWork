//! Rust debugger commands and launch arguments.

use std::collections::BTreeMap;

use retrowork_platform::{dap::requests::LaunchRequestArguments, task::ProcessSpec};
use retrowork_projects::DebugProgram;
use serde_json::{Value, json};

/// A configured local adapter and its executable override.
pub(super) struct Adapter {
    pub(super) name: String,
    pub(super) executable: String,
}

impl Adapter {
    pub(super) fn run(
        &self,
        program: &DebugProgram,
    ) -> Result<(ProcessSpec, LaunchRequestArguments), String> {
        if program.executable.to_str().is_none() || program.directory.to_str().is_none() {
            return Err("the debugger requires UTF-8 program and working directory paths".into());
        }
        let mut config = json!({
            "program": program.executable,
            "cwd": program.directory,
            "args": program.arguments,
            "env": program.environment,
        });
        let override_program = (!self.executable.is_empty()).then_some(self.executable.as_str());
        let spec = if self.name == "gdb" {
            // GDB treats env as a replacement, unlike CodeLLDB.
            let mut inherited: BTreeMap<_, _> = std::env::vars_os()
                .filter_map(|(key, value)| {
                    Some((key.into_string().ok()?, value.into_string().ok()?))
                })
                .collect();
            inherited.extend(program.environment.clone());
            config["env"] = json!(inherited);
            let mut spec = ProcessSpec::new(override_program.unwrap_or("rust-gdb"), &program.root)
                .args([
                    "-nx",
                    "-q",
                    "-iex",
                    "set debuginfod enabled off",
                    "-iex",
                    "set disable-randomization off",
                    "-iex",
                    "set startup-with-shell off",
                    "-i",
                    "dap",
                ]);
            spec.env.insert("RUSTUP_AUTO_INSTALL".into(), "0".into());
            spec
        } else {
            config["terminal"] = Value::String("console".into());
            config["sourceLanguages"] = json!(["rust"]);
            ProcessSpec::new(override_program.unwrap_or("codelldb"), &program.root)
        };
        Ok((
            spec,
            LaunchRequestArguments {
                additional_data: Some(config),
                ..Default::default()
            },
        ))
    }
}
