//! Bundled RetroWork module that keeps the texts that files had.
//!
//! Each time a file that is open is saved, or another program changes it, the text it
//! had and the one it has now are kept in a folder of the application's own, outside of
//! the project. `local-history.days` says for how long.
//!
//! The texts of files are kept too that the application changes without opening them.
//!
//! **Local History** shows a file beside one of these texts, as a review of one file:
//! it can be edited there, and single changes can be undone. **Older Version** and
//! **Newer Version** go from one text to the next, and **Restore This Version** gives
//! the file all of the text again.

#![cfg_attr(not(test), deny(clippy::disallowed_methods, clippy::disallowed_types))]

mod keep;
mod store;
mod versions;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
    time::SystemTime,
};

use retrowork_editor::{DOCUMENT_SOURCE, DefaultStyle};
use retrowork_host::work::{Told, Works};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandDefinition, CommandError, CommandId,
    Dependency, DocumentFactory, DocumentId, DocumentKind, DocumentObserver, MenuContext, MenuId,
    Module, ModuleManifest, OpenRequest, OpenedDocument, Setting, SettingDefinition, Shell, Tone,
    ViewId,
    core::MENU_FILE,
    document_file::moved_path,
    document_session::DocumentSession,
    host::{Host, Running},
};
use retrowork_projects::{ProjectWorkspace, VIEW_FILES, VIEW_TREE};
use ropey::Rope;
use semver::Version;
use serde_json::Value;

use keep::{Job, KeepVersions, Kept, ReadPresent, Reply};
use versions::Versions;

/// Module id.
pub const MODULE_ID: &str = "retrowork.local-history";
/// Kind of the documents that show a file beside a text it had. The resource is the
/// path of the file.
pub const DOCUMENT_HISTORY: &str = "local-history.file";
/// Shows the texts that a file had: the one in front or, with the argument `"tree"`,
/// that of the highlighted row of a project tree.
pub const COMMAND_SHOW: &str = "local-history.show";
/// Compares with the text before the one that the file is compared with.
pub const COMMAND_OLDER: &str = "local-history.older";
/// Compares with the text after the one that the file is compared with.
pub const COMMAND_NEWER: &str = "local-history.newer";
/// Gives the file the text that it is compared with, as an edit that is not saved.
pub const COMMAND_RESTORE: &str = "local-history.restore";

const IN_TREE: &str = "tree";

/// The Local History module. It depends on Editor and Projects.
#[derive(Default)]
pub struct LocalHistoryModule {
    folder: Option<PathBuf>,
}

impl LocalHistoryModule {
    /// Keeps the texts in `folder`. Without one nothing is kept.
    pub fn with_folder(folder: Option<PathBuf>) -> Self {
        Self { folder }
    }
}

impl Module for LocalHistoryModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Local History", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        works.add::<KeepVersions>().add::<ReadPresent>();
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let days = SettingDefinition::new(
            "local-history.days",
            30_u32,
            "How many days the texts are kept that files had before each save. Local \
             History shows them. 0 keeps none.",
        );
        let history = Rc::new(LocalHistory {
            workspace: cx.require_service::<ProjectWorkspace>()?,
            style: cx.require_service::<DefaultStyle>()?,
            days: cx.setting(days.user_only())?,
            folder: self.folder.clone(),
            host: cx.host(),
            own_host: cx.own_host(),
            keeper: RefCell::default(),
            open: RefCell::default(),
            shown: RefCell::default(),
        });
        cx.provide(history.clone())?;
        cx.observe_documents(history.clone());
        cx.document_factory(DocumentKind::literal(DOCUMENT_HISTORY), history.clone())?;
        contribute(cx, &history)
    }
}

