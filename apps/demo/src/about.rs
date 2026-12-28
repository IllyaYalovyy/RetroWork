//! What the application says about itself: its version and build, for the command
//! line and the workbench, and its log.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use retrowork_host::{
    errands::Errands,
    place::Place,
    work::{Lost, Question, Works},
};
use retrowork_platform::{
    ActivationContext, ActivationError, CommandContext, CommandId, FocusTarget, MenuId, Module,
    ModuleManifest, Shell, TextLine, TextLog, TextModel, Tone, ViewContent, ViewId, ViewLocation,
    ViewProvider, core::MENU_HELP,
};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::own_log::LOG;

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
/// The view with the log that the application keeps about itself, and the command
/// that shows its newest lines (Help > Show Log).
const OWN_LOG: &str = "retrowork.log";

/// Adds the application's build information to the Help menu, and its log if it has
/// a folder for that.
pub(crate) struct AboutModule(pub(crate) Option<PathBuf>);

impl Module for AboutModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(ID, "About RetroWork", Version::new(0, 1, 0))
    }

    fn works(&self, works: &mut Works) {
        (works.add::<ReadOwnLog>()).share(Errands::of_this_program());
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.view(
            ViewId::literal(ID),
            "About RetroWork",
            ViewLocation::Dialog,
            0,
            Rc::new(AboutView(TextModel {
                lines: [TextLine::new(BUILD_INFO, Tone::Normal)]
                    .into_iter()
                    .collect(),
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
        )?;
        let Some(folder) = &self.0 else {
            return Ok(());
        };
        let log = Rc::new(OwnLog {
            folder: folder.clone(),
            lines: RefCell::default(),
        });
        let view = ViewId::literal(OWN_LOG);
        cx.view(
            view.clone(),
            "RetroWork Log",
            ViewLocation::Bottom,
            80,
            log.clone(),
        )?;
        cx.view_on_demand(&view)?;
        let command = CommandId::literal(OWN_LOG);
        cx.command(command.clone(), "Show Log", move |cx| {
            log.show(cx);
            Ok(())
        })?;
        cx.command_keywords(&command, &["error", "crash", "slow"])?;
        cx.menu_item(
            MenuId::literal(MENU_HELP),
            "log",
            "Show Log",
            command,
            None,
            1,
        )
    }
}

/// Reads the log that the application keeps about itself.
#[derive(Serialize, Deserialize)]
struct ReadOwnLog(PathBuf);

impl Question for ReadOwnLog {
    const NAME: &'static str = "read the log of the application";
    type Answer = Result<String, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let text = (place.files().read(&self.0)).map_err(|error| error.to_string())?;
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// The application's log of itself, as it was when the user asked for it. The
/// editor is no place for it: it reads an open file again after each change, and
/// writes a line about that into the log.
struct OwnLog {
    folder: PathBuf,
    lines: RefCell<TextLog>,
}

impl OwnLog {
    fn show(self: &Rc<Self>, cx: &mut CommandContext<'_>) {
        let log = Rc::clone(self);
        let question = ReadOwnLog(self.folder.join(LOG));
        let show = move |text: Result<String, String>, cx: &mut CommandContext<'_>| match text {
            Ok(text) => {
                log.lines.replace(text.lines().map(colored).collect());
                let view = ViewId::literal(OWN_LOG);
                cx.shell.show_view(view.clone());
                cx.shell.request_focus(FocusTarget::ViewText(view));
            }
            Err(reason) => (cx.shell).report_failure(format!("Cannot read the log: {reason}")),
        };
        cx.services.own_host().ask(question, show).detach();
    }
}

/// A line of the log in the colour of its level, which stands after the time.
fn colored(line: &str) -> TextLine {
    let tone = match line.split_whitespace().nth(2) {
        Some("ERROR") => Tone::Error,
        Some("WARN") => Tone::Warning,
        _ => Tone::Normal,
    };
    TextLine::new(line, tone)
}

impl ViewProvider for OwnLog {
    fn content(&self, _: &Shell) -> ViewContent {
        let path = self.folder.join(LOG).display().to_string();
        ViewContent::Text(TextModel {
            lines: self.lines.borrow().clone(),
            header: Some(TextLine::new(path, Tone::Normal)),
            empty_hint: "Help > Show Log reads the log".into(),
            folder: Some(self.folder.clone()),
            ..TextModel::default()
        })
    }
}

/// Read-only build details rendered by the standard dialog view.
struct AboutView(TextModel);

impl ViewProvider for AboutView {
    fn content(&self, _shell: &Shell) -> ViewContent {
        ViewContent::Text(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use retrowork_platform::Platform;

    use super::*;

    #[test]
    fn the_log_is_shown_with_a_colour_for_each_level() {
        let folder = tempfile::tempdir().unwrap();
        let lines = "2026-01-02 03:04:05.678  WARN slow: Save took 200 ms\n\
                     2026-01-02 03:04:06.789 ERROR output: Cannot save\n\
                     the disk is full\n";
        fs::write(folder.path().join(LOG), lines).unwrap();
        let about = AboutModule(Some(folder.path().into()));
        let mut platform = Platform::builder().module(about).build();
        (platform.execute(&CommandId::literal(OWN_LOG), None)).unwrap();
        platform.settle(Duration::from_secs(20));
        let log = platform.view_content(&ViewId::literal(OWN_LOG));
        let Some(ViewContent::Text(log)) = log else {
            panic!("{log:?}");
        };
        let tones: Vec<_> = log.lines.iter().map(|line| line.tone).collect();
        assert_eq!(tones, [Tone::Warning, Tone::Error, Tone::Normal]);
    }
}
