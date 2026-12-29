//! What a window knows of the computer that has the projects.

use std::env;

use retrowork_host::{
    RawPath,
    place::Place,
    programs,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

/// The program that moves files to the trash of the desktop.
pub const TRASH_TOOL: &str = "gio";

/// Folders on the computer that has the projects. They are known a moment after the window
/// has opened.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Computer {
    /// What the user calls it. None for the computer that they sit at.
    pub name: Option<String>,
    /// The home folder of the user there.
    pub home: Option<RawPath>,
    /// The folder where RetroWork was started, or in which a container begins.
    pub folder: Option<RawPath>,
    /// Whether nothing there keeps deleted files for the user.
    pub lacks_trash: bool,
}

/// Asks for these folders.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct DescribeComputer;

impl Question for DescribeComputer {
    const NAME: &'static str = "describe the computer";
    type Answer = Computer;

    fn answer(self, place: &Place) -> Computer {
        let path = env::var_os("PATH").unwrap_or_default();
        Computer {
            name: None,
            home: env::home_dir().map(RawPath::from),
            folder: env::current_dir().ok().map(RawPath::from),
            lacks_trash: programs::find(place, TRASH_TOOL, &path).is_none(),
        }
    }

    fn lost(_: Lost) -> Computer {
        Computer::default()
    }
}
