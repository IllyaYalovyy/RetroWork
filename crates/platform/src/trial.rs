//! Running tools as if some files had other contents.
//!
//! The tools of a trial, and all programs that they start, see a folder at its
//! real place with some files changed. What they write there goes elsewhere. The
//! files of the user, what was built from them, and all other programs stay as
//! they are.
//!
//! A trial can run code that nobody has read yet. Outside of the folder it can
//! write only to a folder for temporary files, which `TMPDIR` names. It cannot
//! reach other programs: it has a network of its own, it does not see their
//! processes, and the sockets that they have when it starts are covered. What it
//! leaves running ends with it.
//!
//! On Linux this needs no privileges: the tool gets namespaces of its own in
//! which an overlay covers the folder. Some systems do not allow that. Then
//! nothing runs.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{
        ffi::OsStrExt as _,
        fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _},
    },
    path::{Component, Path, PathBuf},
    time::Duration,
};

use retrowork_host::task::ProcessSpec;

/// Covers `$1` with `$2`, for which the overlay needs `$3`, puts the folder `$4`
/// for temporary files at `$5`, and covers the sockets in the table `$9`. One of
/// them can be gone by now, so what counts is that none is left. All but the two
/// folders becomes read-only. Older systems do that only for a part of the disk
/// and say nothing, so what is still open is counted.
///
/// Then it goes to `$8` and becomes the user `$6` in the group `$7` again before
/// the tool starts, which needs `/proc`. The tool leaves the processors to other
/// programs that need them. It has no terminal, and the variables that lead to a
/// screen or another covered socket are gone, so that tests can see that. The
/// shell waits for it: as the first process it takes all others with it.
const START: &str = r#"
refuse() {
    echo "Other programs and their files cannot be protected on this system" >&2
    exit 125
}
mount -t overlay overlay -o "lowerdir=$1,upperdir=$2,workdir=$3,userxattr" "$1" &&
mount --bind "$4" "$5" || exit 125
mount --all --fstab "$9" 2> /dev/null
while IFS= read -r line; do
    [ ! -S "${line#??}" ] || refuse
done < "$9"
mount -o remount,bind,ro=recursive / || exit 125
for folder in "$1" "$5" /proc; do
    mount -o remount,bind,rw=recursive "$folder" || exit 125