fn contribute(
    cx: &mut ActivationContext<'_>,
    history: &Rc<LocalHistory>,
) -> Result<(), ActivationError> {
    let show = CommandId::literal(COMMAND_SHOW);
    let (shown, asked) = (history.clone(), history.clone());
    let command = CommandDefinition::new(show.clone(), "Local History", move |cx| {
        let file = shown
            .file(cx.shell, cx.args)
            .map_err(CommandError::failed)?;
        shown.read_again(&file);
        let kind = DocumentKind::literal(DOCUMENT_HISTORY);
        cx.shell.open_document(kind, file.to_string_lossy());
        Ok(())
    });
    let command = command
        .available_when(move |shell, _, args| asked.file(shell, args).map(drop))
        .in_context_when_available();
    cx.register_command(command)?;
    cx.command_keywords(
        &show,
        &["versions", "restore", "recover", "saved", "backup"],
    )?;
    cx.key_binding("ctrl-alt-l", show.clone(), None)?;
    let (item, title) = ("local-history", "Local History");
    cx.menu_item(
        MenuId::literal(MENU_FILE),
        item,
        title,
        show.clone(),
        None,
        104,
    )?;
    for (context, args, order) in [
        (MenuContext::Editor, None, 342),
        (MenuContext::Tab, None, 504),
        (
            MenuContext::TreeNode(ViewId::literal(VIEW_TREE)),
            Some(IN_TREE),
            391,
        ),
        (
            MenuContext::TreeNode(ViewId::literal(VIEW_FILES)),
            Some(IN_TREE),
            391,
        ),
    ] {
        let args = args.map(Value::from);
        cx.context_menu_item(context, item, title, show.clone(), args, order)?;
    }
    for (id, title, key, older) in [
        (COMMAND_OLDER, "Older Version", "alt-pagedown", true),
        (COMMAND_NEWER, "Newer Version", "alt-pageup", false),
    ] {
        let id = CommandId::literal(id);
        let (history, asked) = (history.clone(), history.clone());
        let command = CommandDefinition::new(id.clone(), title, move |cx| {
            let versions = history.front(cx.shell).map_err(CommandError::failed)?;
            versions.step(older).map_err(CommandError::failed)
        });
        let command = command
            .available_when(move |shell, _, _| asked.front(shell)?.neighbour(older).map(drop));
        cx.register_command(command.hide_when_unavailable())?;
        cx.key_binding(key, id, None)?;
    }
    let (history, asked) = (history.clone(), history.clone());
    let id = CommandId::literal(COMMAND_RESTORE);
    let command = CommandDefinition::new(id, "Restore This Version", move |cx| {
        let versions = history.front(cx.shell).map_err(CommandError::failed)?;
        versions.restore(cx.shell).map_err(CommandError::failed)
    });
    let command =
        command.available_when(move |shell, _, _| asked.front(shell)?.restorable(shell).map(drop));
    cx.register_command(command.hide_when_unavailable())
}

/// An open file and what it was saved as, as far as its history knows.
struct Open {
    session: DocumentSession,
    path: PathBuf,
    /// The count of [`DocumentSession::baseline`] that `text` belongs to.
    count: u64,
    text: Rope,
}

impl Open {
    fn new(session: DocumentSession, path: PathBuf) -> Self {
        Self {
            path,
            count: session.baseline(),
            text: session.saved_text(),
            session,
        }
    }

    /// The job that keeps what was saved since the last look, or read from disk.
    fn job(&mut self) -> Option<Job> {
        let count = self.session.baseline();
        if std::mem::replace(&mut self.count, count) == count {
            return None;
        }
        let after = self.session.saved_text();
        let before = std::mem::replace(&mut self.text, after.clone());
        (before != after).then(|| Job::Saved {
            file: self.path.as_path().into(),
            time: SystemTime::now(),
            before: before.into(),
            after: after.into(),
        })
    }
}

/// Keeps the texts of files, and shows them.
pub struct LocalHistory {
    workspace: Rc<ProjectWorkspace>,
    style: Rc<DefaultStyle>,
    days: Setting<u32>,
    folder: Option<PathBuf>,
    /// Where the files are.
    host: Host,
    /// Where their texts are kept.
    own_host: Host,
    /// Starts with the first job.
    keeper: RefCell<Option<Running<Job>>>,
    open: RefCell<BTreeMap<DocumentId, Open>>,
    shown: RefCell<Vec<Weak<Versions>>>,
}

impl LocalHistory {
    /// The file that a command is about.
    fn file(&self, shell: &Shell, args: Option<&Value>) -> Result<PathBuf, String> {
        if self.folder.is_none() {
            return Err("Nothing is kept without a folder for the state".into());
        }
        if args.and_then(Value::as_str) == Some(IN_TREE) {
            return match self.workspace.highlighted_place() {
                Some((file, false)) => Ok(file),
                _ => Err("Select a file".into()),
            };
        }
        if let Ok(versions) = self.front(shell) {
            return Ok(versions.file());
        }
        let file = (shell.active_document()).and_then(|document| document.backing_file());
        (file.map(Path::to_owned)).ok_or_else(|| "Open a file first".into())
    }

    /// The versions in front.
    fn front(&self, shell: &Shell) -> Result<Rc<Versions>, String> {
        let front = shell
            .front_document()
            .filter(|front| front.kind.as_str() == DOCUMENT_HISTORY);
        front
            .and_then(|front| self.of(Path::new(&front.resource)))
            .ok_or_else(|| "Show the local history of a file first".into())
    }

    fn of(&self, file: &Path) -> Option<Rc<Versions>> {
        let mut shown = self.shown.borrow_mut();
        shown.retain(|versions| versions.strong_count() > 0);
        (shown.iter().filter_map(Weak::upgrade)).find(|versions| versions.file() == file)
    }

    /// Hands a job to the keeper, which starts with the first one.
    fn send(&self, job: Job) {
        let Some(folder) = &self.folder else {
            return;
        };
        let mut keeper = self.keeper.borrow_mut();
        let keeper = keeper.get_or_insert_with(|| {
            let work = KeepVersions(folder.clone());
            let keeper = self.own_host.start(work, |told, cx| {
                if let Some(history) = cx.services.get::<Self>() {
                    history.hear(told, cx);
                }
            });
            // Its end is told if it cannot take a job.
            let _ = keeper.send(Job::Clean(self.days.get()));
            keeper
        });
        let _ = keeper.send(job);
    }

