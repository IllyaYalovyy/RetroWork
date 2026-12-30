//! What the project trees do with files and folders: make them, rename and move
//! them, put them into the trash, tell their paths and lead to the file in the
//! editor.

use super::*;
use crate::files::{Delete, Destination, FindDestination, FindModule, MakeFolder};
use retrowork_editor::move_source;
use retrowork_platform::{Answer, DesktopRequest, FocusTarget, NamePart, NameRequest, Question};
use serde_json::{Value, json};

/// The projects plugin's command to create a file in a folder of a tree.
pub const COMMAND_NEW_FILE: &str = "projects.new-file";
const NEW_FOLDER: &str = "projects.new-folder";
/// Moves the selected file or folder into another folder.
const MOVE: &str = "projects.move-file";
const DELETE: &str = "projects.delete-file";
const COPY_PATH: &str = "projects.copy-path";
const COPY_RELATIVE_PATH: &str = "projects.copy-relative-path";
const OPEN_FOLDER: &str = "projects.open-containing-folder";
const COLLAPSE: &str = "projects.collapse-all";
/// Shows the file in the editor in its tree.
pub const COMMAND_SELECT_OPENED: &str = "projects.select-opened-file";
/// Shows the file or folder whose path is the argument in Files.
pub(super) const COMMAND_SHOW: &str = "projects.show-file";

/// The argument of a command for paths that is about the document in front, not about
/// the highlighted row.
const IN_FRONT: &str = "in-front";

/// Asks whether to move something to the trash, or to delete it for good if there is a
/// `problem` with that.
fn ask_deletion(
    item: Item,
    problem: Option<String>,
    cx: &mut CommandContext<'_>,
) -> Result<(), CommandError> {
    let (name, path) = (item.name(), item.path.display());
    let what = match item.is_folder {
        true => "the folder and everything in it",
        false => "the file",
    };
    let question = match &problem {
        None => Question {
            kind: "delete-file",
            title: format!("Delete {name}?"),
            detail: format!("This moves {what} to the trash.\n{path}"),
            agree: "Move to Trash",
            enter: Answer::Agree,
        },
        Some(problem) => Question {
            kind: "delete-for-good",
            title: format!("Delete {name} for good?"),
            detail: format!("{problem}. This deletes {what} for good.\n{path}"),
            agree: "Delete for Good",
            enter: Answer::Cancel,
        },
    };
    let for_good = problem.is_some();
    cx.confirm_action(question, move |cx| {
        let delete = Delete {
            path: item.path.clone().into(),
            for_good,
        };
        let deleted = move |deleted: Result<(), String>, cx: &mut CommandContext<'_>| {
            if deleted.is_ok() {
                cx.shell.close_files(&item.path);
                cx.shell.set_status(match for_good {
                    true => format!("Deleted {name}"),
                    false => format!("Moved {name} to the trash"),
                });
            }
            if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                workspace.files_changed(item.project);
            }
            match deleted {
                Err(reason) if !for_good => {
                    let problem = format!("The trash does not take {name}: {reason}");
                    if let Err(error) = ask_deletion(item, Some(problem), cx) {
                        cx.shell.report_failure(error.to_string());
                    }
                }
                Err(reason) => {
                    (cx.shell).report_failure(format!("Cannot delete {name}: {reason}"));
                }
                Ok(()) => {}
            }
        };
        cx.services.host().ask(delete, deleted).detach();
        Ok(())
    })
    .map_err(CommandError::failed)
}

/// The file of the document in front.
fn front_file(shell: &Shell) -> Result<&Path, String> {
    (shell.front_document().and_then(|open| open.backing_file()))
        .ok_or_else(|| "Open a file first".into())
}

/// The file or folder of a row.
struct Item {
    /// The open project that lists it.
    project: u64,
    root: PathBuf,
    /// Its own path, which for a link is not the path of the target.
    path: PathBuf,
    is_folder: bool,
}

