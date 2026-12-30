//! Reads the files of logs.

use std::{
    io::{self, Read as _},
    path::{Path, PathBuf},
};

use retrowork_host::{
    files::{Files, Open},
    place::Place,
    work::{Lost, Question},
};
use retrowork_platform::document_file::{self, FileIdentity};
use serde::{Deserialize, Serialize};

use crate::record::{LogRecord, parse_log};

/// Largest log file opened, in bytes. Files are read into memory whole.
pub const MAX_LOG_BYTES: u64 = 64 * 1024 * 1024;

/// Reads a log and finds its records.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadLog(pub(crate) PathBuf);

/// What was read of a log.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Log {
    /// The path of the file without links.
    pub(crate) path: PathBuf,
    pub(crate) file: FileIdentity,
    pub(crate) records: Vec<LogRecord>,
}

impl Question for ReadLog {
    const NAME: &'static str = "read a log";
    type Answer = Result<Log, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        read_log(place.files(), &self.0).map_err(|error| match error.kind() {
            io::ErrorKind::FileTooLarge => {
                format!("file is larger than the limit of {MAX_LOG_BYTES} bytes")
            }
            _ => error.to_string(),
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Reads the file that `path` leads to now.
fn read_log(files: &Files, path: &Path) -> io::Result<Log> {
    let path = document_file::identity(files, path);
    let file = files.open_with(&path, Open::read().without_following())?;
    let identity = file.metadata()?.identity;
    let mut bytes = Vec::new();
    file.take(MAX_LOG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LOG_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    // Logs are not always valid UTF-8; show what can be shown.
    let records = parse_log(&String::from_utf8_lossy(&bytes));
    Ok(Log {
        path,
        file: identity,
        records,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_host::work::Works;

    use super::*;

    #[test]
    fn a_log_that_is_too_large_is_not_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("large.log");
        fs::File::create(&path)
            .and_then(|file| file.set_len(MAX_LOG_BYTES + 1))
            .unwrap();
        let place = Place::this_computer(Works::default());
        let refused = ReadLog(path).answer(&place).unwrap_err();
        assert_eq!(refused, "file is larger than the limit of 67108864 bytes");
    }
}
