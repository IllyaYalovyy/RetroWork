//! A module whose documents are text files, and what tests do with them.

use std::{path::Path, rc::Rc, time::Duration};

use retrowork_host::files::Files;
use retrowork_platform::{
    ActivationContext, ActivationError, CloseError, CommandContext, CommandError, DocumentFactory,
    DocumentId, DocumentKind, Module, ModuleManifest, OpenRequest, OpenedDocument, Platform, Shell,
    TextModel, Tone, ViewContent, ViewEvent, ViewProvider, ViewTarget,
    document_file::DocumentFile,
    document_session::{DocumentSession, SourceEvent},
};
use ropey::Rope;

pub const KIND: &str = "texts.text";

/// A document over one file, read as it opens. One whose path ends in `.pending`
/// never loads, like a read that has not finished.
struct Text(Option<DocumentSession>);

impl ViewProvider for Text {
    fn content(&self, _: &Shell) -> ViewContent {
        ViewContent::Text(TextModel::default())
    }

    fn session(&self) -> Option<DocumentSession> {
        self.0.clone()
    }

    fn can_close(&self) -> Result<(), CloseError> {
        self.0.as_ref().map_or(Ok(()), DocumentSession::can_close)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        assert_ne!(event, ViewEvent::TreeActivate("panic".into()));
        let (ViewEvent::Native(event), Some(session)) = (event, &self.0) else {
            return Ok(());
        };
        match event.get::<SourceEvent>() {
            Some(SourceEvent::Edited(text)) => session.edit(text.clone()),
            Some(SourceEvent::Recover(text)) => {
                let outcome = session.recover(text).map_err(CommandError::Failed)?;
                cx.shell
                    .output()
                    .append(format!("recovered: {outcome:?}"), Tone::Info);
            }
            _ => {}
        }
        Ok(())
    }
}

/// Opens the files of a place.
pub struct Texts(pub Files);

impl DocumentFactory for Texts {
    fn backing_file(&self, resource: &str) -> Option<std::path::PathBuf> {
        Some(resource.into())
    }

    fn open(
        &self,
        request: &OpenRequest<'_>,
        _: &mut CommandContext<'_>,
    ) -> Result<OpenedDocument, CommandError> {
        let session = if request.resource.ends_with(".pending") {
            None
        } else {
            let file = DocumentFile::open(&self.0, Path::new(request.resource), 1 << 20)
                .map_err(|error| CommandError::Failed(error.to_string()))?;
            Some(DocumentSession::new(file))
        };
        Ok(OpenedDocument {
            title: request.resource.into(),
            provider: Rc::new(Text(session)),
        })
    }
}

impl Module for Texts {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("texts", "Texts", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let factory = Rc::new(Self(Files::clone(&self.0)));
        cx.document_factory(DocumentKind::literal(KIND), factory)
    }
}

pub fn open(platform: &mut Platform, resource: &str) -> DocumentId {
    platform
        .shell_mut()
        .open_document(DocumentKind::literal(KIND), resource);
    platform.flush_requests().unwrap();
    platform.shell().active_document().unwrap().id
}

pub fn edit(platform: &mut Platform, document: DocumentId, text: &str) {
    platform
        .view_event(
            &ViewTarget::Document(document),
            SourceEvent::Edited(Rope::from(text)).into(),
        )
        .unwrap();
}

/// Waits until everything that is unsaved is on the disk.
pub fn flush(platform: &Platform) {
    platform
        .persistence()
        .unwrap()
        .flush(Duration::from_secs(20))
        .unwrap();
}

#[allow(dead_code)]
pub fn session(platform: &Platform, index: usize) -> DocumentSession {
    platform.shell().documents()[index]
        .provider
        .session()
        .unwrap()
}

pub fn output(platform: &Platform) -> Vec<String> {
    let lines = platform.shell().output().lines();
    lines.iter().map(|line| line.text.clone()).collect()
}
