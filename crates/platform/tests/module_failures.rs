//! Modules that panic in each place where the platform calls them.

mod texts;

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use retrowork_host::{files::Files, work::Works};
use retrowork_platform::{
    ActivationContext, ActivationError, Caller, CommandContext, CommandDefinition, CommandError,
    CommandId, Dependency, DocumentObserver, Module, ModuleManifest, ModuleResource, ModuleState,
    Platform, SessionState, SettingDefinition, Shell, StatusLabel, TextModel, ViewContent,
    ViewEvent, ViewId, ViewLocation, ViewProvider, ViewTarget,
    core::{COMMAND_LIST_MODULES, COMMAND_RESTART},
    host::Rest,
};
use serde_json::{Value, json};
use texts::{Texts, edit, flush, open, output};

/// The places in which the module can panic.
#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    Nowhere,
    Works,
    Manifest,
    Activation,
    Command,
    Availability,
    Description,
    Checked,
    Choices,
    Relevance,
    Fit,
    Confirmed,
    Content,
    Event,
    Observer,
    Moved,
    Completion,
    Status,
    Save,
    Restore,
    Offers,
    Shutdown,
}

/// Panics in one place, by borrowing its state twice as a nested call does.
#[derive(Clone)]
struct Fragile {
    at: Rc<Cell<At>>,
    state: Rc<RefCell<u32>>,
    /// How many answers it got.
    answers: Rc<Cell<u32>>,
}

impl Fragile {
    fn new(at: At) -> Self {
        Self {
            at: Rc::new(Cell::new(at)),
            state: Rc::default(),
            answers: Rc::default(),
        }
    }

    fn reach(&self, place: At) {
        let _borrowed = self.state.borrow_mut();
        if self.at.get() == place {
            *self.state.borrow_mut() += 1;
        }
    }
}

const VIEW: &str = "fragile.view";
const RUN: &str = "fragile.run";
const ASK: &str = "fragile.ask";
const WAIT: &str = "fragile.wait";

impl Module for Fragile {
    fn works(&self, _: &mut Works) {
        self.reach(At::Works);
    }

    fn manifest(&self) -> ModuleManifest {
        self.reach(At::Manifest);
        ModuleManifest::bundled("fragile", "Fragile", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        self.reach(At::Activation);
        let its = || self.clone();
        let (bottom, provider) = (ViewLocation::Bottom, Rc::new(its()));
        cx.view(ViewId::literal(VIEW), "Fragile", bottom, 0, provider)?;
        cx.observe_documents(Rc::new(its()));
        cx.session_state(Rc::new(its()))?;
        cx.manage(Rc::new(its()));
        let run = its();
        let command = CommandDefinition::new(CommandId::literal(RUN), "Run", move |cx| {
            // Nothing that a failed command asked for is done.
            cx.shell
                .run_command(CommandId::literal("sound.count"), None);
            run.reach(At::Command);
            Ok(())
        });
        let [available, described, checked, choices, relevant, fit] = [(); 6].map(|()| its());
        cx.register_command(
            command
                .available_when(move |_, _, _| {
                    available.reach(At::Availability);
                    Ok(())
                })
                .described_by(move |_, _| {
                    described.reach(At::Description);
                    "Runs".into()
                })
                .checked_when(move |_| {
                    checked.reach(At::Checked);
                    true
                })
                .choices(move |_, _| {
                    choices.reach(At::Choices);
                    Vec::new()
                })
                .relevant_when(move |_, _| {
                    relevant.reach(At::Relevance);
                    true
                })
                .in_context_when(move |_, _, _| {
                    fit.reach(At::Fit);
                    true
                }),
        )?;
        let agreed = its();
        cx.command(CommandId::literal(ASK), "Ask", move |cx| {
            let agreed = agreed.clone();
            let question = retrowork_platform::Question {
                kind: "fragile",
                title: "Go on?".into(),
                detail: String::new(),
                agree: "Go On",
                enter: retrowork_platform::Answer::Agree,
            };
            cx.confirm_action(question, move |_| {
                agreed.reach(At::Confirmed);
                Ok(())
            })
            .map_err(CommandError::failed)
        })?;
        let rested = its();
        cx.command(CommandId::literal(WAIT), "Wait", move |cx| {
            let rested = rested.clone();
            let then = move |(), _: &mut CommandContext<'_>| {
                rested.answers.set(rested.answers.get() + 1);
                rested.reach(At::Completion);
            };
            cx.services.host().ask(Rest(Duration::ZERO), then).detach();
            Ok(())
        })?;
        let label = its();
        cx.status_indicator("fragile.status", 0, None, move |_| {
            label.reach(At::Status);
            Some(StatusLabel::new("Fragile works"))
        });
        let offers = its();
        cx.setting(
            SettingDefinition::new("fragile.size", 1, "A size.").offers(move || {
                offers.reach(At::Offers);
                Vec::new()
            }),
        )?;
        Ok(())
    }
}

