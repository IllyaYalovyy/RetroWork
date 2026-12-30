//! Finds the programs that a debugger can attach to.

use crate::Path;
use retrowork_host::{
    files::Files,
    place::Place,
    work::{Lost, Question},
};
use serde::{Deserialize, Serialize};

/// The start time distinguishes processes that reuse the same numeric PID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    pub(crate) start: u64,
    pub(crate) name: String,
}

impl Process {
    /// The process with this id, if it belongs to the user.
    fn read(files: &Files, pid: u32, user: u32) -> Option<Self> {
        let read = |name: &str| {
            let text = files.read(&Path::new("/proc").join(pid.to_string()).join(name));
            Some(String::from_utf8_lossy(&text.ok()?).into_owned())
        };
        let status = read("status")?;
        let owner = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
        if owner.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()? != user {
            return None;
        }
        Self::parse(pid, &read("stat")?)
    }

    fn parse(pid: u32, stat: &str) -> Option<Self> {
        let (_, fields) = stat.split_once(" (")?;
        let (name, fields) = fields.rsplit_once(") ")?;
        let mut fields = fields.split_ascii_whitespace();
        if matches!(fields.next()?, "Z" | "X") {
            return None;
        }
        // The state is field 3. The start time in clock ticks is field 22.
        Some(Self {
            pid,
            start: fields.nth(18)?.parse().ok()?,
            name: name.replace(char::is_control, " "),
        })
    }
}

/// Lists the processes that the user can debug, by their names.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ListProcesses;

impl Question for ListProcesses {
    const NAME: &'static str = "list processes";
    type Answer = Result<Vec<Process>, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let files = place.files();
        let entries = (files.read_dir(Path::new("/proc")))
            .map_err(|error| format!("cannot list processes in /proc: {error}"))?;
        let own = std::process::id();
        let mut all: Vec<_> = entries
            .flatten()
            .filter_map(|entry| entry.name.to_str()?.parse().ok())
            .filter(|&pid| pid != own)
            .filter_map(|pid| Process::read(files, pid, files.user()))
            .collect();
        all.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(a.pid.cmp(&b.pid)));
        Ok(all)
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Finds out whether a process that was listed is still there. Another one can have its
/// id by now.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindProcess(pub(crate) Process);

impl Question for FindProcess {
    const NAME: &'static str = "find a process";
    type Answer = Result<(), String>;

    fn answer(self, place: &Place) -> Self::Answer {
        let Self(listed) = self;
        let found = Process::read(place.files(), listed.pid, place.files().user());
        (found.filter(|found| found.start == listed.start).map(drop)).ok_or_else(|| {
            "the selected process exited or changed ownership; reopen Attach to Process".into()
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

#[cfg(test)]
mod tests {
    use retrowork_host::work::Works;

    use super::*;

    #[test]
    fn parses_names_with_parentheses_and_skips_zombies() {
        let stat = format!("123 (a weird ) name) S {}42", "0 ".repeat(18));
        let process = Process::parse(123, &stat).unwrap();
        assert_eq!(
            (process.name.as_str(), process.start),
            ("a weird ) name", 42)
        );
        assert!(Process::parse(123, &stat.replace(") S ", ") Z ")).is_none());
        assert!(Process::parse(123, "123 (bad) S").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn procfs_uses_effective_ownership_and_excludes_the_ide() {
        let place = Place::this_computer(Works::default());
        let (files, pid) = (place.files(), std::process::id());
        let mut own = Process::read(files, pid, files.user()).unwrap();
        assert_eq!(
            Process::read(files, pid, files.user().wrapping_add(1)),
            None
        );
        let listed = ListProcesses.answer(&place).unwrap();
        assert!(!listed.is_empty() && !listed.contains(&own));

        assert_eq!(FindProcess(own.clone()).answer(&place), Ok(()));
        own.start += 1;
        let reused = FindProcess(own.clone()).answer(&place);
        assert!(reused.unwrap_err().contains("exited"));
        own.pid = u32::MAX;
        assert!(FindProcess(own).answer(&place).is_err());
    }
}
