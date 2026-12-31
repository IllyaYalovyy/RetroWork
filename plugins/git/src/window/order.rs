//! The order of the files in a review. What others are built on comes first,
//! so that a reader knows it before its use.

use std::{collections::BTreeMap, path::Path, sync::Arc};

use retrowork_projects::{Project, TargetKind};

/// Files that a tool writes to keep what it resolved.
const LOCK_FILES: [&str; 3] = ["go.sum", "package-lock.json", "pnpm-lock.yaml"];

/// The part of a change that a file belongs to, in the order to read them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// Part of a unit, with how many units that one is built on.
    Code(usize),
    Tests(usize),
    /// Not built into anything, such as a text for users.
    Rest,
    Lock,
}

/// Knows how the files of a project are built on each other.
#[derive(Default)]
pub(super) struct ReadingOrder {
    project: Option<Arc<Project>>,
    levels: BTreeMap<String, usize>,
}

impl ReadingOrder {
    /// Follows `project`. Returns whether the order can be another one now.
    pub(super) fn follow(&mut self, project: Option<&Arc<Project>>) -> bool {
        if self.project.as_ref().map(Arc::as_ptr) == project.map(Arc::as_ptr) {
            return false;
        }
        self.project = project.cloned();
        self.levels = project.map_or_else(BTreeMap::new, |project| project.levels());
        true
    }

    /// Sorts files by the part of the change that they belong to. Those of the
    /// same part stay as they are.
    pub(super) fn sort<T>(&self, files: &mut [T], path: impl Fn(&T) -> &Path) {
        files.sort_by_cached_key(|file| self.part(path(file)));
    }

    fn part(&self, file: &Path) -> Part {
        let name = (file.file_name()).map_or_else(Default::default, |name| name.to_string_lossy());
        if name.ends_with(".lock") || LOCK_FILES.contains(&&*name) {
            return Part::Lock;
        }
        let unit = self
            .project
            .as_ref()
            .and_then(|project| project.unit_of(file));
        let Some(unit) = unit else {
            return Part::Rest;
        };
        // The folder of a unit can hold everything else of the project, too. A
        // build script is there alone.
        let is_built = unit.targets_with(file).iter().any(|target| {
            target.kind != TargetKind::BuildScript || target.source.as_deref() == Some(file)
        });
        if !is_built && file != unit.manifest {
            return Part::Rest;
        }
        let level = self.levels.get(&unit.id).copied().unwrap_or(0);
        if unit.only_tests_need(file) || is_named_as_test(file) {
            Part::Tests(level)
        } else {
            Part::Code(level)
        }
    }
}

/// Whether the name of a source tells that it only has tests.
fn is_named_as_test(file: &Path) -> bool {
    let stem = (file.file_stem()).map_or_else(Default::default, |stem| stem.to_string_lossy());
    let ends = ["_test", "_tests", ".test", ".spec"];
    matches!(&*stem, "test" | "tests")
        || stem.starts_with("test_")
        || ends.iter().any(|end| stem.ends_with(end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use retrowork_projects::{Target, Unit};

    #[test]
    fn code_comes_before_what_is_built_on_it_and_tests_come_last() {
        let unit = |name: &str| Unit {
            id: name.into(),
            name: name.into(),
            version: None,
            manifest: format!("/work/{name}/build").into(),
            targets: [
                ("build.rs", TargetKind::BuildScript),
                ("src/lib.rs", TargetKind::Library),
                ("it/main.rs", TargetKind::Test),
            ]
            .map(|(source, kind)| Target {
                id: source.into(),
                name: source.into(),
                kind,
                source: Some(format!("/work/{name}/{source}").into()),
            })
            .into(),
            features: Vec::new(),
        };
        let project = Project {
            provider: "custom".into(),
            name: "project".into(),
            root: "/work".into(),
            units: ["app", "core"].map(unit).into(),
            workspace: None,
        };
        let mut order = ReadingOrder::default();
        assert!(!order.follow(None));
        assert!(order.follow(Some(&Arc::new(project))));
        order.levels = [("app".into(), 1), ("core".into(), 0)].into();
        let sorted = [
            "core/build",
            "core/build.rs",
            "core/src/lib.rs",
            "app/src/lib.rs",
            "core/it/main.rs",
            "core/src/tests.rs",
            "app/it/data.txt",
            "README",
            "core/notes.txt",
            "build.lock",
        ];
        let mut files = sorted.map(|file| Path::new("/work").join(file));
        files.sort();
        order.sort(&mut files, |file| file);
        assert_eq!(files, sorted.map(|file| Path::new("/work").join(file)));
    }
}