impl ViewProvider for Fragile {
    fn content(&self, _: &Shell) -> ViewContent {
        self.reach(At::Content);
        ViewContent::Text(TextModel::default())
    }

    fn handle(&self, _: ViewEvent, _: &mut CommandContext<'_>) -> Result<(), CommandError> {
        self.reach(At::Event);
        Ok(())
    }
}

impl DocumentObserver for Fragile {
    fn update_documents(&self, _: &mut CommandContext<'_>) {
        self.reach(At::Observer);
    }

    fn files_moved(&self, _: &std::path::Path, _: &std::path::Path, _: &mut CommandContext<'_>) {
        self.reach(At::Moved);
    }
}

impl SessionState for Fragile {
    fn save(&self) -> Value {
        self.reach(At::Save);
        json!("kept")
    }

    fn restore(&self, _: &Value, _: bool, _: &mut CommandContext<'_>) {
        self.reach(At::Restore);
    }
}

impl ModuleResource for Fragile {
    fn shutdown(&self) {
        self.reach(At::Shutdown);
    }
}

/// A module without faults. It counts how often its command ran.
struct Sound(Rc<Cell<u32>>);

impl Module for Sound {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("sound", "Sound", semver::Version::new(1, 0, 0))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let count = Rc::clone(&self.0);
        cx.command(CommandId::literal("sound.count"), "Count", move |_| {
            count.set(count.get() + 1);
            Ok(())
        })
    }
}

fn state(platform: &Platform, id: &str) -> ModuleState {
    let modules = platform.modules();
    let module = modules.iter().find(|it| it.manifest.id.as_str() == id);
    module.unwrap().state.clone()
}

fn settle(platform: &mut Platform) {
    platform.settle(Duration::from_secs(60));
}

/// Does all that makes the platform call the module.
fn use_everything(platform: &mut Platform) {
    let [run, ask, wait] = [RUN, ASK, WAIT].map(CommandId::literal);
    let view = ViewId::literal(VIEW);
    let _ = platform.command_description(&run);
    let _ = platform.command_checked(&run);
    let _ = platform.command_choices(&run);
    let _ = platform.command_hidden_in_context(&run, None, false);
    let _ = platform.view_content(&view);
    let _ = platform
        .contributions()
        .status_items(platform.shell())
        .count();
    let _ = platform.settings().entries();
    let _ = platform.view_event(&view.into(), ViewEvent::TreeActivate("row".into()));
    let _ = platform.execute(&run, None);
    let _ = platform.execute(&wait, None);
    let _ = platform.execute(&ask, None);
    if let Some(question) = platform.shell_mut().take_confirmation() {
        platform.answer_confirmation(&question, true);
    }
    platform
        .shell_mut()
        .files_moved(vec![("/a".into(), "/b".into())]);
    platform.flush_requests().unwrap();
    settle(platform);
}