impl Item {
    fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        name.to_string_lossy().into_owned()
    }

    /// `path` as it leads there from the folder of the project.
    fn within(&self, path: &Path) -> String {
        (path.strip_prefix(&self.root).unwrap_or(path).display()).to_string()
    }

    /// The question for another name. It does not say yet what becomes of the code that
    /// refers to it.
    fn name_request(&self) -> NameRequest {
        NameRequest {
            kind: "rename-file",
            title: format!("Rename {}", self.name()),
            detail: String::new(),
            confirm: "Rename",
            name: self.name(),
            selected: if self.is_folder {
                NamePart::All
            } else {
                NamePart::Stem
            },
            problem: None,
            is_secret: false,
            cancel: None,
            command: CommandId::literal(COMMAND_RENAME_FILE),
            args: self.args(),
        }
    }

    /// The question for another path. It starts with `path` and says what is wrong
    /// with that.
    fn path_request(&self, path: &Path, problem: Option<String>) -> NameRequest {
        NameRequest {
            kind: "move-file",
            title: format!("Move {}", self.name()),
            detail: format!(
                "Its new path in {}. References in code stay as they are.",
                self.root.display()
            ),
            confirm: "Move",
            name: self.within(path),
            selected: NamePart::Folder,
            problem,
            is_secret: false,
            cancel: None,
            command: CommandId::literal(MOVE),
            args: self.args(),
        }
    }

    fn check_writable(&self, shell: &Shell) -> Result<(), String> {
        let is_read_only = shell.is_read_only_source(&self.path);
        (!is_read_only)
            .then_some(())
            .ok_or_else(|| "Dependency source is read-only".to_owned())
    }

    fn args(&self) -> serde_json::Map<String, Value> {
        [("source".to_owned(), json!(self.path))]
            .into_iter()
            .collect()
    }

    /// The answer to a question about this item, if `cx` brings one.
    fn answer(&self, cx: &CommandContext<'_>) -> Result<Option<String>, CommandError> {
        if cx.args.is_none() {
            return Ok(None);
        }
        if Path::new(cx.string_arg("source")?) != self.path {
            return Err(CommandError::failed("The selected file has changed"));
        }
        Ok(Some(cx.string_arg("name")?.to_owned()))
    }
}

impl ProjectWorkspace {
    /// The file or folder of the highlighted row.
    fn item(&self) -> Result<Item, String> {
        const NONE: &str = "Select a file or folder";
        let state = self.state.borrow();
        let (session, local) = state.highlighted_item().ok_or(NONE)?;
        let root = &(session.current.as_ref().ok_or(NONE)?.project).root;
        let relative = navigation::file_id_path(local).ok_or(NONE)?;
        let is_folder = session.navigation.directory(local).is_some();
        if !is_folder && session.navigation.leaf(local).is_none() {
            return Err(NONE.into());
        }
        Ok(Item {
            project: session.id,
            root: root.clone(),
            path: root.join(relative).components().collect(),
            is_folder,
        })
    }

    /// The file or folder that the highlighted row stands for: its own, the file
    /// of a module or a build target, or the folder of a package or a project.
    /// There is none for dependencies, whose code is not the user's.
    pub fn highlighted_path(&self) -> Option<PathBuf> {
        self.highlighted_place().map(|(path, _)| path)
    }

    /// The folder of [`Self::highlighted_path`], or the one with the file there.
    pub(super) fn highlighted_folder(&self) -> Option<PathBuf> {
        let (path, is_folder) = self.highlighted_place()?;
        if is_folder {
            Some(path)
        } else {
            path.parent().map(Path::to_owned)
        }
    }

    /// The [`Self::highlighted_path`], and whether it is a folder.
    pub fn highlighted_place(&self) -> Option<(PathBuf, bool)> {
        if let Ok(item) = self.item() {
            return Some((item.path, item.is_folder));
        }
        let state = self.state.borrow();
        let (session, local) = state.highlighted_item()?;
        let project = &session.current.as_ref()?.project;
        if local == PROJECT_NODE {
            return Some((project.root.clone(), true));
        }
        if let Some(unit) = project
            .units
            .iter()
            .find(|unit| unit_node(&unit.id) == local)
        {
            return Some((unit.manifest.parent()?.to_owned(), true));
        }
        match packages::dependency(project, local) {
            Some(_) => None,
            None => Some((self.row_file(session, local)?, false)),
        }
    }

    /// The folder for a new file: the highlighted one, or the one with the
    /// highlighted file, or else the folder of the project.
    fn target_folder(&self) -> Result<PathBuf, String> {
        match self.item() {
            Ok(item) if item.is_folder => Ok(item.path),
            Ok(item) => Ok((item.path.parent().unwrap_or(&item.root)).to_owned()),
            Err(_) => (self.project())
                .map(|project| project.root.clone())
                .ok_or_else(|| "Open a project first".into()),
        }
    }

