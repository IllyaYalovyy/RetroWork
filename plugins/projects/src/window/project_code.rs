//! Whether RetroWork may run the code of a project to analyse it. Projects asks once for
//! each project and keeps the answer on this computer. The language modules tell what
//! they would run.

use retrowork_platform::{InputAction, QuestionModel, StatusLabel, StatusPart};

use super::*;
use crate::Project;

const COMMAND_ALLOW: &str = "projects.allow-code";
const ALLOW: &str = "allow-code";
const ALLOW_FOLDER: &str = "allow-code-in-folder";
const NOT_NOW: &str = "refuse-code";

/// What a language module runs of a project to analyse it. A module runs nothing of a
/// project before [`ProjectWorkspace::may_run_code`] allows it, or the user chooses it in
/// the settings of the module.
pub trait RunsCode {
    /// What the module would run of `project`, in words such as `macros`. Nothing if it
    /// does not analyse such projects.
    fn runs(&self, project: &Project) -> &'static [&'static str];

    /// Whether the user has chosen in the settings of the module what it runs of the
    /// project at `root`. This counts more than their answer, so they are not asked.
    fn is_chosen(&self, root: &Path) -> bool;

    /// What the user misses because it is off for the project at `root`, in such words.
    fn off(&self, root: &Path) -> Vec<&'static str>;

    /// Switches everything on for the active project, whose folder is `root`, in the
    /// settings of the module.
    fn switch_on(&self, root: &Path, cx: &mut CommandContext<'_>) -> Result<(), CommandError>;
}

/// What a module runs of `project`. One that failed runs nothing.
fn runs(code: &Contributed<Rc<dyn RunsCode>>, project: &Project) -> &'static [&'static str] {
    code.call(|it| it.runs(project)).unwrap_or_default()
}

/// What is off of a module for the project at `root`.
fn off(code: &Contributed<Rc<dyn RunsCode>>, root: &Path) -> Vec<&'static str> {
    code.call(|it| it.off(root)).unwrap_or_default()
}

