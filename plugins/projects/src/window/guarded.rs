//! Calls the build tools that other modules register, so that a panic in one turns off the
//! module that has it and not Projects.

use std::{collections::VecDeque, ffi::OsString, sync::Arc};

use retrowork_host::{
    files::Files,
    place::Place,
    task::{Captured, OutputLine, ProcessSpec},
    work::Cancellation,
};
use retrowork_platform::{ActivationContext, ModuleFailure, ModuleGuard};

use super::*;
use crate::{
    ActionDefinition, ActionId, BuildConfiguration, CoverageRead, CoveringNews, DebugTest,
    DependencyFiles, FindCoveringTests, OutputReader, Project, ProjectProvider, Request, Scope,
    SettingField, Tools, config::LogicalRoot,
};

/// A build tool with the guard of its module. What identifies it stays known if that fails.
pub(super) struct GuardedProvider {
    guard: ModuleGuard,
    inner: Arc<dyn ProjectProvider>,
    id: &'static str,
    name: &'static str,
    actions: &'static [ActionDefinition],
}

impl GuardedProvider {
    /// Guards `inner`, which the module that activates registers.
    pub(super) fn new(cx: &ActivationContext<'_>, inner: Arc<dyn ProjectProvider>) -> Self {
        Self {
            guard: cx.guard(),
            id: inner.id(),
            name: inner.name(),
            actions: inner.actions(),
            inner,
        }
    }

    fn ask<T>(&self, call: impl FnOnce(&dyn ProjectProvider) -> T) -> Result<T, ModuleFailure> {
        self.guard.call(|| call(&*self.inner))
    }

    /// An answer that can be an error. Then a panic is one, too.
    fn try_ask<T>(
        &self,
        call: impl FnOnce(&dyn ProjectProvider) -> Result<T, String>,
    ) -> Result<T, String> {
        (self.ask(call)).unwrap_or_else(|failure| Err(failure.to_string()))
    }
}