    /// Asks for the name of a file or folder, and with an answer creates it.
    /// The name can lead through folders, which are created as well.
    fn create(&self, is_folder: bool, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        if cx.args.is_none() {
            let directory = self.target_folder().map_err(CommandError::failed)?;
            cx.shell
                .ask_name(creation_request(is_folder, as_text(&directory)?));
            return Ok(());
        }
        let name = cx.string_arg("name")?.to_owned();
        let path = PathBuf::from(name.trim());
        let normal = |part| matches!(part, std::path::Component::Normal(_));
        if path.as_os_str().is_empty() || !path.components().all(normal) {
            return Err(CommandError::failed("Enter a name, such as `parser.rs`"));
        }
        let directory = cx.string_arg("directory")?;
        let request = NameRequest {
            name,
            ..creation_request(is_folder, directory)
        };
        let question = MakeFolder {
            directory: directory.into(),
            name: path,
            is_folder,
        };
        let made = move |made: Result<PathBuf, String>, cx: &mut CommandContext<'_>| {
            let path = match made {
                Ok(path) => path,
                Err(problem) => return ask_again(request, problem, cx.shell),
            };
            if !is_folder {
                let command = CommandId::literal(retrowork_editor::COMMAND_NEW_FILE);
                cx.shell.run_command(command, Some(json!({ "path": path })));
                return;
            }
            cx.shell.set_status(format!("Created {}", path.display()));
            if let Some(workspace) = cx.services.get::<Self>()
                && let Some(project) = workspace.project_with(&path)
            {
                workspace.files_changed(project);
            }
        };
        cx.services.host().ask(question, made).detach();
        Ok(())
    }

    /// The open project whose folder holds `path`.
    fn project_with(&self, path: &Path) -> Option<u64> {
        let state = self.state.borrow();
        (std::iter::once(&state.active).chain(state.others.values()))
            .filter_map(|session| Some((session.id, &session.current.as_ref()?.project.root)))
            .filter(|(_, root)| path.starts_with(root))
            .max_by_key(|(_, root)| root.components().count())
            .map(|(id, _)| id)
    }

    /// The highlighted file or folder, if it can get another path.
    fn movable(&self) -> Result<Item, String> {
        let mut item = self.item()?;
        if item.path == item.root {
            return Err("The folder of an open project cannot be renamed here".into());
        }
        let state = self.state.borrow();
        let (session, local) = state.highlighted_item().expect("the item has a row");
        item.path = session.navigation.movable(local)?;
        if item.path.to_str().is_none() {
            return Err("Selected file path is not UTF-8".into());
        }
        Ok(item)
    }

    /// What gets another name with the highlighted row: the file or folder that has
    /// the name of its module, or else its own.
    fn renamable(&self) -> Result<Item, String> {
        let state = self.state.borrow();
        let module = state.highlighted_item().and_then(|(session, local)| {
            let project = &session.current.as_ref()?.project;
            let path = self.module_name_file(project, local)?;
            Some(Item {
                project: session.id,
                root: project.root.clone(),
                // Else the module has the name of the folder with its source.
                is_folder: self.module_file(project, local).as_ref() != Some(&path),
                path,
            })
        });
        drop(state);
        module.map_or_else(|| self.movable(), Ok)
    }

    /// Asks for another name or path of `item`. If the question does not say yet what
    /// becomes of the code that refers to it, that follows once it is known.
    fn ask_about(&self, item: &Item, request: NameRequest, cx: &mut CommandContext<'_>) {
        cx.shell.ask_name(request.clone());
        // This ends the search for a question that is no longer open.
        *self.explaining.borrow_mut() = request.detail.is_empty().then(|| {
            let explain = move |module: Option<PathBuf>, cx: &mut CommandContext<'_>| {
                let Some(workspace) = cx.services.get::<Self>() else {
                    return;
                };
                let detail = match workspace.references(module.as_deref()) {
                    Ok(_) => "The code that refers to it changes, too. You see that first.".into(),
                    Err(stays) => stays,
                };
                cx.shell
                    .change_name_request(NameRequest { detail, ..request });
            };
            (cx.services.host()).ask(FindModule(item.path.clone()), explain)
        });
    }

    /// Asks for another name, and with an answer gives it to the highlighted module,
    /// file or folder.
    fn rename(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let item = self.renamable().map_err(CommandError::failed)?;
        let request = item.name_request();
        let Some(name) = item.answer(cx)? else {
            self.ask_about(&item, request, cx);
            return Ok(());
        };
        let mut parts = Path::new(&name).components();
        let is_name =
            matches!(parts.next(), Some(std::path::Component::Normal(part)) if part == &*name);
        if !is_name || name.contains('\0') {
            return Err(CommandError::failed("Enter a name without a folder"));
        }
        let destination = item.path.with_file_name(&name);
        let request = NameRequest { name, ..request };
        find_destination(item, destination, false, request, cx, Self::move_to);
        Ok(())
    }

    /// Asks for another path, and with an answer moves the highlighted file or
    /// folder there. A folder that is there already gets it under its old name.
    fn relocate(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let item = self.movable().map_err(CommandError::failed)?;
        let request = item.path_request(&item.path, None);
        let Some(name) = item.answer(cx)? else {
            self.ask_about(&item, request, cx);
            return Ok(());
        };
        let mut destination = item.root.join(name.trim());
        let names_folder = name.trim().ends_with('/');
        if names_folder && destination != item.path {
            destination.push(item.path.file_name().unwrap_or_default());
        }
        let request = NameRequest { name, ..request };
        find_destination(item, destination, !names_folder, request, cx, Self::move_to);
        Ok(())
    }

    /// Gives `item` another path. The code that refers to its module can change with the
    /// name. Open editors follow it with their text and history, and so does its row.
    fn move_to(
        &self,
        item: Item,
        Destination { path, parts }: Destination,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        let references = self.references(parts.first().map(|(source, _)| &**source));
        let alone = move |cx: &mut CommandContext<'_>| move_source(&item.path, &path, cx);
        match references {
            Ok(references) => {
                let projects = Caller::now();
                let alone = move |cx: &mut CommandContext<'_>| projects.call_with(cx, alone)?;
                references.call_with(cx, |it, cx| it.rename(parts, Box::new(alone), cx))?
            }
            Err(_) => alone(cx),
        }
    }

    /// Asks whether to move the file or folder of the row `node` into the folder
    /// of the row `into`, where the pointer let go of it.
    pub(super) fn drop_item(
        &self,
        node: &str,
        into: &str,
        cx: &mut CommandContext<'_>,
    ) -> Result<(), CommandError> {
        self.pick(into)?;
        let folder = self.target_folder().map_err(CommandError::failed)?;
        as_text(&folder)?;
        self.pick(node)?;
        let item = self.movable().map_err(CommandError::failed)?;
        if item.path.parent() == Some(&*folder) || folder.starts_with(&item.path) {
            return Ok(());
        }
        let destination = folder.join(item.path.file_name().unwrap_or_default());
        let request = item.path_request(&destination, None);
        let confirm =
            move |_: &Self, item: Item, found: Destination, cx: &mut CommandContext<'_>| {
                let into = folder.file_name().unwrap_or_default().to_string_lossy();
                let question = Question {
                    kind: "move-file",
                    title: format!("Move {} into {into}?", item.name()),
                    detail: folder.display().to_string(),
                    agree: "Move",
                    enter: retrowork_platform::Answer::Agree,
                };
                cx.confirm_action(question, move |cx| {
                    let workspace = cx.services.get::<Self>();
                    let workspace =
                        workspace.ok_or_else(|| CommandError::failed("Projects is closed"))?;
                    workspace.move_to(item, found, cx)
                })
                .map_err(CommandError::failed)
            };
        find_destination(item, destination, false, request, cx, confirm);
        Ok(())
    }

    /// Asks whether to delete the highlighted file or folder, and closes its documents
    /// once that is done.
    fn delete(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let item = self.item().map_err(CommandError::failed)?;
        if item.path == item.root {
            return Err(CommandError::failed(
                "The folder of an open project cannot be deleted here",
            ));
        }
        let edited = cx.shell.documents().iter().find(|document| {
            (document.backing_file()).is_some_and(|file| file.starts_with(&item.path))
                && (document.provider.session()).is_some_and(|session| session.status().dirty)
        });
        if let Some(document) = edited {
            return Err(CommandError::failed(format!(
                "Save or undo the changes in {} first",
                document.title
            )));
        }
        let computer = cx.shell.computer();
        let on = || (computer.name.as_ref()).map_or("this computer".into(), Clone::clone);
        let problem = (computer.lacks_trash).then(|| format!("There is no trash on {}", on()));
        ask_deletion(item, problem, cx)
    }

    /// The path that a command is about, whether it is a folder, and the project it is in.
    fn path_meant(
        &self,
        cx: &CommandContext<'_>,
    ) -> Result<(PathBuf, bool, Option<PathBuf>), CommandError> {
        if cx.args.and_then(Value::as_str) == Some(IN_FRONT) {
            let file = front_file(cx.shell).map_err(CommandError::failed)?;
            let project = cx.shell.named_folders().around(file);
            let project = project.map(|(root, _)| root.to_owned());
            return Ok((file.to_owned(), false, project));
        }
        let item = self.item().map_err(CommandError::failed)?;
        Ok((item.path, item.is_folder, Some(item.root)))
    }

    fn copy_path(&self, relative: bool, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (whole, _, project) = self.path_meant(cx)?;
        let within = (project.as_ref()).and_then(|project| whole.strip_prefix(project).ok());
        let path =
            (within.filter(|path| relative && !path.as_os_str().is_empty())).unwrap_or(&whole);
        let text = path.display().to_string();
        cx.shell.set_status(format!("Copied {text}"));
        cx.shell.ask_desktop(DesktopRequest::Copy(text));
        Ok(())
    }

    fn open_containing_folder(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (path, is_folder, _) = self.path_meant(cx)?;
        let folder = match path.parent() {
            Some(parent) if !is_folder => parent.to_owned(),
            _ => path,
        };
        cx.shell.ask_desktop(DesktopRequest::Open(folder));
        Ok(())
    }

    /// Closes every folder of a tree below its projects.
    fn collapse_all(&self, tree: &TreeModel) {
        fn open(rows: &[TreeNode], ids: &mut Vec<String>) {
            for row in rows.iter().filter(|row| row.is_folder && row.expanded) {
                ids.push(row.id.clone());
                open(&row.children, ids);
            }
        }
        let mut ids = Vec::new();
        for root in &tree.roots {
            open(&root.children, &mut ids);
        }
        let mut state = self.state.borrow_mut();
        for (project, local) in ids.iter().filter_map(|id| follow::split_node(id)) {
            if let Some(session) = state.session_mut(project) {
                session.set_open(local.to_owned(), false);
            }
        }
        // Else the row of the active document would open them again.
        state.follow.pick();
    }

    /// Shows the file in the editor in the tree and gives that the keyboard.
    fn select_opened(&self, cx: &mut CommandContext<'_>) {
        let view = show_tree(cx.shell);
        self.highlight(None, view, cx);
    }

    /// Highlights the row of the file or folder `wanted` in `view`, or that of the file
    /// in the editor, and gives the tree the keyboard.
    fn highlight(&self, wanted: Option<PathBuf>, view: ViewId, cx: &mut CommandContext<'_>) {
        cx.shell.request_focus(FocusTarget::ViewTree(view));
        self.state.borrow_mut().follow = follow::Follow::new(wanted, cx.shell);
        self.follow(cx);
    }

    /// Adds the commands for files and folders to the menus of both trees.
    pub(super) fn contribute_files(
        cx: &mut ActivationContext<'_>,
        workspace: &Rc<Self>,
        trees: [(&'static str, Rc<TreeView>); 2],
    ) -> Result<(), ActivationError> {
        type Run = fn(&ProjectWorkspace, &mut CommandContext<'_>) -> Result<(), CommandError>;
        type Usable = fn(&ProjectWorkspace, &Shell) -> Result<(), String>;
        let creates: Usable = |workspace, _| workspace.target_folder().map(drop);
        let selected: Usable = |workspace, _| workspace.item().map(drop);
        let movable: Usable = |workspace, shell| workspace.movable()?.check_writable(shell);
        let renamable: Usable = |workspace, shell| workspace.renamable()?.check_writable(shell);
        let commands: [(&'static str, &'static str, Run, Usable); 9] = [
            (
                COMMAND_NEW_FILE,
                "New File",
                |w, cx| w.create(false, cx),
                creates,
            ),
            (
                NEW_FOLDER,
                "New Folder",
                |w, cx| w.create(true, cx),
                creates,
            ),
            (
                COMMAND_RENAME_FILE,
                "Rename File or Folder",
                |w, cx| w.rename(cx),
                renamable,
            ),
            (MOVE, "Move File or Folder", |w, cx| w.relocate(cx), movable),
            (DELETE, "Delete", |w, cx| w.delete(cx), selected),
            (
                COPY_PATH,
                "Copy Path",
                |w, cx| w.copy_path(false, cx),
                selected,
            ),
            (
                COPY_RELATIVE_PATH,
                "Copy Relative Path",
                |w, cx| w.copy_path(true, cx),
                selected,
            ),
            (
                OPEN_FOLDER,
                "Open Containing Folder",
                |w, cx| w.open_containing_folder(cx),
                selected,
            ),
            (
                COMMAND_SELECT_OPENED,
                "Select Opened File",
                |w, cx| {
                    w.select_opened(cx);
                    Ok(())
                },
                |_, shell| {
                    let file = shell.active_document().and_then(|open| open.backing_file());
                    file.map(drop).ok_or_else(|| "Open a file first".into())
                },
            ),
        ];
        for (id, title, run, usable) in commands {
            let (running, asked) = (Rc::clone(workspace), Rc::clone(workspace));
            cx.register_command(
                CommandDefinition::new(CommandId::literal(id), title, move |cx| run(&running, cx))
                    .available_when(move |shell, _, args| {
                        if args.and_then(Value::as_str) == Some(IN_FRONT) {
                            return front_file(shell).map(drop);
                        }
                        usable(&asked, shell)
                    }),
            )?;
        }
        cx.key_binding("alt-f1", CommandId::literal(COMMAND_SELECT_OPENED), None)?;
        let shown = Rc::clone(workspace);
        let show = CommandId::literal(COMMAND_SHOW);
        let show = CommandDefinition::new(show, "Show in Files", move |cx| {
            let path = (cx.args.and_then(Value::as_str))
                .ok_or_else(|| CommandError::InvalidArguments("the path of a file".into()))?;
            let (path, view) = (PathBuf::from(path), ViewId::literal(VIEW_FILES));
            cx.shell.show_view(view.clone());
            shown.highlight(Some(path), view, cx);
            Ok(())
        });
        cx.register_command(show.requires_arguments())?;
        let projects = Rc::clone(workspace);
        cx.command(CommandId::literal(COLLAPSE), "Collapse All", move |cx| {
            let tree = trees.iter().find(|(view, _)| cx.shell.is_view_shown(view));
            match tree.map(|(_, tree)| tree.content(cx.shell)) {
                Some(ViewContent::Tree(tree)) => projects.collapse_all(&tree),
                _ => return Err(CommandError::failed("Show Files or Projects first")),
            }
            Ok(())
        })?;
        let items = [
            ("new-file", "New File…", COMMAND_NEW_FILE, 100, None),
            ("new-folder", "New Folder…", NEW_FOLDER, 101, None),
            (
                "rename-file",
                "Rename…",
                COMMAND_RENAME_FILE,
                200,
                Some("f2"),
            ),
            ("move-file", "Move…", MOVE, 201, None),
            ("delete-file", "Delete…", DELETE, 202, Some("delete")),
            ("copy-path", "Copy Path", COPY_PATH, 300, Some("ctrl-c")),
            (
                "copy-relative-path",
                "Copy Relative Path",
                COPY_RELATIVE_PATH,
                301,
                None,
            ),
            (
                "open-containing-folder",
                "Open Containing Folder",
                OPEN_FOLDER,
                302,
                None,
            ),
        ];
        let tab = [
            ("show-file", "Show in Tree", COMMAND_SELECT_OPENED, None),
            ("copy-path", "Copy Path", COPY_PATH, Some(IN_FRONT)),
            (
                "copy-relative-path",
                "Copy Relative Path",
                COPY_RELATIVE_PATH,
                Some(IN_FRONT),
            ),
            (
                "open-containing-folder",
                "Open Containing Folder",
                OPEN_FOLDER,
                Some(IN_FRONT),
            ),
        ];
        for (order, (id, title, command, about)) in (500..).zip(tab) {
            let command = CommandId::literal(command);
            cx.context_menu_item(
                MenuContext::Tab,
                id,
                title,
                command,
                about.map(Value::from),
                order,
            )?;
        }
        for view in [VIEW_TREE, VIEW_FILES] {
            let context = MenuContext::TreeNode(ViewId::literal(view));
            for (id, title, command, order, key) in items {
                let command = CommandId::literal(command);
                cx.context_menu_item(context.clone(), id, title, command, None, order)?;
                if let Some(key) = key {
                    cx.context_menu_key(&context, id, key)?;
                }
            }
            let files = view == VIEW_FILES;
            let buttons = [
                (files, "file-plus", COMMAND_NEW_FILE),
                (files, "folder-plus", NEW_FOLDER),
                (true, "crosshair", COMMAND_SELECT_OPENED),
                (true, "chevrons-down-up", COLLAPSE),
                (!files, "refresh-cw", COMMAND_RELOAD),
            ];
            let buttons = buttons.into_iter().filter(|(shown, ..)| *shown);
            for (order, (_, icon, command)) in buttons.enumerate() {
                let command = CommandId::literal(command);
                cx.view_action(ViewId::literal(view), icon, command, None, order as i32)?;
            }
        }
        Ok(())
    }
}

/// Brings Files to the front, unless the user works in Projects.
pub(super) fn show_tree(shell: &mut Shell) -> ViewId {
    let projects = shell.is_view_shown(VIEW_TREE);
    let view = ViewId::literal(if projects { VIEW_TREE } else { VIEW_FILES });
    shell.show_view(view.clone());
    view
}

/// The question for the name of a new file or folder.
fn creation_request(is_folder: bool, directory: &str) -> NameRequest {
    let (kind, title, command) = match is_folder {
        true => ("new-folder", "New Folder", NEW_FOLDER),
        false => ("new-file", "New File", COMMAND_NEW_FILE),
    };
    let args = [("directory".to_owned(), json!(directory))];
    NameRequest {
        kind,
        title: title.into(),
        detail: format!("In {directory}"),
        confirm: "Create",
        name: String::new(),
        selected: NamePart::Stem,
        problem: None,
        is_secret: false,
        cancel: None,
        command: CommandId::literal(command),
        args: args.into_iter().collect(),
    }
}

/// Asks once more for a name, because the one in `request` cannot be used.
pub(crate) fn ask_again(request: NameRequest, problem: String, shell: &mut Shell) {
    let request = refused(request, problem, shell);
    shell.ask_name(request);
}

/// The question once more, with what is wrong with the name in it.
fn refused(request: NameRequest, problem: String, shell: &mut Shell) -> NameRequest {
    shell.trace_mut().record("name.refused", &problem);
    NameRequest {
        problem: Some(problem),
        ..request
    }
}

/// The path of a folder that gets a file or folder.
fn as_text(folder: &Path) -> Result<&str, CommandError> {
    (folder.to_str()).ok_or_else(|| CommandError::failed("The path of this folder is not UTF-8"))
}

/// Finds out whether `item` can have the path `wanted`, and goes on with `then` if it
/// has another one. It can go into a folder that is there if `goes_into`. If it cannot
/// have the path, the user is asked once more with `request`.
fn find_destination(
    item: Item,
    wanted: PathBuf,
    goes_into: bool,
    request: NameRequest,
    cx: &CommandContext<'_>,
    then: impl FnOnce(
        &ProjectWorkspace,
        Item,
        Destination,
        &mut CommandContext<'_>,
    ) -> Result<(), CommandError>
    + 'static,
) {
    let question = FindDestination {
        root: item.root.clone(),
        source: item.path.clone(),
        path: wanted,
        goes_into,
    };
    let found = move |found, cx: &mut CommandContext<'_>| {
        let Some(workspace) = cx.services.get::<ProjectWorkspace>() else {
            return;
        };
        let destination = match found {
            Ok(Some(destination)) => destination,
            Ok(None) => return,
            Err(problem) => {
                let request = refused(request, problem, cx.shell);
                return workspace.ask_about(&item, request, cx);
            }
        };
        if let Err(error) = then(&workspace, item, destination, cx) {
            cx.shell.report_failure(error.to_string());
        }
    };
    cx.services.host().ask(question, found).detach();
}