/// `words` as a list in a sentence, such as `build scripts, macros and checks`.
fn listed(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [word] => (*word).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The folder that has the folder of a project, and its name.
fn folder_above(root: &Path) -> Option<(&Path, String)> {
    let folder = root.parent()?;
    Some((folder, discovery::folder_name(folder)))
}

impl State {
    /// Whether the user lets the code of the project of `session` run.
    fn may_run_code(&self, session: &Session) -> bool {
        let allows = |project: &Project| {
            (self.code_folders.iter()).any(|folder| project.root.starts_with(folder))
        };
        (session.configured.local.runs_code)
            .unwrap_or_else(|| session.project().is_some_and(allows))
    }
}

impl ProjectWorkspace {
    /// Adds a module that runs code of projects to analyse them.
    pub fn register_code(
        &self,
        cx: &mut ActivationContext<'_>,
        code: Rc<dyn RunsCode>,
    ) -> Result<(), ActivationError> {
        let key = format!("code:{}", cx.module());
        self.code.register(cx, &key, code)
    }

    /// Whether the user allows to run the code of the open project at `root`, unless they
    /// chose something else in the settings of a module.
    pub fn may_run_code(&self, root: &Path) -> bool {
        let state = self.state.borrow();
        let session = state.session_for_root(root);
        session.is_some_and(|session| state.may_run_code(session))
    }

    /// The question about a project for which the user has neither answered it nor chosen
    /// anything, with the id of its session. The active project comes first.
    pub(super) fn code_question(&self) -> Option<(u64, QuestionModel)> {
        let state = self.state.borrow();
        let unanswered = |session: &&Session| {
            session.configured.local.runs_code.is_none() && !state.may_run_code(session)
        };
        (std::iter::once(&state.active).chain(state.others.values()))
            .filter(unanswered)
            .find_map(|session| {
                let project = session.project()?;
                let runs: Vec<_> = (self.code.values().iter())
                    .filter(|code| {
                        !(code.call(|it| it.is_chosen(&project.root))).unwrap_or_default()
                    })
                    .flat_map(|code| runs(code, project))
                    .copied()
                    .collect();
                let above = folder_above(&project.root)
                    .map(|(_, name)| (ALLOW_FOLDER, format!("Allow for All in {name}")));
                let answers = [(ALLOW, "Allow".to_owned())]
                    .into_iter()
                    .chain(above)
                    .chain([(NOT_NOW, "Not Now".to_owned())]);
                let question = QuestionModel {
                    text: format!(
                        "May RetroWork run the code of {} to analyse it: {}?",
                        project.name,
                        listed(&runs)
                    ),
                    answers: answers
                        .map(|(id, label)| InputAction {
                            id,
                            label,
                            enabled: true,
                        })
                        .collect(),
                };
                (!runs.is_empty()).then_some((session.id, question))
            })
    }

    /// Keeps the answer to [`Self::code_question`] for the project of `session`. It counts
    /// at once.
    pub(super) fn answer_code_question(
        &self,
        session: u64,
        answer: &str,
        cx: &mut CommandContext<'_>,
    ) {
        {
            let mut state = self.state.borrow_mut();
            let Some(asked) = state.session_mut(session) else {
                return;
            };
            let configured = &mut asked.configured;
            configured.local.runs_code = Some(answer != NOT_NOW);
            self.keep_local(
                configured.local_path.as_deref(),
                &configured.local,
                cx.shell,
            );
            let folder = (asked.project())
                .filter(|_| answer == ALLOW_FOLDER)
                .and_then(|project| Some(folder_above(&project.root)?.0.to_owned()));
            state.code_folders.extend(folder);
        }
        cx.shell.trace_mut().record("project.code-answered", answer);
        self.configurations_changed(cx);
    }

    /// What is off in the active project, in words.
    fn code_off(&self) -> Vec<&'static str> {
        let Some(project) = self.project() else {
            return Vec::new();
        };
        (self.code.values().iter())
            .filter(|code| !runs(code, &project).is_empty())
            .flat_map(|code| off(code, &project.root))
            .collect()
    }

    /// Allows to run the code of the active project, and switches on what its modules
    /// still have off then.
    fn allow_code(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (session, project) = {
            let state = self.state.borrow();
            let open = (state.active.current.as_ref())
                .ok_or_else(|| CommandError::failed("no project is open"))?;
            (state.active.id, Arc::clone(&open.project))
        };
        self.answer_code_question(session, ALLOW, cx);
        for code in self.code.values() {
            if !runs(&code, &project).is_empty() && !off(&code, &project.root).is_empty() {
                code.call_with(cx, |it, cx| it.switch_on(&project.root, cx))??;
            }
        }
        Ok(())
    }

    fn code_label(&self) -> Option<StatusLabel> {
        let off = listed(&self.code_off());
        let first = off.chars().next()?;
        let text = format!(
            "{}{} are off",
            first.to_uppercase(),
            &off[first.len_utf8()..]
        );
        let mut label = StatusLabel::new(&text);
        label.parts = vec![StatusPart::icon("circle-slash", text, Tone::Muted)];
        let runs: Vec<_> = (self.project().iter())
            .flat_map(|project| {
                let code = self.code.values().into_iter();
                code.flat_map(|code| runs(&code, project).iter().copied())
            })
            .collect();
        label.detail = Some(format!(
            "The analysis is incomplete, and some errors do not show.\n\
             Click to let RetroWork run the code of this project: {}.",
            listed(&runs)
        ));
        Some(label)
    }
}

pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
) -> Result<(), ActivationError> {
    let allow = CommandId::literal(COMMAND_ALLOW);
    let title = "Allow Project to Run Its Code";
    let projects = Rc::clone(workspace);
    cx.register_command(
        CommandDefinition::new(allow.clone(), title, move |cx| projects.allow_code(cx))
            .available_when(|_, services, _| {
                let workspace = services
                    .get::<ProjectWorkspace>()
                    .ok_or("project service unavailable")?;
                if workspace.code_off().is_empty() {
                    return Err("nothing of the active project is off".into());
                }
                Ok(())
            }),
    )?;
    cx.command_keywords(&allow, &["macros", "checks", "trust"])?;
    let menu = MenuId::literal(MENU_CODE);
    cx.popup_menu(menu.clone(), "Project Code")?;
    cx.menu_item(menu.clone(), "allow", title, allow, None, 0)?;
    let shown = Rc::clone(workspace);
    cx.status_menu("status.code", 31, menu, move |_| shown.code_label())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_listed_as_in_a_sentence() {
        assert_eq!(listed(&[]), "");
        assert_eq!(listed(&["checks"]), "checks");
        assert_eq!(
            listed(&["build scripts", "macros", "checks"]),
            "build scripts, macros and checks"
        );
    }
}
