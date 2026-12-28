//! Answers beside the files which modules crates have.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use retrowork_host::{
    RawPath,
    place::Place,
    work::{Link, Lost, Work},
};
use retrowork_platform::EditorText;
use retrowork_projects::SourceTreeTarget;
use serde::{Deserialize, Serialize};

use super::reader::{Body, Build, Module, Reader, Revision, UnsavedTexts};

/// A target of the project at a root.
pub(super) type Key = (PathBuf, SourceTreeTarget);
pub(super) type Modules = Result<Vec<Module>, String>;

/// Reads the modules of crates each time the window asks. The text that an editor has not
/// saved yet counts for its file.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ReadModules;

/// Asks for modules. The answer to an older question is not needed any more.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Ask {
    /// What to find out, if that is not the same as before.
    pub(super) question: Option<Question>,
    /// All sources that are not saved, with the texts that were not sent before.
    pub(super) unsaved: BTreeMap<RawPath, (Revision, Option<EditorText>)>,
}

/// What to find out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Question {
    /// Targets whose modules are on screen.
    pub(super) shown: BTreeSet<Key>,
    /// Files of each project whose targets are wanted.
    pub(super) files: BTreeMap<PathBuf, Vec<RawPath>>,
    /// Every target of the open projects.
    pub(super) targets: BTreeMap<Key, Build>,
}

/// The answer to a question.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Found {
    /// The modules of the targets on screen, without those that were told before.
    pub(super) modules: BTreeMap<Key, Modules>,
    /// The wanted files of each target.
    pub(super) owned: BTreeMap<Key, Vec<RawPath>>,
}

impl Found {
    /// Adds what was told later.
    pub(super) fn add(&mut self, later: Self) {
        self.modules.extend(later.modules);
        self.owned = later.owned;
    }
}

impl Work for ReadModules {
    const NAME: &'static str = "read the modules of crates";
    type Request = Ask;
    type Event = Found;
    type Answer = Result<(), String>;

    fn run(self, place: &Place, link: &Link<Ask, Found>) -> Self::Answer {
        let mut reader = Reader::new(place.files(), link.over().clone());
        let mut question = Question::default();
        let mut unsaved = UnsavedTexts::new();
        let mut told = BTreeMap::new();
        while let Ok(asked) = link.requests().recv() {
            // An older question still counts for what the window has: it drops the
            // modules that are not on screen, and sends each text once.
            for asked in std::iter::once(asked).chain(link.requests().try_iter()) {
                if let Some(newer) = asked.question {
                    question = newer;
                    told.retain(|key, _| question.shown.contains(key));
                }
                take_up(asked.unsaved, &mut unsaved);
            }
            link.tell(question.answer(&mut reader, &unsaved, &mut told));
        }
        Ok(())
    }

    fn lost(lost: Lost) -> Self::Answer {
        Err(lost.into())
    }
}

/// Changes `unsaved` to the texts that are not saved now.
fn take_up(now: BTreeMap<RawPath, (Revision, Option<EditorText>)>, unsaved: &mut UnsavedTexts) {
    unsaved.retain(|file, _| now.contains_key(file.as_path()));
    for (file, (revision, text)) in now {
        if let Some(EditorText(text)) = text {
            unsaved.insert(file.into(), (revision, text));
        }
    }
}

impl Question {
    /// `told` has the modules of the targets that the window knows.
    fn answer(
        &self,
        reader: &mut Reader,
        unsaved: &UnsavedTexts,
        told: &mut BTreeMap<Key, Rc<Modules>>,
    ) -> Found {
        let mut read = BTreeMap::new();
        let mut modules = |key: &Key, build: &Build| -> Rc<Modules> {
            (read.entry(key.clone()))
                .or_insert_with(|| Rc::new(reader.modules(&key.1.source, build, unsaved)))
                .clone()
        };
        let mut owned = BTreeMap::<Key, Vec<RawPath>>::new();
        for (root, files) in &self.files {
            for file in files {
                // The files of a crate are nearly always below the folder of
                // its root. All crates are read only if that finds nothing.
                let (near, far): (Vec<_>, Vec<_>) = (self.targets.iter())
                    .filter(|((project, _), _)| project == root)
                    .partition(|((_, target), _)| {
                        (target.source.parent()).is_some_and(|folder| file.starts_with(folder))
                    });
                for group in [near, far] {
                    let owners: Vec<_> = (group.into_iter())
                        .filter(|(key, build)| {
                            key.1.source == **file
                                || (modules(key, build).as_ref())
                                    .as_ref()
                                    .is_ok_and(|modules| contain(modules, file))
                        })
                        .collect();
                    if !owners.is_empty() {
                        for (key, _) in owners {
                            owned.entry(key.clone()).or_default().push(file.clone());
                        }
                        break;
                    }
                }
            }
        }
        let mut new = BTreeMap::new();
        for key in &self.shown {
            let Some(build) = self.targets.get(key) else {
                continue;
            };
            let modules = modules(key, build);
            if told.get(key) != Some(&modules) {
                new.insert(key.clone(), (*modules).clone());
                told.insert(key.clone(), modules);
            }
        }
        Found {
            modules: new,
            owned,
        }
    }
}

