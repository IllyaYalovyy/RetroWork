//! What a window knows of the computer that has the projects.

use std::env;

use retrowork_host::{
    RawPath,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

/// Folders on the computer that has the projects. They are known a moment after the window
/// has opened.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Computer {
    /// The home folder of the user there.
    pub home: Option<RawPath>,
    /// The folder where RetroWork was started, or in which a container begins.
    pub folder: Option<RawPath>,
}

/// Asks for these folders.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct DescribeComputer;

impl Question for DescribeComputer {
    const NAME: &'static str = "describe the computer";
    type Answer = Computer;

    fn answer(self, _: &Place) -> Computer {
        Computer {
            home: env::home_dir().map(RawPath::from),
            folder: env::current_dir().ok().map(RawPath::from),
        }
    }

    fn lost(_: Lost) -> Computer {
        Computer::default()
    }
}
