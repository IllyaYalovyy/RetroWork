//! What Cargo support does beside the files of a project.

use std::{path::PathBuf, sync::Arc, time::Duration};

use retrowork_host::{
    files::Files,
    place::Place,
    task::{self, Captured, ProcessSpec},
    work::{Lost, Question, Works},
};
use retrowork_projects::share_provider;
use serde::{Deserialize, Serialize};

use crate::{CARGO, CargoProvider, cache_roots, cargo_home, without_install};

/// Adds all that a place has to know for Cargo.
pub(crate) fn add_to(works: &mut Works) {
    share_provider(works, Arc::new(CargoProvider));
    works.add::<FindCaches>().add::<NewPackage>();
}

/// Finds the folders in which Cargo keeps the sources of dependencies.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FindCaches;

impl Question for FindCaches {
    const NAME: &'static str = "find the caches of Cargo";
    type Answer = Vec<PathBuf>;

    fn answer(self, place: &Place) -> Vec<PathBuf> {
        cargo_home(|name| std::env::var_os(name))
            .filter(|home| home.is_absolute())
            .map_or_else(Vec::new, |home| cache_roots(place.files(), &home).into())
    }

    fn lost(_: Lost) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// Lets Cargo make a package in a folder that does not exist yet.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct NewPackage {
    /// The folder for the new one.
    pub(crate) parent: PathBuf,
    pub(crate) name: String,
    pub(crate) is_library: bool,
}

impl Question for NewPackage {
    const NAME: &'static str = "make a Cargo package";
    /// What Cargo printed, or why it did not run.
    type Answer = Result<Captured, String>;

    fn answer(self, place: &Place) -> Self::Answer {
        create(place.files(), &self, |spec| {
            task::capture(place, spec, 64 * 1024, Duration::from_secs(60))
        })
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Runs Cargo once for a folder that does not exist yet. Only Cargo changes files.
fn create(
    files: &Files,
    package: &NewPackage,
    run: impl FnOnce(&ProcessSpec) -> Result<Captured, String>,
) -> Result<Captured, String> {
    let NewPackage {
        parent,
        name,
        is_library,
    } = package;
    match files.symlink_metadata(&parent.join(name)) {
        Ok(_) => return Err("the destination already exists".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot check the destination: {error}")),
    }
    let kind = if *is_library { "--lib" } else { "--bin" };
    let spec = without_install(ProcessSpec::new(CARGO, parent))
        .args(["new", kind, "--color", "never", "--", name]);
    run(&spec)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, sync::Arc};

    use retrowork_host::{files::Disk, task::TaskOutcome};

    use super::*;
    use crate::tool_failure;

    fn disk() -> Files {
        Arc::new(Disk)
    }

    fn package(parent: &Path, name: &str, is_library: bool) -> NewPackage {
        NewPackage {
            parent: parent.to_owned(),
            name: name.into(),
            is_library,
        }
    }

    #[test]
    fn interruption_leaves_cargo_output_and_a_retry_refuses_the_collision() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path();
        let destination = parent.join("sample");
        let source = destination.join("Cargo.toml");
        let sample = package(parent, "sample", true);
        let output = create(&disk(), &sample, |spec| {
            assert_eq!(spec.cwd, parent);
            assert_eq!(
                spec.args,
                ["new", "--lib", "--color", "never", "--", "sample"]
            );
            fs::create_dir(&destination).unwrap();
            fs::write(&source, "partial output").unwrap();
            Ok(Captured {
                stdout: String::new(),
                stderr: "Cargo diagnostic".into(),
                outcome: TaskOutcome::Signalled(15),
            })
        })
        .unwrap();
        assert!(tool_failure("new", &output).contains("Cargo diagnostic"));
        let retry = create(&disk(), &sample, |_| panic!("retry must not run Cargo"));
        assert_eq!(
            retry.err().as_deref(),
            Some("the destination already exists")
        );
        assert_eq!(fs::read_to_string(source).unwrap(), "partial output");
    }

    #[test]
    fn a_dangling_destination_symlink_is_an_existing_entry() {
        let temp = tempfile::tempdir().unwrap();
        let destination = temp.path().join("link");
        std::os::unix::fs::symlink("missing", &destination).unwrap();
        let link = package(temp.path(), "link", false);
        let result = create(&disk(), &link, |_| panic!("must not run Cargo"));
        assert_eq!(
            result.err().as_deref(),
            Some("the destination already exists")
        );
        assert_eq!(fs::read_link(destination).unwrap(), Path::new("missing"));
    }
}