done
open=0
while read -r _ _ _ _ folder options _; do
    case "$folder,$options," in
        /proc,* | /proc/*) ;;
        *,rw,*) open=$((open + 1)) ;;
    esac
done < /proc/self/mountinfo
[ "$open" = 2 ] || refuse
ip link set lo up 2> /dev/null
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS SSH_AUTH_SOCK XDG_RUNTIME_DIR
export TMPDIR="$5"
user=$6 group=$7
cd "$8" && shift 9 &&
setsid nice unshare --user "--map-user=$user" "--map-group=$group" -- "$@"
exit
"#;
/// What [`START`] needs around it: its own files, processes and network.
const NAMESPACES: [&str; 9] = [
    "--user",
    "--map-root-user",
    "--mount",
    "--net",
    "--ipc",
    "--pid",
    "--fork",
    "--kill-child",
    "--mount-proc",
];

/// Where programs expect temporary files.
const TEMPORARY: &str = "/tmp";

/// What the names of the folders of trials begin with.
const PREFIX: &str = "retrowork-trial-";
/// How long the folder of a trial can be in use.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
/// The largest file that [`Trial::keep`] copies, in bytes.
const MAX_KEPT: u64 = 4 << 20;

/// A folder in which some files have other contents for the tools of a trial.
/// What they wrote is deleted with it.
pub struct Trial {
    root: PathBuf,
    /// Has `changed`, which covers the root, `work` for the overlay,
    /// `temporary` for the tools, and the table `sockets`.
    folder: tempfile::TempDir,
}

impl Trial {
    /// Prepares trials in the folder `root`. What the tools write there takes
    /// up space in the folder `space`, which is created if it is missing. Its
    /// file system has to be one that can carry an overlay.
    pub fn new(root: &Path, space: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        fs::create_dir_all(space)?;
        let space = &space.canonicalize()?;
        sweep(space);
        let folder = tempfile::Builder::new().prefix(PREFIX).tempdir_in(space)?;
        // The options of a mount give these characters a meaning.
        let is_plain =
            |path: &Path| (path.to_str()).is_some_and(|path| !path.contains([',', ':', '\\', '"']));
        if !is_plain(&root) || !is_plain(folder.path()) {
            return Err(io::Error::other(format!(
                "{} has a character in its path that a trial cannot have",
                root.display()
            )));
        }
        for part in ["changed", "work", "temporary"] {
            fs::create_dir(folder.path().join(part))?;
        }
        Ok(Self { root, folder })
    }

    /// Gives the file at `path`, which begins at the root if it is not absolute,
    /// this text for the tools that start from now on. A build tool sees that it
    /// is new, unless the file has the text already. To take a change back, set
    /// the text from before. Fails for a file that is not below the root.
    pub fn set(&self, path: &Path, text: &str) -> io::Result<()> {
        let path = self.below(path)?;
        if self.is_replaced(&path) {
            let path = path.display();
            return Err(io::Error::other(format!("{path} was replaced meanwhile")));
        }
        let changed = self.changed().join(&path);
        let file = self.root.join(&path);
        let now = fs::read(&changed).or_else(|_| fs::read(&file));
        if now.is_ok_and(|now| now == text.as_bytes()) {
            return Ok(());
        }
        if let Some(folder) = changed.parent() {
            fs::create_dir_all(folder)?;
        }
        if file.exists() && !changed.exists() {
            // It can be a program.
            fs::copy(file, &changed)?;
        }
        fs::write(changed, text)
    }

    /// Whether the tools put something else in the place of the file at `path`,
    /// or of a folder around it. A link would lead out of the trial.
    fn is_replaced(&self, path: &Path) -> bool {
        path.ancestors().enumerate().any(|(above, part)| {
            let part = self.changed().join(part).symlink_metadata();
            part.is_ok_and(|part| {
                if above == 0 {
                    !part.is_file()
                } else {
                    !part.is_dir()
                }
            })
        })
    }

    /// The path of a file from the root, without links on the way. The file and
    /// folders around it can be missing yet.
    fn below(&self, path: &Path) -> io::Result<PathBuf> {
        let file = self.root.join(path);
        let real = file.ancestors().find_map(|there| {
            let rest = file.strip_prefix(there).ok()?;
            Some(there.canonicalize().ok()?.join(rest))
        });
        let below = real
            .as_deref()
            .and_then(|real| real.strip_prefix(&self.root).ok());
        let is_plain =
            |path: &&Path| (path.components()).all(|part| matches!(part, Component::Normal(_)));
        below.filter(is_plain).map(Path::to_owned).ok_or_else(|| {
            io::Error::other(format!(
                "{} is outside of {}",
                path.display(),
                self.root.display()
            ))
        })
    }

    /// Keeps the files at `paths` below the root as they are now, so that the
    /// tools do not see what the user saves there later. A build tool sees that
    /// they are new. It builds them in the trial then, and does not take what the
    /// user has built meanwhile. Links, and files that are too large for a
    /// source, are left out.
    pub fn keep(&self, paths: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
        for path in paths {
            let file = self.root.join(&path);
            let is_kept = |data: fs::Metadata| data.is_file() && data.len() <= MAX_KEPT;
            if !file.symlink_metadata().is_ok_and(is_kept) {
                continue;
            }
            let kept = self.changed().join(path);
            if let Some(folder) = kept.parent() {
                fs::create_dir_all(folder)?;
            }
            fs::copy(file, kept)?;
        }
        Ok(())
    }

    /// The files that the tools see instead of those in the root.
    fn changed(&self) -> PathBuf {
        self.folder.path().join("changed")
    }

    /// The same tool, run in this trial. It must not outlive it.
    pub fn run(&self, spec: ProcessSpec) -> io::Result<ProcessSpec> {
        let own = self.folder.path();
        let owner = fs::metadata(own)?;
        let sockets = own.join("sockets");
        fs::write(&sockets, self.table(&fs::read("/proc/net/unix")?))?;
        // Some programs know no other place, and the name of a socket has to be
        // short. The place has to stay as it is if the project is there.
        let hides = |place: &PathBuf| self.root.starts_with(place) || own.starts_with(place);
        let usual = Path::new(TEMPORARY).canonicalize().ok();
        let place = (usual.filter(|place| !hides(place))).unwrap_or_else(|| own.join("temporary"));
        let mut args = NAMESPACES.map(String::from).to_vec();
        args.extend(["--", "sh", "-c", START, "trial"].map(String::from));
        args.extend([
            self.root.display().to_string(),
            self.changed().display().to_string(),
            own.join("work").display().to_string(),
            own.join("temporary").display().to_string(),
            place.display().to_string(),
            owner.uid().to_string(),
            owner.gid().to_string(),
            spec.cwd.display().to_string(),
            sockets.display().to_string(),
            spec.program,
        ]);
        let added = args.len();
        args.extend(spec.args);
        Ok(ProcessSpec {
            program: "unshare".into(),
            args,
            path_assignment: spec.path_assignment.map(|index| index + added),
            ..spec
        })
    }

    /// The table of mounts that covers the sockets of `known`, as the system
    /// lists them, with something that nobody listens to. Each of them has a
    /// comment with its path as it is. The overlay covers those in the root.
    fn table(&self, known: &[u8]) -> Vec<u8> {
        let mut folders: BTreeMap<PathBuf, BTreeSet<OsString>> = BTreeMap::new();
        for line in known.split(|byte| *byte == b'\n') {
            // Names of sockets that are no files begin with `@`.
            let start = line.iter().position(|byte| b"/@".contains(byte));
            let path = start.map(|start| Path::new(OsStr::from_bytes(&line[start..])));
            if let Some(path) = path.filter(|path| path.is_absolute())
                && let (Some(folder), Some(name)) = (path.parent(), path.file_name())
                && let Ok(folder) = folder.canonicalize()
                && !folder.starts_with(&self.root)
                && !folder.starts_with(self.folder.path())
            {
                folders.entry(folder).or_default().insert(name.into());
            }
        }
        let mut table = Vec::new();
        for (folder, mut names) in folders {
            // A program can give a socket another name once it is ready.
            let others = fs::read_dir(&folder).into_iter().flatten().flatten();
            names.extend(others.map(|entry| entry.file_name()));
            let sockets = names.iter().map(|name| folder.join(name)).filter(|path| {
                (path.symlink_metadata()).is_ok_and(|data| data.file_type().is_socket())
            });
            for socket in sockets {
                let socket = socket.as_os_str().as_bytes();
                table.extend([b"# ", socket, b"\n/dev/null "].concat());
                for byte in socket {
                    if b" \t\n\\".contains(byte) {
                        table.extend(format!("\\{byte:03o}").bytes());
                    } else {
                        table.push(*byte);
                    }
                }
                table.extend(b" none bind 0 0\n");
            }
        }
        table
    }
}

impl Drop for Trial {
    fn drop(&mut self) {
        unlock(self.folder.path());
    }
}

/// Lets the folder of a trial be deleted. The overlay leaves one in it that its
/// owner may not open.
fn unlock(trial: &Path) {
    let _ = fs::set_permissions(trial.join("work/work"), fs::Permissions::from_mode(0o700));
}

/// Deletes from `space` what is left of trials whose program was killed.
fn sweep(space: &Path) {
    let is_left = |entry: &fs::DirEntry| {
        let changed = entry.metadata().and_then(|data| data.modified()).ok();
        let age = changed.and_then(|changed| changed.elapsed().ok());
        (entry.file_name().to_string_lossy()).starts_with(PREFIX)
            && age.is_some_and(|age| age > LONGEST)
    };
    let entries = fs::read_dir(space).into_iter().flatten().flatten();
    for trial in entries.filter(is_left).map(|entry| entry.path()) {
        unlock(&trial);
        let _ = fs::remove_dir_all(trial);
    }
}

#[cfg(test)]
mod tests {
    use crate::here;
    use std::{os::unix::net::UnixListener, time::SystemTime};

    use super::*;
    use retrowork_host::task::{Captured, capture};

    #[test]
    fn only_the_tools_of_a_trial_see_its_changes() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project with spaces");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a"), "as it is\n").unwrap();
        fs::write(root.join("src/b"), "the same\n").unwrap();
        let left = ["retrowork-trial-old", "retrowork-trial-new", "other"];
        for (name, days) in left.into_iter().zip([2, 0, 2]) {
            let left = folder.path().join(name);
            fs::create_dir_all(left.join("work/work")).unwrap();
            fs::set_permissions(left.join("work/work"), fs::Permissions::from_mode(0o000)).unwrap();
            let changed = SystemTime::now() - days * LONGEST;
            fs::File::open(left).unwrap().set_modified(changed).unwrap();
        }
        let trial = Trial::new(&root, folder.path()).unwrap();
        assert_eq!(
            left.map(|name| folder.path().join(name).exists()),
            [false, true, true]
        );
        for name in &left[1..] {
            unlock(&folder.path().join(name));
        }
        let output = |script: &str| {
            let spec = ProcessSpec::new("sh", root.join("src")).args(["-c", script, "sh", "$x"]);
            let spec = trial.run(spec).unwrap();
            let Captured { stdout, stderr, .. } =
                capture(&here(), &spec, 4096, Duration::from_secs(20)).unwrap();
            assert_eq!(stderr, "", "{script}");
            stdout.trim_end().to_owned()
        };
        trial.set(Path::new("src/a"), "changed\n").unwrap();
        trial.set(Path::new("new/c"), "added\n").unwrap();
        let text = output("cat a b ../new/c; echo written > d; echo more >> b; id -u; echo \"$1\"");
        let user = fs::metadata(&root).unwrap().uid();
        assert_eq!(text, format!("changed\nthe same\nadded\n{user}\n$x"));
        // Elsewhere it can read, but only write temporary files.
        let own = folder.path().join("own");
        fs::write(&own, "own\n").unwrap();
        let elsewhere = format!(
            "cat {own:?}; {{ echo changed > {own:?}; }} 2> /dev/null || echo kept; \
             echo temporary > $TMPDIR/e && cat $TMPDIR/e; tail -n +3 /proc/net/dev | cut -d: -f1"
        );
        assert_eq!(output(&elsewhere), "own\nkept\ntemporary\n    lo");
        assert_eq!(fs::read_to_string(&own).unwrap(), "own\n");
        // The next tool finds what the last one wrote, and nobody else does.
        assert_eq!(output("cat b d"), "the same\nmore\nwritten");
        let text = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        assert_eq!([text("src/a"), text("src/b")], ["as it is\n", "the same\n"]);
        assert!(!root.join("src/d").exists() && !root.join("new").exists());
        let space = trial.folder.path().to_owned();
        drop(trial);
        assert!(!space.exists());
    }

    /// What `script` writes in the folder `root` of `trial`.
    fn output(trial: &Trial, root: &Path, script: &str) -> String {
        let spec = ProcessSpec::new("sh", root).args(["-c", script]);
        let spec = trial.run(spec).unwrap();
        let captured = capture(&here(), &spec, 4096, Duration::from_secs(20)).unwrap();
        assert_eq!(captured.stderr, "", "{script}");
        captured.stdout.trim_end().to_owned()
    }

    #[test]
    fn what_is_saved_later_does_not_get_into_a_trial() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        let source = root.join("src/a");
        fs::write(&source, "first\n").unwrap();
        std::os::unix::fs::symlink("a", root.join("src/link")).unwrap();
        let built = fs::File::create(root.join("built")).unwrap();
        let earlier = SystemTime::now() - Duration::from_secs(1);
        built.set_modified(earlier).unwrap();
        let trial = Trial::new(&root, &folder.path().join("new/space")).unwrap();
        let paths = ["src/a", "src/link", "gone"].map(PathBuf::from);
        trial.keep(paths).unwrap();
        let time = "[ src/a -nt built ] && stat -c %y src/a";
        let kept = output(&trial, &root, time);
        assert!(!kept.is_empty());
        // Setting the text that is there already makes nothing new.
        trial.set(Path::new("src/a"), "first\n").unwrap();
        assert_eq!(output(&trial, &root, time), kept);
        fs::write(&source, "second\n").unwrap();
        assert_eq!(output(&trial, &root, "cat src/a src/link"), "first\nfirst");
    }

    #[test]
    fn a_trial_cannot_reach_other_programs() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        fs::create_dir(&root).unwrap();
        // Some programs give their socket its name only once it is ready.
        let (first, socket) = (folder.path().join("first"), folder.path().join("a socket"));
        let _listener = UnixListener::bind(&first).unwrap();
        fs::rename(first, &socket).unwrap();
        let trial = Trial::new(&root, folder.path()).unwrap();
        let own = std::process::id();
        let left = format!("left-by-{own}");
        let script = format!(
            "[ -e {socket:?} ] && ! [ -S {socket:?} ] && echo covered; \
             kill -0 {own} 2> /dev/null || echo unseen; \
             setsid sh -c 'touch runs; sleep 60' {left} & \
             until [ -e runs ]; do sleep 0.01; done"
        );
        assert_eq!(output(&trial, &root, &script), "covered\nunseen");
        let processes = fs::read_dir("/proc").unwrap().flatten();
        let mut commands = processes.filter_map(|it| fs::read(it.path().join("cmdline")).ok());
        assert!(!commands.any(|line| String::from_utf8_lossy(&line).contains(&left)));
    }

    #[test]
    fn a_trial_has_a_place_of_its_own_for_temporary_files() {
        // The usual place is covered if the project is elsewhere.
        let program = std::env::current_exe().unwrap();
        let folder = tempfile::tempdir_in(program.parent().unwrap()).unwrap();
        let root = folder.path().join("project");
        fs::create_dir(&root).unwrap();
        let trial = Trial::new(&root, folder.path()).unwrap();
        let name = format!("retrowork-{}", std::process::id());
        let script = format!("echo text > {TEMPORARY}/{name}; cat $TMPDIR/{name}");
        assert_eq!(output(&trial, &root, &script), "text");
        assert!(!Path::new(TEMPORARY).join(name).exists());
    }

    #[test]
    fn only_files_of_the_project_can_be_set() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("project");
        fs::create_dir_all(root.join("src")).unwrap();
        let other = root.with_file_name("other");
        fs::write(&other, "own\n").unwrap();
        fs::write(root.join("src/a"), "as it is\n").unwrap();
        fs::set_permissions(root.join("src/a"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("src", root.join("link")).unwrap();
        let trial = Trial::new(&root, folder.path()).unwrap();
        for outside in [&other, Path::new("../other"), Path::new("new/../../other")] {
            let problem = trial.set(outside, "changed\n").unwrap_err().to_string();
            assert!(problem.contains("is outside of"), "{problem}");
        }
        trial.set(&root.join("link/a"), "echo changed\n").unwrap();
        assert_eq!(output(&trial, &root, "src/a; ls link"), "changed\na");
        // Tests can leave a link that leads elsewhere.
        output(
            &trial,
            &root,
            "rm src/a; ln -s ../../other src/a; ln -s .. new",
        );
        for replaced in ["src/a", "new/other"] {
            let problem = trial.set(Path::new(replaced), "changed\n").unwrap_err();
            assert!(problem.to_string().ends_with("was replaced meanwhile"));
        }
        assert_eq!(fs::read_to_string(other).unwrap(), "own\n");
    }
}