fn contain(modules: &[Module], file: &Path) -> bool {
    modules.iter().any(|module| {
        matches!(&module.body, Body::File(body) if **body == *file)
            || contain(&module.modules, file)
    })
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, sync::mpsc, time::Duration};

    use retrowork_host::{
        files::{FileSystem as _, Memory},
        work::{Told, Works},
    };
    use ropey::Rope;

    use super::*;

    /// The names of the modules on the first level that an answer has for each target.
    fn names(found: &Found) -> Vec<(&str, Vec<&str>)> {
        let modules = found.modules.iter();
        let names = modules.map(|((_, target), modules)| {
            let modules = modules.as_ref().unwrap().iter();
            (&*target.target, modules.map(|it| &*it.name).collect())
        });
        names.collect()
    }

    #[test]
    fn only_what_is_new_travels_in_both_directions() {
        let files = Memory::new();
        files.create_dir_all(Path::new("/work")).unwrap();
        for (path, text) in [("/work/a.rs", "mod one {}"), ("/work/b.rs", "mod two {}")] {
            files.write(Path::new(path), text.as_bytes()).unwrap();
        }
        let mut works = Works::default();
        works.add::<ReadModules>();
        let place = Place::without_programs(Arc::new(files), works);
        let (send, told) = mpsc::channel();
        let reading = place
            .start(ReadModules, Arc::new(move |news| send.send(news).is_ok()))
            .unwrap();
        let next = || match told.recv_timeout(Duration::from_secs(20)).unwrap() {
            Told::Event(found) => found,
            Told::Ended(ended) => panic!("it has ended: {ended:?}"),
        };
        let key = |name: &str| {
            let target = SourceTreeTarget {
                unit: "work".into(),
                package_id: None,
                target: name.into(),
                source: format!("/work/{name}.rs").into(),
            };
            (PathBuf::from("/work"), target)
        };
        let question = |shown: &[&str]| Question {
            shown: shown.iter().map(|name| key(name)).collect(),
            files: [("/work".into(), vec![Path::new("/work/b.rs").into()])].into(),
            targets: [(key("a"), Build::default()), (key("b"), Build::default())].into(),
        };
        let ask = |question: Option<Question>, unsaved: Option<(u64, Option<&str>)>| {
            let unsaved = unsaved.map(|(revision, text)| {
                let document = serde_json::from_str("1").unwrap();
                let text = text.map(|text| EditorText(Rope::from_str(text)));
                (Path::new("/work/a.rs").into(), ((document, revision), text))
            });
            let unsaved = unsaved.into_iter().collect();
            assert!(reading.send(Ask { question, unsaved }));
        };

        ask(Some(question(&["a", "b"])), None);
        let found = next();
        assert_eq!(names(&found), [("a", vec!["one"]), ("b", vec!["two"])]);
        let owned = [(key("b"), vec![Path::new("/work/b.rs").into()])];
        assert_eq!(found.owned, owned.into());

        // The text in an editor counts, and stays known until it is saved.
        ask(None, Some((1, Some("mod typed {}"))));
        assert_eq!(names(&next()), [("a", vec!["typed"])]);
        ask(None, Some((1, None)));
        assert_eq!(names(&next()), []);
        ask(None, None);
        assert_eq!(names(&next()), [("a", vec!["one"])]);

        // The window has dropped the modules that it did not show in between.
        ask(Some(question(&["b"])), None);
        ask(Some(question(&["a", "b"])), None);
        let found = next();
        let found = if found.modules.is_empty() {
            next()
        } else {
            found
        };
        assert_eq!(names(&found), [("a", vec!["one"])]);
        drop(reading);
    }
}
