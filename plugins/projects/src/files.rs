//! What the project trees do with files and folders: make them, move them to
//! the trash, tell their paths and lead to the file in the editor.

use super::*;
use retrowork_platform::{DesktopRequest, FocusTarget, NameRequest, Question};
use serde_json::json;

/// The projects plugin's command to create a file in a folder of a tree.
pub const COMMAND_NEW_FILE: &str = "projects.new-file";
const NEW_FOLDER: &str = "projects.new-folder";
const DELETE: &str = "projects.delete-file";
const COPY_PATH: &str = "projects.copy-path";
const COPY_RELATIVE_PATH: &str = "projects.copy-relative-path";
const OPEN_FOLDER: &str = "projects.open-containing-folder";
const COLLAPSE: &str = "projects.collapse-all";
/// Shows the file in the editor in its tree.
pub const COMMAND_SELECT_OPENED: &str = "projects.select-opened-file";

/// The file or folder of a row.
struct Item {
    /// The open project that lists it.
    project: u64,
    root: PathBuf,
    /// Its own path, which for a link is not the path of the target.
    path: PathBuf,
    is_folder: bool,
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
    fn create(&self, folder: bool, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let (kind, title, command) = if folder {
            ("new-folder", "New Folder", NEW_FOLDER)
        } else {
            ("new-file", "New File", COMMAND_NEW_FILE)
        };
        if cx.args.is_none() {
            let directory = self.target_folder().map_err(CommandError::failed)?;
            let args = [("directory".to_owned(), json!(directory))];
            cx.shell.ask_name(NameRequest {
                kind,
                title: title.into(),
                detail: format!("In {}", directory.display()),
                confirm: "Create",
                name: String::new(),
                keeps_extension: true,
                command: CommandId::literal(command),
                args: args.into_iter().collect(),
            });
            return Ok(());
        }
        let name = PathBuf::from(cx.string_arg("name")?.trim());
        let normal = |part| matches!(part, std::path::Component::Normal(_));
        if name.as_os_str().is_empty() || !name.components().all(normal) {
            return Err(CommandError::failed("Enter a name, such as `parser.rs`"));
        }
        let path = Path::new(cx.string_arg("directory")?).join(name);
        if path.symlink_metadata().is_ok() {
            let error = format!("{} exists already", path.display());
            return Err(CommandError::failed(error));
        }
        let folders = if folder { Some(&*path) } else { path.parent() };
        if let Some(folders) = folders {
            std::fs::create_dir_all(folders).map_err(|error| {
                CommandError::failed(format!("Cannot create {}: {error}", folders.display()))
            })?;
        }
        if folder {
            cx.shell.set_status(format!("Created {}", path.display()));
            if let Some(project) = self.project_with(&path) {
                self.files_changed(project, cx);
            }
        } else {
            let command = CommandId::literal(retrowork_editor::COMMAND_NEW_FILE);
            cx.shell.run_command(command, Some(json!({ "path": path })));
        }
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

    /// Asks whether to move the highlighted file or folder to the trash, and
    /// closes its documents once that is done.
    fn delete(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let Item {
            project,
            root,
            path,
            is_folder,
        } = self.item().map_err(CommandError::failed)?;
        if path == root {
            return Err(CommandError::failed(
                "The folder of an open project cannot be deleted here",
            ));
        }
        let edited = cx.shell.documents().iter().find(|document| {
            (document.backing_file()).is_some_and(|file| file.starts_with(&path))
                && (document.provider.session()).is_some_and(|session| session.status().dirty)
        });
        if let Some(document) = edited {
            return Err(CommandError::failed(format!(
                "Save or undo the changes in {} first",
                document.title
            )));
        }
        let name = path.file_name().unwrap_or(path.as_os_str()).to_owned();
        let name = name.to_string_lossy().into_owned();
        let what = if is_folder {
            "the folder and everything in it"
        } else {
            "the file"
        };
        let question = Question {
            kind: "delete-file",
            title: format!("Delete {name}?"),
            detail: format!("This moves {what} to the trash.\n{}", path.display()),
            agree: "Move to Trash",
            enter: retrowork_platform::Answer::Agree,
        };
        cx.confirm_action(question, move |cx| {
            let inbox = cx.services.inbox();
            std::thread::Builder::new()
                .name("project-trash".into())
                .spawn(move || {
                    let result = trash(&path);
                    let _ = inbox.post_blocking(Box::new(move |cx| {
                        match result {
                            Ok(()) => {
                                cx.shell.close_files(&path);
                                cx.shell.set_status(format!("Moved {name} to the trash"));
                            }
                            Err(error) => {
                                let error = format!("Cannot delete {name}: {error}");
                                cx.shell.output().append(&error, Tone::Error);
                                cx.shell.set_status(error);
                            }
                        }
                        if let Some(workspace) = cx.services.get::<ProjectWorkspace>() {
                            workspace.files_changed(project, cx);
                        }
                    }));
                })
                .map(drop)
                .map_err(|error| CommandError::failed(error.to_string()))
        })
        .map_err(CommandError::failed)
    }

    fn copy_path(&self, relative: bool, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let item = self.item().map_err(CommandError::failed)?;
        let path = match item.path.strip_prefix(&item.root) {
            Ok(path) if relative && !path.as_os_str().is_empty() => path,
            _ => &item.path,
        };
        let text = path.display().to_string();
        cx.shell.set_status(format!("Copied {text}"));
        cx.shell.ask_desktop(DesktopRequest::Copy(text));
        Ok(())
    }

    fn open_containing_folder(&self, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let item = self.item().map_err(CommandError::failed)?;
        let folder = match item.path.parent() {
            Some(parent) if !item.is_folder => parent.to_owned(),
            _ => item.path,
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
        cx.shell.request_focus(FocusTarget::ViewTree(view));
        self.state.borrow_mut().follow = follow::Follow::default();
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
        let commands: [(&'static str, &'static str, Run, Usable); 7] = [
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
                    .available_when(move |shell, _, _| usable(&asked, shell)),
            )?;
        }
        cx.key_binding("alt-f1", CommandId::literal(COMMAND_SELECT_OPENED), None)?;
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
                "Rename File…",
                COMMAND_RENAME_FILE,
                200,
                Some("f2"),
            ),
            ("delete-file", "Delete…", DELETE, 201, Some("delete")),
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

/// Moves `path` to the trash of the desktop, which can bring it back.
fn trash(path: &Path) -> Result<(), String> {
    let output = std::process::Command::new("gio")
        .args(["trash", "--"])
        .arg(path)
        .output()
        .map_err(|error| format!("the `gio` program of the desktop did not start: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}
