//! Shells in the folders of projects, and a command that opens one in a terminal
//! of the desktop.

use std::time::Instant;

use retrowork_host::{RawPath, task::ProcessSpec, work::Told};
use retrowork_platform::{DocumentId, SettingDefinition};

use super::*;
use crate::{
    FindTerminalCommand, ShellPlace, TerminalCommand,
    terminal::{OpenTerminal, Runs},
};

const TITLE: &str = "Open in External Terminal";
pub(super) fn contribute(
    cx: &mut ActivationContext<'_>,
    workspace: &Rc<ProjectWorkspace>,
    menu: MenuId,
    context: MenuContext,
) -> Result<(), ActivationError> {
    let executable = cx.setting(
        SettingDefinition::new(
            "terminal.executable",
            String::new(),
            "The program that Open in External Terminal starts. Leave empty for the first \
             one that is installed.",
        )
        .user_only(),
    )?;
    let arguments = cx.setting(
        SettingDefinition::new(
            "terminal.arguments",
            Vec::<String>::new(),
            "The arguments of that program, before the command of the shell. The argument \
             {directory} stands for the folder.",
        )
        .user_only(),
    )?;
    let command = CommandId::literal("projects.open-in-terminal");
    let workspace = workspace.clone();
    cx.register_command(
        CommandDefinition::new(command.clone(), TITLE, move |cx| {
            workspace.open_terminal(executable.get(), arguments.get(), cx)
        })
        .available_when(|_, services, args| {
            let workspace = services
                .get::<ProjectWorkspace>()
                .ok_or("Project service unavailable")?;
            workspace.selected_shell_place(args).map(drop)
        })
        .in_context_when_available(),
    )?;
    cx.menu_item(menu, "open-in-terminal", TITLE, command.clone(), None, 200)?;
    for context in [context, MenuContext::TreeNode(ViewId::literal(VIEW_FILES))] {
        cx.context_menu_item(
            context,
            "open-in-terminal",
            TITLE,
            command.clone(),
            Some(serde_json::json!({ "tree": true })),
            303,
        )?;
    }
    Ok(())
}

/// Shows a program in a terminal.
pub(super) type StartProgram = Rc<dyn Fn(TerminalProgram, &mut Shell)>;

/// A place in a text: the document, its revision and the caret.
pub(super) type Caret = (DocumentId, u64, TextPoint);

/// Where the user is in the text in front.
pub(super) fn caret(shell: &Shell) -> Option<Caret> {
    let document = shell.active_document()?;
    let session = document.provider.session()?;
    Some((document.id, session.revision(), shell.cursor(document.id)?))
}

fn from_tree(args: Option<&serde_json::Value>) -> bool {
    args.and_then(|args| args.get("tree"))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

impl Session {
    pub(super) fn shell_place(&self, folder: Option<PathBuf>) -> ShellPlace {
        let current = self.current.as_ref();
        let facts = &self.configured.facts;
        ShellPlace {
            folder: folder.map(RawPath::from),
            project: current.map(|current| (current.project.clone(), facts.clone())),
        }
    }
}

impl ProjectWorkspace {
    /// The place for a new shell: the folder of the active project, or the home
    /// folder of the user without one.
    pub fn shell_place(&self) -> ShellPlace {
        let session = &self.state.borrow().active;
        let current = session.current.as_ref();
        session.shell_place(current.map(|current| current.project.root.clone()))
    }

    /// The place for a shell where the user is in the project trees: the selected
    /// folder, or else the one of the project. If `args` say that the user chose
    /// this for a row of a tree, it is the folder of that row or of its file.
    pub fn selected_shell_place(
        &self,
        args: Option<&serde_json::Value>,
    ) -> Result<ShellPlace, String> {
        let state = self.state.borrow();
        if from_tree(args) {
            let folder = self.highlighted_folder();
            let row = state.highlighted_item();
            let (folder, (session, _)) = folder.zip(row).ok_or("Select a file or folder")?;
            return Ok(session.shell_place(Some(folder)));
        }
        let session = &state.active;
        let project = session.current.as_ref().ok_or("Open a project first")?;
        let selected = (session.selected.as_deref())
            .and_then(|row| row.split_once('/'))
            .and_then(|(_, local)| session.navigation.directory(local));
        let folder = selected.unwrap_or(&project.project.root).to_owned();
        Ok(session.shell_place(Some(folder)))
    }

    fn open_terminal(
        &self,
        executable: String,
        arguments: Vec<String>,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        if Rc::strong_count(&self.terminal_launches) > LIMIT {
            return Err(CommandError::failed(
                "Too many external terminal launchers are still running",
            ));
        }
        let place = (self.selected_shell_place(cx.args)).map_err(CommandError::failed)?;
        let slot = Rc::clone(&self.terminal_launches);
        // The terminal is on the desktop of the user, and its shell beside the files.
        let desktop = cx.services.own_host();
        let asked = cx
            .services
            .host()
            .ask(place.shell(None), move |command, cx| {
                let TerminalCommand { folder, words, .. } = match command {
                    Ok(command) => command,
                    Err(error) => return report_error(&error, cx.shell),
                };
                let shown = folder.display().to_string();
                let open = OpenTerminal {
                    executable,
                    arguments,
                    folder,
                    command: words,
                };
                let running = desktop.start(open, move |told, cx| {
                    let _counted = &slot;
                    match told {
                        Told::Event(()) => {
                            (cx.shell.trace_mut()).record("terminal.started", shown.clone());
                            (cx.shell).set_status(format!("Started terminal launcher for {shown}"));
                        }
                        Told::Ended(Ok(())) => {}
                        Told::Ended(Err(error)) => report_error(&error, cx.shell),
                    }
                });
                running.detach();
            });
        asked.detach();
        Ok(())
    }
}

fn report_error(error: &str, shell: &mut Shell) {
    let message = format!("{TITLE}: {error}");
    shell.trace_mut().record("terminal.failed", &message);
    shell.report_failure(message);
}

/// A program of a project that runs in a terminal.
pub struct TerminalProgram {
    /// What it is called.
    pub title: String,
    /// When the user asked for it.
    pub asked_at: Instant,
    /// Whether the caret is still where it was then, so that what the user types
    /// next is for the program.
    pub takes_keyboard: bool,
    pub(super) caret: Option<Caret>,
    pub(super) place: ShellPlace,
    pub(super) spec: ProcessSpec,
}

impl TerminalProgram {
    /// Asks how to start it.
    pub fn command(self) -> FindTerminalCommand {
        FindTerminalCommand {
            place: self.place,
            runs: Runs::Program(Box::new(self.spec)),
        }
    }
}

const LIMIT: usize = 32;
