//! Tells what a folder has, for a list in which the user chooses a path.

use std::path::PathBuf;

use retrowork_host::{
    files::Kind,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

/// Tells what a folder has.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ListFolder(pub PathBuf);

/// A name in a folder. One that is no text cannot be chosen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Listed {
    pub name: String,
    pub is_folder: bool,
}

impl Question for ListFolder {
    const NAME: &'static str = "list a folder to choose from";
    type Answer = Result<Vec<Listed>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let entries = files.read_dir(&self.0).map_err(|error| error.to_string())?;
        let mut listed: Vec<_> = (entries.flatten())
            .filter_map(|entry| {
                let name = entry.name.into_string().ok()?;
                let is_folder = match entry.kind {
                    Kind::Folder => true,
                    Kind::Link => files.is_dir(&self.0.join(&name)),
                    _ => false,
                };
                Some(Listed { name, is_folder })
            })
            .collect();
        listed.sort_by_cached_key(|listed| (!listed.is_folder, listed.name.to_lowercase()));
        Ok(listed)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}
