//! Application build information shared by the command line and workbench.

use std::rc::Rc;

use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, MenuId, Module, ModuleManifest, Shell, TextLine,
    TextModel, Tone, ViewContent, ViewId, ViewLocation, ViewProvider, core::MENU_HELP,
};
use semver::Version;

/// The application version and the build configuration embedded by Cargo.
pub const BUILD_INFO: &str = concat!(
    "RetroWork ",
    env!("CARGO_PKG_VERSION"),
    "\nBuild profile: ",
    env!("RETROWORK_PROFILE"),
    "\nTarget: ",
    env!("RETROWORK_TARGET"),
    "\nCompiler: ",
    env!("RETROWORK_COMPILER"),
);

const ID: &str = "retrowork.about";

/// Adds the application's build information to the Help menu.
pub(crate) struct AboutModule;

impl Module for AboutModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            ID,
            "About RetroWork",
            Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver"),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.view(
            ViewId::literal(ID),
            "About RetroWork",
            ViewLocation::Dialog,
            0,
            Rc::new(AboutView(TextModel {
                lines: Rc::new(
                    BUILD_INFO
                        .lines()
                        .map(|text| TextLine {
                            text: text.to_owned(),
                            tone: Tone::Normal,
                        })
                        .collect(),
                ),
                ..TextModel::default()
            })),
        )?;
        let command = CommandId::literal(ID);
        cx.command(command.clone(), "About RetroWork", |cx| {
            cx.shell.show_view(ViewId::literal(ID));
            Ok(())
        })?;
        cx.menu_item(
            MenuId::literal(MENU_HELP),
            "about",
            "About RetroWork",
            command,
            None,
            900,
        )
    }
}

/// Read-only build details rendered by the standard dialog view.
struct AboutView(TextModel);

impl ViewProvider for AboutView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        ViewContent::Text(self.0.clone())
    }
}
