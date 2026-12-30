//! A module that panics on request, to see that the rest of the application works on.

use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, MenuId, Module, ModuleManifest, Shell, TextLine,
    TextModel, Tone, ViewContent, ViewId, ViewLocation, ViewProvider, core::MENU_TOOLS,
};
use std::{cell::Cell, rc::Rc};

const VIEW: &str = "sample.panic";

/// Offers a command that panics and a view that panics once another command has said so.
/// The first panic turns the module off, so the other one can be seen after a restart.
pub struct PanicSample;

impl Module for PanicSample {
    fn manifest(&self) -> ModuleManifest {
        let version = semver::Version::new(0, 1, 0);
        ModuleManifest::bundled("sample.panic", "Panic Sample", version)
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let view = Rc::new(PanicView::default());
        let (shown, bottom) = (ViewId::literal(VIEW), ViewLocation::Bottom);
        let provider = Rc::clone(&view);
        cx.view(shown.clone(), "Panic Sample", bottom, 70, provider)?;
        cx.view_on_demand(&shown)?;

        let command = CommandId::literal("sample.panic.command");
        cx.command(command.clone(), "Panic in a Command", |_| {
            panic!("the sample command was asked to panic")
        })?;
        let menu = || MenuId::literal(MENU_TOOLS);
        let title = "Panic in a Command";
        cx.menu_item(menu(), "panic-in-command", title, command, None, 900)?;

        let command = CommandId::literal("sample.panic.view");
        cx.command(command.clone(), "Panic in a View", move |cx| {
            view.panics.set(true);
            cx.shell.show_view(shown.clone());
            Ok(())
        })?;
        let title = "Panic in a View";
        cx.menu_item(menu(), "panic-in-view", title, command, None, 901)
    }
}

/// Shows a line of text until it is told to panic.
#[derive(Default)]
struct PanicView {
    panics: Cell<bool>,
}

impl ViewProvider for PanicView {
    fn content(&self, _: &Shell) -> ViewContent {
        assert!(!self.panics.get(), "the sample view was asked to panic");
        let mut text = TextModel::default();
        text.lines
            .extend([TextLine::new("This view works.", Tone::Normal)]);
        ViewContent::Text(text)
    }
}