    fn hear(&self, told: Told<Reply, Result<(), String>>, cx: &mut CommandContext<'_>) {
        let reason = match told {
            Told::Event(Reply::Versions { file, kept }) => return self.show(&file, kept),
            Told::Event(Reply::Failed(reason)) => reason,
            Told::Ended(ended) => {
                self.keeper.take();
                let Err(reason) = ended else {
                    return;
                };
                reason
            }
        };
        (cx.shell.output()).append(keep::problem(&reason), Tone::Error);
    }

    /// Shows what was kept of `file` beside the text that it has now.
    fn show(&self, file: &Path, kept: Vec<Kept>) {
        let Some(shown) = self.of(file) else {
            return;
        };
        let versions = Rc::downgrade(&shown);
        let reading = (self.host).ask(ReadPresent(file.into()), move |present, cx| {
            if let Some(history) = cx.services.get::<Self>()
                && let Some(versions) = versions.upgrade()
            {
                let name = history.name(&versions.file());
                versions.set(name, kept, present, cx.shell);
            }
        });
        shown.wait_for(reading);
    }

    /// The path of `file` in its project, or all of it outside of one.
    fn name(&self, file: &Path) -> String {
        let projects = self.workspace.project_names();
        let inside = (projects.iter()).filter_map(|(root, _)| file.strip_prefix(root).ok());
        let shortest = inside.min_by_key(|path| path.as_os_str().len());
        shortest.unwrap_or(file).display().to_string()
    }

    /// Does `job`, which adds to what is kept of `file`, and shows that. If nothing is
    /// to be kept, what is there already goes instead.
    fn keep(&self, file: &Path, job: Job) {
        let is_wanted = self.days.get() > 0;
        self.send(if is_wanted { job } else { Job::Clean(0) });
        self.read_again(file);
    }

    /// Shows what was kept of `file` in the meantime, if its versions are open.
    fn read_again(&self, file: &Path) {
        if self.of(file).is_some() {
            self.send(Job::Read(file.into()));
        }
    }
}

impl DocumentObserver for LocalHistory {
    fn documents_changed(&self, shell: &Shell) {
        let mut open = self.open.borrow_mut();
        let sources = (shell.documents().iter()).filter(|it| it.kind.as_str() == DOCUMENT_SOURCE);
        for document in sources {
            let session = document.provider.session();
            let Some((session, path)) =
                session.and_then(|it| Some((it.clone(), it.backing_path()?)))
            else {
                continue;
            };
            let known = open.get(&document.id);
            if known.is_none_or(|known| known.path != path) {
                open.insert(document.id, Open::new(session, path));
            }
        }
        // A file that was saved to close its tab is not among the documents any more.
        for file in open.values_mut() {
            if let Some(job) = file.job() {
                self.keep(&file.path, job);
            }
        }
        open.retain(|id, _| shell.document(*id).is_some());
    }

    fn files_replaced(&self, files: &[(PathBuf, Arc<str>)], _: &mut CommandContext<'_>) {
        for (file, before) in files {
            let replaced = Job::Replaced {
                file: file.as_path().into(),
                time: SystemTime::now(),
                before: before.clone(),
            };
            self.keep(file, replaced);
        }
    }

    fn files_moved(&self, source: &Path, destination: &Path, cx: &mut CommandContext<'_>) {
        self.send(Job::Moved {
            from: source.into(),
            to: destination.into(),
        });
        let moved: Vec<_> = (cx.shell.documents().iter())
            .filter(|document| document.kind.as_str() == DOCUMENT_HISTORY)
            .filter_map(|document| {
                let file = Path::new(&document.resource);
                Some((
                    document.id,
                    self.of(file)?,
                    moved_path(file, source, destination)?,
                ))
            })
            .collect();
        for (id, versions, file) in moved {
            let resource = file.to_string_lossy().into_owned();
            // It keeps its old name while another tab has the new one.
            let change = cx.shell.reserve_resource(id, resource, title(&file), None);
            if let Ok(change) = change {
                cx.shell.finish_resource_change(change, true);
                self.send(Job::Read(file.as_path().into()));
                versions.move_to(file);
            }
        }
    }
}

impl DocumentFactory for LocalHistory {
    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let file = PathBuf::from(request.resource);
        let title = title(&file);
        self.send(Job::Read(file.as_path().into()));
        let versions = Rc::new(Versions::new(file, self.style.get()));
        self.shown.borrow_mut().push(Rc::downgrade(&versions));
        Ok(OpenedDocument {
            title,
            provider: versions,
        })
    }
}

/// The name of the tab that shows the history of `file`.
fn title(file: &Path) -> String {
    let name = file.file_name().unwrap_or(file.as_os_str());
    format!("History: {}", name.to_string_lossy())
}