// The lint finds a method that the trait gets later and that is not handed on here.
#[deny(clippy::missing_trait_methods)]
impl ProjectProvider for GuardedProvider {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn actions(&self) -> &'static [ActionDefinition] {
        self.actions
    }

    fn action_in_project_context(&self, action: &ActionId) -> bool {
        (self.ask(|it| it.action_in_project_context(action))).unwrap_or_default()
    }

    fn action_shortcut(&self, action: &ActionId) -> Option<&'static str> {
        (self.ask(|it| it.action_shortcut(action))).unwrap_or_default()
    }

    fn reads_sources(&self, action: &ActionId) -> bool {
        (self.ask(|it| it.reads_sources(action))).unwrap_or_default()
    }

    fn opens_without_configuration(&self) -> bool {
        (self.ask(|it| it.opens_without_configuration())).unwrap_or_default()
    }

    fn affects_discovery(&self, path: &Path) -> bool {
        (self.ask(|it| it.affects_discovery(path))).unwrap_or_default()
    }

    fn discovery_inputs(&self, project: &Project) -> Vec<PathBuf> {
        (self.ask(|it| it.discovery_inputs(project))).unwrap_or_default()
    }

    fn terminal_environment(
        &self,
        root: &Path,
        facts: &serde_json::Value,
    ) -> Result<BTreeMap<&'static str, Option<OsString>>, String> {
        self.try_ask(|it| it.terminal_environment(root, facts))
    }

    fn workspace_manifest(&self, root: &Path) -> Option<PathBuf> {
        (self.ask(|it| it.workspace_manifest(root))).unwrap_or_default()
    }

    fn logical_roots(&self, project: &Project) -> Vec<LogicalRoot> {
        (self.ask(|it| it.logical_roots(project))).unwrap_or_default()
    }

    fn availability(
        &self,
        project: &Project,
        action: &ActionId,
        scope: &Scope,
    ) -> Result<(), String> {
        self.try_ask(|it| it.availability(project, action, scope))
    }

    fn plan(&self, project: &Project, request: &Request<'_>) -> Result<ProcessSpec, String> {
        self.try_ask(|it| it.plan(project, request))
    }

    fn plan_source_test(
        &self,
        project: &Project,
        request: &Request<'_>,
        features: &[String],
    ) -> Result<ProcessSpec, String> {
        self.try_ask(|it| it.plan_source_test(project, request, features))
    }

    fn collect_dependency_files(
        &self,
        project: &Project,
        line: &OutputLine,
        files: &mut DependencyFiles,
    ) {
        let _ = self.ask(|it| it.collect_dependency_files(project, line, files));
    }

    fn tests_print_records(&self) -> bool {
        (self.ask(|it| it.tests_print_records())).unwrap_or_default()
    }

    fn split_test_name<'a>(&self, name: &'a str) -> (&'a str, &'a str) {
        (self.ask(|it| it.split_test_name(name))).unwrap_or(("", name))
    }

    fn debug_test(&self, scope: Option<&Scope>, test: &str) -> Result<DebugTest, String> {
        self.try_ask(|it| it.debug_test(scope, test))
    }

    fn produces_documentation(&self, action: &ActionId) -> bool {
        (self.ask(|it| it.produces_documentation(action))).unwrap_or_default()
    }

    fn documentation_index(
        &self,
        project: &Project,
        scope: &Scope,
        line: &OutputLine,
    ) -> Option<PathBuf> {
        (self.ask(|it| it.documentation_index(project, scope, line))).unwrap_or_default()
    }

    fn debug_artifact(
        &self,
        action: &ActionId,
        project: &Project,
        scope: &Scope,
        line: &OutputLine,
    ) -> Option<PathBuf> {
        (self.ask(|it| it.debug_artifact(action, project, scope, line))).unwrap_or_default()
    }

    fn plan_test_module(&self, spec: &ProcessSpec) -> Result<ProcessSpec, String> {
        self.try_ask(|it| it.plan_test_module(spec))
    }

    fn listed_test<'a>(&self, line: &'a OutputLine) -> Option<&'a str> {
        (self.ask(|it| it.listed_test(line))).unwrap_or_default()
    }

    fn is_test_in_module(&self, module: &str, test: &str) -> bool {
        (self.ask(|it| it.is_test_in_module(module, test))).unwrap_or_default()
    }

    fn plan_exact_test_batches(
        &self,
        spec: &ProcessSpec,
        tests: &[String],
    ) -> Result<VecDeque<Vec<String>>, String> {
        self.try_ask(|it| it.plan_exact_test_batches(spec, tests))
    }

    fn select_tests(
        &self,
        arguments: &[String],
        scope: &Scope,
        tests: &[String],
    ) -> Result<Vec<String>, String> {
        self.try_ask(|it| it.select_tests(arguments, scope, tests))
    }

    fn source_test_arguments(
        &self,
        configured: &[String],
        scope: &Scope,
        runnable: &[String],
    ) -> Result<Vec<String>, String> {
        self.try_ask(|it| it.source_test_arguments(configured, scope, runnable))
    }

    fn default_build_configurations(&self, project: &Project) -> Vec<BuildConfiguration> {
        (self.ask(|it| it.default_build_configurations(project))).unwrap_or_default()
    }

    fn configuration_inputs(&self, facts: &serde_json::Value) -> Vec<PathBuf> {
        (self.ask(|it| it.configuration_inputs(facts))).unwrap_or_default()
    }

    fn typed(&self, spec: &ProcessSpec) -> ProcessSpec {
        (self.ask(|it| it.typed(spec))).unwrap_or_else(|_| spec.clone())
    }

    fn project_details(&self, facts: &serde_json::Value) -> Vec<String> {
        (self.ask(|it| it.project_details(facts))).unwrap_or_default()
    }

    fn build_settings(&self, project: &Project, facts: &serde_json::Value) -> Vec<SettingField> {
        (self.ask(|it| it.build_settings(project, facts))).unwrap_or_default()
    }

    fn check_build_configuration(
        &self,
        project: &Project,
        facts: &serde_json::Value,
        configuration: &BuildConfiguration,
    ) -> Result<(), String> {
        self.try_ask(|it| it.check_build_configuration(project, facts, configuration))
    }

    // The rest runs beside the files, in works that catch panics themselves. Those have an
    // instance of their own, so the window never calls this one.

    fn detect(&self, files: &Files, directory: &Path) -> bool {
        self.inner.detect(files, directory)
    }

    fn manifest_candidates(
        &self,
        files: &Files,
        root: &Path,
        open_paths: &[PathBuf],
        unsaved_paths: &BTreeSet<PathBuf>,
        cancellation: &Cancellation,
    ) -> Result<Option<BTreeSet<PathBuf>>, String> {
        (self.inner).manifest_candidates(files, root, open_paths, unsaved_paths, cancellation)
    }

    fn discovery(&self, directory: &Path) -> ProcessSpec {
        self.inner.discovery(directory)
    }

    fn prepare_discovery(
        &self,
        directory: &Path,
        tools: &mut Tools<'_>,
    ) -> Result<ProcessSpec, String> {
        self.inner.prepare_discovery(directory, tools)
    }

    fn enrich_discovery(
        &self,
        project: &mut Project,
        invocation: ProcessSpec,
        tools: &mut Tools<'_>,
    ) {
        self.inner.enrich_discovery(project, invocation, tools);
    }

    fn describe_discovery_failure(
        &self,
        directory: &Path,
        reason: String,
        tools: &mut Tools<'_>,
    ) -> String {
        (self.inner).describe_discovery_failure(directory, reason, tools)
    }

    fn parse_discovery(
        &self,
        files: &Files,
        directory: &Path,
        output: &Captured,
    ) -> Result<Project, String> {
        self.inner.parse_discovery(files, directory, output)
    }

    fn prepare_coverage(
        &self,
        files: &Files,
        project: &Project,
        build: Option<&BuildConfiguration>,
        spec: &mut ProcessSpec,
    ) -> Result<CoverageRead, String> {
        self.inner.prepare_coverage(files, project, build, spec)
    }

    fn covering_tests(
        &self,
        place: &Place,
        asked: &FindCoveringTests,
        stop: &Cancellation,
        tell: &(dyn Fn(CoveringNews) + Sync),
    ) -> Result<(), String> {
        self.inner.covering_tests(place, asked, stop, tell)
    }

    fn output_reader<'a>(
        &'a self,
        files: &'a Files,
        project: &'a Project,
    ) -> Box<dyn OutputReader + 'a> {
        self.inner.output_reader(files, project)
    }

    fn configuration_facts(
        &self,
        project: &Project,
        tools: &mut Tools<'_>,
    ) -> Result<serde_json::Value, String> {
        self.inner.configuration_facts(project, tools)
    }

    fn refresh_configuration_facts(
        &self,
        project: &Project,
        previous: &serde_json::Value,
        tools: &mut Tools<'_>,
    ) -> Result<serde_json::Value, String> {
        (self.inner).refresh_configuration_facts(project, previous, tools)
    }
}
