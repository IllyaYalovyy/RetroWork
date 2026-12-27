//! What the application writes down about itself: a log, and a report when a part of
//! it fails. Both stay in the folder with its state.

use std::{
    backtrace::Backtrace,
    env, fs,
    io::{self, Write},
    mem,
    panic::{self, PanicHookInfo},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
};

use tracing_subscriber::{
    filter::{LevelFilter, Targets},
    fmt::{self, time::ChronoLocal},
    prelude::*,
};

use crate::BUILD_INFO;

/// The name of the log.
pub const LOG: &str = "retrowork.log";
/// What the log said before it was full.
const FULL_LOG: &str = "retrowork.old.log";
/// The report about a failure that the user does not know of yet.
const REPORT: &str = "failure.txt";
/// The last report that the user was told of.
const KNOWN_REPORT: &str = "last-failure.txt";
/// The most bytes of the log and of a report.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Names the lowest level that the log has, and maybe that of some parts, as in
/// `debug,wgpu_core=error`.
const LEVELS: &str = "RETROWORK_LOG";

/// Starts to write a log into `folder`, and a report if any thread fails from now
/// on. Returns the report about an earlier failure that the user does not know of.
pub fn start(folder: &Path) -> io::Result<Option<PathBuf>> {
    fs::create_dir_all(folder)?;
    let log = LogFile::open(folder.join(LOG), MAX_BYTES)?;
    let levels = env::var(LEVELS).ok().and_then(|levels| levels.parse().ok());
    let levels = levels.unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));
    let lines = (fmt::layer().with_ansi(false))
        .with_timer(ChronoLocal::new("%F %T%.3f".into()))
        .with_writer(Mutex::new(log));
    // The first log of a process stays the only one.
    let _ = (tracing_subscriber::registry().with(lines.with_filter(levels))).try_init();
    tracing::info!("{}", BUILD_INFO.replace('\n', ", "));

    let [report, known] = [REPORT, KNOWN_REPORT].map(|name| folder.join(name));
    let earlier = fs::rename(&report, &known).is_ok().then_some(known);
    let before = panic::take_hook();
    panic::set_hook(Box::new(move |failure| {
        before(failure);
        tracing::error!("{failure}");
        // There is nobody left to tell if this fails as well.
        let _ = describe(failure, &report);
    }));
    Ok(earlier)
}

/// Adds to `report` what failed and where.
fn describe(failure: &PanicHookInfo<'_>, report: &Path) -> io::Result<()> {
    let mut file = fs::File::options().create(true).append(true).open(report)?;
    if file.metadata()?.len() > MAX_BYTES {
        return Ok(());
    }
    let thread = thread::current();
    let thread = thread.name().unwrap_or("without a name");
    let calls = Backtrace::force_capture();
    writeln!(
        file,
        "{BUILD_INFO}\nThread: {thread}\n\n{failure}\n\n{calls}\n"
    )
}

/// A file for lines. Once it is full, it is put aside and a new one begins.
struct LogFile {
    path: PathBuf,
    file: fs::File,
    size: u64,
    limit: u64,
}

impl LogFile {
    fn open(path: PathBuf, limit: u64) -> io::Result<Self> {
        let file = fs::File::options().create(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            path,
            file,
            size,
            limit,
        })
    }
}

impl Write for LogFile {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        if self.size > 0 && self.size + line.len() as u64 > self.limit {
            fs::rename(&self.path, self.path.with_file_name(FULL_LOG))?;
            *self = Self::open(mem::take(&mut self.path), self.limit)?;
        }
        let written = self.file.write(line)?;
        self.size += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_log_starts_anew_and_the_one_before_stays() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(LOG);
        let read = |name: &str| fs::read_to_string(folder.path().join(name)).unwrap_or_default();
        LogFile::open(path.clone(), 12)
            .unwrap()
            .write_all(b"one\n")
            .unwrap();
        let mut log = LogFile::open(path, 12).unwrap();
        log.write_all(b"two\n").unwrap();
        assert_eq!(
            (read(FULL_LOG), read(LOG)),
            ("".into(), "one\ntwo\n".into())
        );
        log.write_all(b"three\n").unwrap();
        assert_eq!(read(FULL_LOG), "one\ntwo\n");
        log.write_all(b"longer than all\n").unwrap();
        log.write_all(b"four\n").unwrap();
        assert_eq!(read(FULL_LOG), "longer than all\n");
        assert_eq!(read(LOG), "four\n");
    }
}
