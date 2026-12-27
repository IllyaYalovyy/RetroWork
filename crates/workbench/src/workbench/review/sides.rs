//! The user's choice when a review shows the old text beside the working one.

use retrowork_platform::{ActivationContext, ActivationError, SettingDefinition, Settings};
use serde::{Deserialize, Serialize};

use super::*;

/// When a review shows the two texts side by side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SideBySide {
    /// Where the review is wide enough.
    #[default]
    Wide,
    /// Always.
    Always,
    /// Never. One column shows both.
    Never,
}

/// The key of the setting for [`SideBySide`].
const SETTING: &str = "review.side-by-side";

/// Registers the setting and provides the handle that reads it.
pub(crate) fn contribute(cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
    let setting = SettingDefinition::new(
        SETTING,
        SideBySide::default(),
        "When a review shows the old text beside the new one.",
    );
    let setting = cx.setting(setting.one_of([
        (SideBySide::Wide, "In a wide window"),
        (SideBySide::Always, "Always"),
        (SideBySide::Never, "Never"),
    ]))?;
    cx.provide(Rc::new(setting))
}

impl Workbench {
    /// How the user wants to see the texts, unless the width decides.
    pub(super) fn chosen_sides(&self) -> Option<Sides> {
        match self.side_by_side.as_ref()?.get() {
            SideBySide::Wide => None,
            SideBySide::Always => Some(Sides::Split),
            SideBySide::Never => Some(Sides::Unified),
        }
    }

    /// Shows the texts of all reviews in this way from now on.
    pub(super) fn choose_sides(&mut self, sides: Sides) {
        let choice = match sides {
            Sides::Split => SideBySide::Always,
            Sides::Unified => SideBySide::Never,
        };
        let Some(settings) = self.platform.services().get::<Settings>() else {
            return;
        };
        let shell = self.platform.shell_mut();
        if let Err(reason) = settings.set_user(SETTING, &choice, shell) {
            shell.report_failure(reason);
        }
    }
}
