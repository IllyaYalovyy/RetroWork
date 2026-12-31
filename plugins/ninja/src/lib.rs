//! Ninja project support through the shared project and task contracts.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

#[cfg(feature = "window")]
mod window;

use retrowork_host::{
    files::Files,
    task::{Captured, OutputLine, ProcessSpec, TaskOutcome},
    work::Works,
};
use retrowork_platform::{TextLine, Tone};
use retrowork_projects::{
    ActionDefinition, ActionId, Interpretation, OutputReader, Project, ProjectProvider, Request,
    Scope, Target, TargetKind, Unit, share_provider,
};
use std::{path::Path, sync::Arc};

#[cfg(feature = "window")]
pub use window::NinjaModule;

/// Reads Ninja's own target listing and delegates actions to Ninja.
pub struct NinjaProvider;
impl ProjectProvider for NinjaProvider {
    fn id(&self) -> &'static str {
        "ninja"
    }
    fn name(&self) -> &'static str {
        "Ninja"
    }
    fn actions(&self) -> &'static [ActionDefinition] {
        &[
            ActionDefinition {
                id: "build",
                title: "Build",
            },
            ActionDefinition {
                id: "run",
                title: "Run",
            },
            ActionDefinition {
                id: "test",
                title: "Test",
            },
            ActionDefinition {
                id: "ninja.clean",
                title: "Clean Ninja Outputs",
            },
        ]
    }
    fn detect(&self, files: &Files, directory: &Path) -> bool {
        files.is_file(&directory.join("build.ninja"))
    }
    fn discovery(&self, directory: &Path) -> ProcessSpec {
        ProcessSpec::new("ninja", directory).args(["-t", "targets", "all"])
    }
    fn parse_discovery(
        &self,
        _: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String> {
        if output.outcome != TaskOutcome::Exited(0) {
            return Err(format!("Ninja discovery failed: {}", output.stderr.trim()));
        }
        let mut targets = Vec::new();
        let mut ids = std::collections::BTreeSet::new();
        for line in output.stdout.lines() {
            let (id, rule) = line
                .rsplit_once(": ")
                .ok_or("invalid Ninja target listing")?;
            if id.is_empty() || !ids.insert(id.to_owned()) {
                return Err("duplicate or empty Ninja target".into());
            }
            targets.push(Target {
                id: id.into(),
                name: id.into(),
                kind: TargetKind::Other(rule.into()),
                source: None,
            });
        }
        Ok(Project {
            workspace: None,
            provider: "ninja".into(),
            name: directory
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            root: directory.into(),
            units: vec![Unit {
                id: "build".into(),
                name: "build.ninja".into(),
                version: None,
                manifest: directory.join("build.ninja"),
                targets,
                features: Vec::new(),
            }],
        })
    }
    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        if !self.actions().iter().any(|item| item.id == action.as_str()) {
            return Err("unsupported Ninja action".into());
        }
        let unit = match scope {
            Scope::Project | Scope::Units(_) => "build",
            Scope::Unit(unit) | Scope::Target { unit, .. } => unit,
        };
        let unit = project
            .unit(unit)
            .ok_or("Ninja build unit no longer exists")?;
        if let Scope::Target { target, .. } = scope {
            if !unit.targets.iter().any(|item| &item.id == target) {
                return Err("Ninja target no longer exists".into());
            }
            if *action != ActionId::BUILD {
                return Err("select the project for Run, Test or Clean".into());
            }
        } else if matches!(action.as_str(), "run" | "test")
            && !unit
                .targets
                .iter()
                .any(|target| target.id == action.as_str())
        {
            return Err(format!(
                "build.ninja does not declare a `{}` target",
                action.as_str()
            ));
        }
        Ok(())
    }
    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        let Request {
            action,
            scope,
            arguments,
            ..
        } = *request;
        self.availability(project, action, scope)?;
        if !arguments.is_empty() {
            return Err("Ninja actions accept no arguments".into());
        }
        let mut args = Vec::new();
        match action.as_str() {
            "ninja.clean" => args.extend(["-t".to_owned(), "clean".to_owned()]),
            "build" => {
                if let Scope::Target { target, .. } = scope {
                    args.extend(["--".to_owned(), target.clone()]);
                }
            }
            other => args.push(other.to_owned()),
        }
        Ok(ProcessSpec::new("ninja", &project.root).args(args))
    }
    fn output_reader<'a>(&'a self, _: &'a Files, _: &'a Project) -> Box<dyn OutputReader + 'a> {
        Box::new(|line: &OutputLine| {
            vec![Interpretation::Line(TextLine::output(line, Tone::Normal))]
        })
    }
}

/// Adds what this module does beside the files.
pub fn works(works: &mut Works) {
    share_provider(works, Arc::new(NinjaProvider));
}