#[test]
fn a_panic_anywhere_turns_off_only_its_module() {
    for at in [
        At::Nowhere,
        At::Command,
        At::Availability,
        At::Description,
        At::Checked,
        At::Choices,
        At::Relevance,
        At::Fit,
        At::Confirmed,
        At::Content,
        At::Event,
        At::Observer,
        At::Moved,
        At::Completion,
        At::Status,
        At::Save,
        At::Offers,
    ] {
        let folder = tempfile::tempdir().unwrap();
        let count = Rc::new(Cell::new(0));
        let mut platform = Platform::builder()
            .module(Fragile::new(at))
            .module(Sound(Rc::clone(&count)))
            .state_file(folder.path().join("state.json"))
            .build();
        use_everything(&mut platform);
        let run = CommandId::literal(RUN);
        let content = platform.view_content(&ViewId::literal(VIEW)).unwrap();
        if at == At::Nowhere {
            assert_eq!(state(&platform, "fragile"), ModuleState::Active);
            assert_eq!(count.get(), 1);
            assert_eq!(platform.command_disabled_reason(&run, None), None);
            continue;
        }

        let ModuleState::Failed(reason) = state(&platform, "fragile") else {
            panic!("a panic in {at:?} was not noticed");
        };
        assert!(reason.contains("borrowed"), "{at:?}: {reason}");
        let failure = format!("The module Fragile (fragile) failed: {reason}");
        let ViewContent::Failed(shown) = content else {
            panic!("{at:?}: the view shows {content:?}");
        };
        assert_eq!(shown.to_string(), failure);
        let refused = platform.command_disabled_reason(&run, None);
        assert_eq!(refused.as_ref(), Some(&failure), "{at:?}");
        let refused = platform.execute(&run, None).unwrap_err();
        assert_eq!(refused.to_string(), failure, "{at:?}");
        let told = output(&platform);
        let told = told.iter().filter(|line| **line == failure).count();
        assert_eq!(told, 1, "{at:?}: {:?}", output(&platform));

        let ran = count.get();
        let [sound, list] = ["sound.count", COMMAND_LIST_MODULES].map(CommandId::literal);
        platform.execute(&sound, None).unwrap();
        assert_eq!(count.get(), ran + 1, "{at:?}");
        assert_eq!(state(&platform, "sound"), ModuleState::Active);
        platform.execute(&list, None).unwrap();
        let listed = format!("FAILED: {reason}");
        assert!(output(&platform).iter().any(|line| line.ends_with(&listed)));
    }
}

#[test]
fn a_failed_command_leaves_nothing_to_do() {
    let count = Rc::new(Cell::new(0));
    let mut platform = Platform::builder()
        .module(Fragile::new(At::Command))
        .module(Sound(Rc::clone(&count)))
        .build();
    let run = CommandId::literal(RUN);
    platform.execute(&run, None).unwrap_err();
    settle(&mut platform);
    assert_eq!(count.get(), 0);
}

#[test]
fn a_module_that_panics_as_it_starts_is_not_loaded() {
    for at in [At::Works, At::Manifest, At::Activation] {
        let platform = Platform::builder()
            .module(Fragile::new(at))
            .module(Sound(Rc::default()))
            .build();
        // Its id is not known without its manifest.
        let id = match at {
            At::Manifest => "unknown.module-1",
            _ => "fragile",
        };
        let ModuleState::Rejected(reason) = state(&platform, id) else {
            panic!("the module started");
        };
        assert!(reason.to_string().contains("borrowed"), "{at:?}: {reason}");
        let told = output(&platform);
        let is_told = |line: &String| line.contains("not loaded") && line.contains("borrowed");
        assert!(told.iter().any(is_told), "{at:?}: {told:?}");
        assert_eq!(state(&platform, "sound"), ModuleState::Active);
    }
}

/// Another module can wait for what a module does with an answer.
#[test]
fn a_failed_module_still_gets_the_answers_it_waits_for() {
    let fragile = Fragile::new(At::Nowhere);
    let mut platform = Platform::builder().module(fragile.clone()).build();
    platform.execute(&CommandId::literal(WAIT), None).unwrap();
    fragile.at.set(At::Command);
    platform
        .execute(&CommandId::literal(RUN), None)
        .unwrap_err();
    assert_eq!(fragile.answers.get(), 0);
    settle(&mut platform);
    assert_eq!(fragile.answers.get(), 1);
}

