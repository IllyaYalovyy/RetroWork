//! Programs that go on without RetroWork, such as those that open a window on the
//! desktop of its user.
//!
//! All others belong to a [`task`](crate::task) and end with it.

use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
};

use crossbeam_channel::{Receiver, bounded};
use rustix::fs::{Access, AtFlags, CWD, accessat};

use crate::place::Place;

/// Finds the first program with this name that the user may start in the folders of
/// `path`, which lists them like the variable `PATH`. A relative folder begins where
/// RetroWork was started.
pub fn find(place: &Place, name: &str, path: &OsStr) -> Option<PathBuf> {
    (std::env::split_paths(path).filter(|_| place.has_programs()))
        .filter_map(|folder| std::path::absolute(folder.join(name)).ok())
        .find(|file| {
            place.files().is_file(file)
                && accessat(CWD, file, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
        })
}

/// Starts a program in `folder` that nobody listens to and that nobody stops. The
/// channel gets how it ended.
pub fn launch(
    place: &Place,
    program: &Path,
    args: impl IntoIterator<Item = OsString>,
    folder: &Path,
) -> Result<Receiver<io::Result<ExitStatus>>, String> {
    let failed = |error: String| format!("Cannot start {}: {error}", program.display());
    let _starting = place.start_program().map_err(failed)?;
    let mut child = Command::new(program)
        .args(args)
        .current_dir(folder)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| failed(error.to_string()))?;
    let (ended, status) = bounded(1);
    thread::Builder::new()
        .name("program end".into())
        .spawn(move || {
            // Nobody asks any more when RetroWork is closing.
            let _ = ended.send(child.wait());
        })
        .map_err(|error| format!("Cannot watch {}: {error}", program.display()))?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _, time::Duration};

    use super::*;
    use crate::work::Works;

    fn program(folder: &Path, name: &str, mode: u32) -> PathBuf {
        let file = folder.join(name);
        fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        file
    }

    #[test]
    fn a_program_that_the_user_may_not_start_is_not_found() {
        let place = Place::this_computer(Works::default());
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = std::env::join_paths([first.path(), second.path()]).unwrap();
        assert_eq!(find(&place, "terminal", &path), None);
        // Others may start it, but not its owner. Root may start all that anybody may.
        let is_root = rustix::process::geteuid().is_root();
        program(
            first.path(),
            "terminal",
            if is_root { 0o600 } else { 0o601 },
        );
        fs::create_dir(second.path().join("folder")).unwrap();
        let usable = program(second.path(), "terminal", 0o700);
        assert_eq!(find(&place, "terminal", &path), Some(usable));
        assert_eq!(find(&place, "folder", &path), None);
    }

    #[test]
    fn a_launched_program_goes_on_when_its_place_closes() {
        let place = Place::this_computer(Works::default());
        let folder = tempfile::tempdir().unwrap();
        let script = "until [ -e go ]; do sleep 0.01; done; echo \"$1\" > done; exit 3";
        let args = ["-c", script, "sh", "a word"].map(OsString::from);
        let ended = launch(&place, Path::new("/bin/sh"), args, folder.path()).unwrap();
        assert!(place.kill_programs(), "it does not count as starting");
        assert!(place.close(Duration::from_secs(5)));
        assert!(ended.try_recv().is_err());
        fs::write(folder.path().join("go"), "").unwrap();
        let status = ended.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(status.unwrap().code(), Some(3));
        let text = fs::read_to_string(folder.path().join("done")).unwrap();
        assert_eq!(text, "a word\n");
        let refused = launch(&place, Path::new("/bin/true"), [], folder.path());
        assert_eq!(
            refused.unwrap_err(),
            "Cannot start /bin/true: RetroWork is closing"
        );
    }
}