/// Code that one module gives another, as a contribution and as a callback.
#[test]
fn a_panic_counts_for_the_module_that_wrote_the_code() {
    type Calls = retrowork_platform::Registry<fn()>;
    struct Owner(Rc<Calls>, Rc<RefCell<Option<Caller>>>);
    struct Contributor(Rc<Calls>, Rc<RefCell<Option<Caller>>>);
    impl Module for Owner {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("owner", "Owner", semver::Version::new(1, 0, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let (calls, caller) = (Rc::clone(&self.0), Rc::clone(&self.1));
            cx.command(CommandId::literal("owner.call"), "Call", move |cx| {
                let called = calls.get("call").unwrap().call_with(cx, |call, _| call());
                let failure = called.unwrap_err().to_string();
                assert_eq!(
                    failure,
                    "The module Contributor (contributor) failed: a fault"
                );
                let caller = caller.borrow_mut().take().unwrap();
                // A callback has the services of its own module.
                assert!(cx.services.get::<Cell<u8>>().is_none());
                let own = caller.call_with(cx, |cx| cx.services.get::<Cell<u8>>().is_some());
                assert_eq!(own, Ok(true));
                caller
                    .call(|| panic!("a callback"))
                    .map_err(CommandError::from)
            })
        }
    }
    impl Module for Contributor {
        fn manifest(&self) -> ModuleManifest {
            let version = semver::Version::new(1, 0, 0);
            ModuleManifest::bundled("contributor", "Contributor", version)
                .depends_on(Dependency::literal("owner", "^1"))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            self.0.register(cx, "call", || panic!("a fault"))?;
            self.1.replace(Some(Caller::now()));
            cx.provide(Rc::new(Cell::new(0_u8)))
        }
    }
    let calls = Rc::new(Calls::new(retrowork_platform::ModuleId::literal("owner")));
    let caller = Rc::default();
    let mut platform = Platform::builder()
        .module(Owner(Rc::clone(&calls), Rc::clone(&caller)))
        .module(Contributor(calls, caller))
        .build();
    let failed = platform.execute(&CommandId::literal("owner.call"), None);
    let failed = failed.unwrap_err().to_string();
    assert_eq!(
        failed,
        "The module Contributor (contributor) failed: a callback"
    );
    assert_eq!(state(&platform, "owner"), ModuleState::Active);
    let first = ModuleState::Failed("a fault".into());
    assert_eq!(state(&platform, "contributor"), first);
}

/// What the module has in the state file at `path`.
fn saved(path: &PathBuf) -> Value {
    let state: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    state["modules"]["fragile"].clone()
}

#[test]
fn the_session_of_a_failed_module_stays_unless_it_is_the_cause() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("state.json");
    let start = |fragile: &Fragile| {
        let builder = Platform::builder().module(fragile.clone());
        builder.state_file(&path).build()
    };
    let fragile = Fragile::new(At::Nowhere);
    let mut platform = start(&fragile);
    settle(&mut platform);
    platform.flush_requests().unwrap();
    fragile.at.set(At::Save);
    platform.flush_requests().unwrap();
    // It also panics as it stops, and the rest of the end goes on.
    fragile.at.set(At::Shutdown);
    drop(platform);
    assert_eq!(saved(&path), "kept");

    // The session that was restored also stays if the module fails before it saves one.
    let mut platform = start(&Fragile::new(At::Save));
    settle(&mut platform);
    platform.flush_requests().unwrap();
    assert!(matches!(
        state(&platform, "fragile"),
        ModuleState::Failed(_)
    ));
    drop(platform);
    assert_eq!(saved(&path), "kept");

    let mut platform = start(&Fragile::new(At::Restore));
    settle(&mut platform);
    assert!(matches!(
        state(&platform, "fragile"),
        ModuleState::Failed(_)
    ));
    platform.flush_requests().unwrap();
    drop(platform);
    assert_eq!(saved(&path), Value::Null);
}

#[test]
fn unsaved_text_of_a_failed_module_comes_back_after_a_restart() {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("source.txt").canonicalize();
    let source =
        source.unwrap_or_else(|_| folder.path().canonicalize().unwrap().join("source.txt"));
    std::fs::write(&source, "saved").unwrap();
    let files: Files = Files::clone(retrowork_platform::here().files());
    let start = || {
        let mut platform = Platform::builder()
            .module(Texts(Files::clone(&files)))
            .recovery_directory(folder.path().join("recovery"))
            .state_file(folder.path().join("state.json"))
            .build();
        settle(&mut platform);
        platform
    };
    let mut platform = start();
    let document = open(&mut platform, source.to_str().unwrap());
    edit(&mut platform, document, "unsaved");
    let target = ViewTarget::Document(document);
    let panics = ViewEvent::TreeActivate("panic".into());
    platform.view_event(&target, panics).unwrap_err();
    settle(&mut platform);
    let content = platform.document_content(document);
    assert!(
        matches!(content, Some(ViewContent::Failed(_))),
        "{content:?}"
    );

    // Exit asks about the text. A restart need not, because it comes back.
    platform.shell_mut().request_quit();
    assert!(!platform.shell().quit_requested());
    assert!(platform.shell_mut().take_confirmation().is_some());
    let restart = CommandId::literal(COMMAND_RESTART);
    platform.execute(&restart, None).unwrap();
    assert!(platform.shell().restart_requested());
    flush(&platform);
    drop(platform);

    let platform = start();
    let session = texts::session(&platform, 0);
    assert_eq!(session.text().to_string(), "unsaved");
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "saved");
}
