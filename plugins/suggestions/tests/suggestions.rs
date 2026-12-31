//! The Suggestions module through the platform's public API, with the real
//! rust-analyzer and a script in the place of the program that asks a model.

use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use retrowork_assistant::AssistantModule;
use retrowork_comments::{CommentsModule, VIEW_COMMENTS, pane::PaneModel};
use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_language_server::LanguageServerModule;
use retrowork_platform::{
    CommandError, CommandId, DocumentKind, MarkdownModel, Platform, PlatformBuilder, Severity,
    TextPoint, ViewContent, ViewEvent, ViewId, ViewTarget,
    core::COMMAND_TOGGLE_LEFT_DOCK,
    document_session::{Diagnostic, DocumentSession},
    markdown_text,
    test_support::write_script,
};
use retrowork_projects::{ProjectWorkspace, ProjectsModule};
use retrowork_suggestions::{
    COMMAND_CHECK, COMMAND_CRITICAL, COMMAND_INSERT, COMMAND_SHOW, SuggestionsModule,
    VIEW_SUGGESTIONS,
};

/// Counts the programs and the questions, and answers with a file: `checked`
/// about a claim, `remarks` about a function, `same` about a new one, and `answer`
/// about a struct.
const PROPOSE: &str = r#"
echo >> started
read -r question
echo "$question" >> questions
case "$question" in
  *"The claim is about"*) cat checked ;;
  *"The function is"*) cat remarks ;;
  *"The new function"*) cat same ;;
  *) cat answer ;;
esac
"#;

const TEXT: &str = "\
/// What a customer sends.
pub struct Order {
}

fn main() {}
";

struct Fixture {
    folder: tempfile::TempDir,
    platform: Platform,
    /// How long something may take.
    patience: Duration,
}

impl Fixture {
    /// Opens a Rust file with `text`. The user has chosen `provider`.
    fn new(provider: &str, text: &str) -> Self {
        let plain = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(LanguageServerModule);
        Self::with(plain, provider, text)
    }

    /// Opens a Rust file in a project.
    fn in_project(provider: &str, text: &str) -> Self {
        let modules = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(retrowork_cargo::CargoModule)
            .module(LanguageServerModule);
        let mut fixture = Self::with(modules, provider, text);
        let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
        let folder = serde_json::json!({ "directory": fixture.folder.path() });
        fixture.platform.execute(&open, Some(&folder)).unwrap();
        fixture.settle("Cargo tells about the project", |fixture| {
            let workspace = fixture.platform.services().get::<ProjectWorkspace>();
            workspace
                .unwrap()
                .root_of(&fixture.path("order.rs"))
                .is_some()
        });
        fixture
    }

    /// Opens a Rust file in a package that rust-analyzer reads.
    fn analyzed(provider: &str, text: &str) -> Self {
        let modules = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(retrowork_cargo::CargoModule)
            .module(LanguageServerModule)
            .module(retrowork_rust::RustModule);
        let mut fixture = Self::with(modules, provider, text);
        // The language server reads the whole standard library first.
        fixture.patience = Duration::from_secs(60);
        fixture
    }

    fn with(modules: PlatformBuilder, provider: &str, text: &str) -> Self {
        // Files in a folder whose name starts with a dot are hidden.
        let folder = tempfile::Builder::new().prefix("order").tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let start = format!("cd {}\n{PROPOSE}", folder.path().display());
        write_script(&path("claude"), &start);
        let settings = format!(
            "[assistant]\nclaude-program = {:?}\nprovider = {provider:?}\n",
            path("claude")
        );
        fs::write(path("settings.toml"), settings).unwrap();
        let manifest =
            "[package]\nname = \"order\"\nedition = \"2024\"\n\n[lib]\npath = \"order.rs\"\n";
        fs::write(path("Cargo.toml"), manifest).unwrap();
        let platform = modules
            .state_file(path("state.json"))
            .user_settings(path("settings.toml"))
            .module(AssistantModule)
            .module(CommentsModule::default())
            .module(SuggestionsModule)
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        let mut fixture = Self {
            folder,
            platform,
            patience: Duration::from_secs(20),
        };
        fixture.open("order.rs", text);
        fixture.answer(&[("customer", "u64"), ("lines", "Vec<Line>")]);
        fixture
    }

    /// Ends the program and starts it again, with the session as it was.
    fn restart(&mut self) {
        drop(std::mem::replace(
            &mut self.platform,
            Platform::builder().build(),
        ));
        self.platform = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(LanguageServerModule)
            .state_file(self.path("state.json"))
            .user_settings(self.path("settings.toml"))
            .module(AssistantModule)
            .module(CommentsModule::default())
            .module(SuggestionsModule)
            .build();
        self.settle("the file is open again", |fixture| {
            fixture.is_in_front("order.rs")
        });
    }

    /// Opens a file with `text`.
    fn open(&mut self, name: &str, text: &str) {
        let path = self.path(name);
        fs::write(&path, text).unwrap();
        (self.platform.shell_mut()).open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            path.to_str().unwrap(),
        );
        self.platform.flush_requests().unwrap();
        self.settle("the file is open", |fixture| fixture.is_in_front(name));
    }

    /// Whether the file with this name is in front and was read.
    fn is_in_front(&self, name: &str) -> bool {
        let document = self.platform.shell().active_document();
        (document.and_then(|document| document.provider.session()))
            .is_some_and(|session| session.path() == self.path(name))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// Sets what the model says from now on.
    fn answer(&self, fields: &[(&str, &str)]) {
        let fields: Vec<_> = (fields.iter())
            .map(|(name, ty)| {
                serde_json::json!({
                    "name": name,
                    "type": ty,
                    "doc": format!("The {name}."),
                    "value": "default()",
                })
            })
            .collect();
        self.say("answer", serde_json::json!({ "fields": fields }));
    }

    /// Sets what is said about functions from now on: a line, the remark on it,
    /// and whether it is critical.
    fn remark(&self, remarks: &[(&str, &str, bool)]) {
        let remarks: Vec<_> = (remarks.iter())
            .map(|(line, remark, critical)| {
                serde_json::json!({ "line": line, "remark": remark, "critical": critical })
            })
            .collect();
        self.say("remarks", serde_json::json!({ "remarks": remarks }));
    }

    fn say(&self, file: &str, answer: serde_json::Value) {
        let outcome = serde_json::json!({
            "type": "result",
            "structured_output": answer,
            "total_cost_usd": 0.001,
        });
        fs::write(self.path(file), format!("{outcome}\n")).unwrap();
    }

    /// Adds `time.rs`, and other functions that make its words rare.
    fn write_functions(&self) {
        fs::write(self.path("time.rs"), TIME).unwrap();
        let others: String = (0..20).map(|n| format!("fn f{n}() {{}}\n")).collect();
        fs::write(self.path("others.rs"), others).unwrap();
    }

    /// Types `new` in the place of the first `old`, with the caret behind it.
    fn retype(&mut self, old: &str, new: &str) {
        let text = self.text().replacen(old, new, 1);
        self.session().edit(text.as_str().into());
        self.go(new);
    }

    /// Puts the caret behind the first `before` and lets the module see it.
    fn go(&mut self, before: &str) {
        self.caret(before);
        self.execute(COMMAND_TOGGLE_LEFT_DOCK).unwrap();
    }

    /// The questions so far, as they were put.
    fn questions(&self) -> Vec<String> {
        let questions = fs::read_to_string(self.path("questions")).unwrap_or_default();
        let text = |line: &str| {
            let question: serde_json::Value = serde_json::from_str(line).unwrap();
            question["message"]["content"].as_str().unwrap().to_owned()
        };
        questions.lines().map(text).collect()
    }

    /// Lets some time pass, in which nothing is asked.
    fn wait(&mut self, time: Duration) {
        let (asked, end) = (self.questions(), Instant::now() + time);
        while Instant::now() < end {
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
        }
        assert_eq!(self.questions(), asked);
    }

    /// Follows a link of the pane, the one with this title.
    fn follow(&mut self, title: &str) {
        let (_, _, text) = self.pane();
        let start = text.find(&format!("[{title}](")).unwrap() + title.len() + 3;
        let link = text[start..].split(')').next().unwrap().to_owned();
        self.event(ViewEvent::OpenLink(link)).unwrap();
    }

    /// The place that the editor in front is told to show.
    fn shown_place(&self) -> Option<TextPoint> {
        let document = self.platform.shell().active_document().unwrap().id;
        let Some(ViewContent::Source(model)) = self.platform.document_content(document) else {
            panic!("a source is in front");
        };
        model.reveal.map(|reveal| reveal.point)
    }

    /// The comments on the file: the line, whether it is critical, and the text.
    fn comments(&self) -> Vec<(usize, bool, String)> {
        let view = ViewId::literal(VIEW_COMMENTS);
        let Some(ViewContent::Native(model)) = self.platform.view_content(&view) else {
            panic!("the comments have a pane of their own");
        };
        let model = model.get::<PaneModel>().unwrap();
        (model.files.iter().flat_map(|file| &file.cards))
            .map(|card| {
                (
                    card.rows.start + 1,
                    card.critical,
                    card.entries[0].text.clone(),
                )
            })
            .collect()
    }

    fn session(&self) -> DocumentSession {
        let document = self.platform.shell().active_document().unwrap();
        document.provider.session().unwrap()
    }

    fn text(&self) -> String {
        self.session().text().to_string()
    }

    /// Puts the caret behind the first `before`, as an editor does.
    fn caret(&mut self, before: &str) {
        let text = self.text();
        let at = text.find(before).unwrap() + before.len();
        let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
        let point = TextPoint::new(text[..at].matches('\n').count() + 1, at - line + 1);
        self.session().set_selection(point, at..at);
    }

    fn execute(&mut self, id: &'static str) -> Result<(), CommandError> {
        self.platform.execute(&CommandId::literal(id), None)
    }

    fn lines(&self, file: &str) -> usize {
        fs::read_to_string(self.path(file)).map_or(0, |text| text.lines().count())
    }

    /// The fields in the pane, the selected row, and the text below what is
    /// said about all of them.
    fn pane(&self) -> (Vec<String>, Option<usize>, String) {
        let view = ViewId::literal(VIEW_SUGGESTIONS);
        match self.platform.view_content(&view).unwrap() {
            ViewContent::TableText(table, text) => {
                let rows = table.rows.iter().map(|row| row.cells[0].clone());
                let text = format!("{}\n{}", table.columns[0].title, text.text);
                (rows.collect(), table.selected, text)
            }
            ViewContent::Markdown(MarkdownModel { text, .. }) => {
                (Vec::new(), None, text.to_string())
            }
            other => panic!("{other:?}"),
        }
    }

    fn names(&self) -> Vec<String> {
        let name = |row: String| row.split(':').next().map(str::to_owned);
        self.pane().0.into_iter().filter_map(name).collect()
    }

    /// Lets time pass until `condition` holds.
    fn settle(&mut self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + self.patience;
        while !condition(self) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting until {what}: {:?}",
                self.pane()
            );
            self.platform.wait(Duration::from_millis(20));
            self.platform.pump();
        }
    }

    fn event(&mut self, event: ViewEvent) -> Result<(), CommandError> {
        let pane = ViewTarget::View(ViewId::literal(VIEW_SUGGESTIONS));
        self.platform.view_event(&pane, event)
    }
}

/// What the assistant was asked for, as its source in Output tells.
fn purposes(fixture: &Fixture) -> Vec<String> {
    let view = ViewId::literal(retrowork_assistant::VIEW_REQUESTS);
    let Some(ViewContent::Text(model)) = fixture.platform.view_content(&view) else {
        panic!("the requests are lines of text");
    };
    (model.lines.iter().chain(&model.unfinished))
        .filter(|line| line.text.contains(" · Claude ("))
        .filter_map(|line| line.text.split(" · ").nth(1).map(str::to_owned))
        .collect()
}

#[test]
fn fields_are_proposed_on_a_pause_and_inserted_with_a_key() {
    let mut fixture = Fixture::new("claude", TEXT);
    fixture.caret("struct Order {");
    // The first use of the key shows the pane and leaves the text alone.
    fixture.execute(COMMAND_INSERT).unwrap();
    assert!(fixture.platform.shell().is_view_shown(VIEW_SUGGESTIONS));
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("the model answers", |fixture| {
        fixture.names() == ["customer", "lines"]
    });
    assert_eq!(
        (fixture.lines("started"), fixture.lines("questions")),
        (1, 1)
    );
    let question = fs::read_to_string(fixture.path("questions")).unwrap();
    assert!(question.contains("The struct is `Order`") && question.contains("What a customer"));
    let (_, selected, text) = fixture.pane();
    assert_eq!(selected, Some(0));
    assert!(text.starts_with("Fields for Order\n"), "{text}");
    assert!(
        text.contains("Claude (haiku) proposed fields for `Order`."),
        "{text}"
    );
    assert!(
        text.contains("/// The customer.\npub customer: u64,"),
        "{text}"
    );
    // What the pane is for is not said beside suggestions.
    assert!(!text.contains("This pane tells"), "{text}");
    assert_eq!(fixture.text(), TEXT);

    fixture.execute(COMMAND_INSERT).unwrap();
    let first = "pub struct Order {\n    /// The customer.\n    pub customer: u64,\n}\n";
    assert!(fixture.text().contains(first), "{}", fixture.text());
    // The editor tells where the caret is before the key works again.
    assert!(fixture.execute(COMMAND_INSERT).is_err());
    fixture.caret("customer: u64,");
    fixture.execute(COMMAND_INSERT).unwrap();
    let both = "    pub customer: u64,\n    /// The lines.\n    pub lines: Vec<Line>,\n}\n";
    assert!(fixture.text().contains(both), "{}", fixture.text());
    fixture.caret("lines: Vec<Line>,");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("nothing is left", |fixture| fixture.names().is_empty());
    assert!(fixture.execute(COMMAND_INSERT).is_err());
    // The same struct is no new question, unless the user asks again.
    assert_eq!(fixture.lines("started"), 1);
    assert_eq!(purposes(&fixture), ["Fields for a struct"]);
    fixture.answer(&[("state", "State")]);
    fixture.follow("Propose others");
    fixture.settle("another answer", |fixture| fixture.names() == ["state"]);
    fixture.event(ViewEvent::RowActivate(0)).unwrap();
    assert!(
        fixture.text().contains("pub state: State,\n}\n"),
        "{}",
        fixture.text()
    );
}

#[test]
fn nothing_is_asked_while_the_pane_is_hidden_or_nobody_was_chosen() {
    let mut fixture = Fixture::new("none", TEXT);
    fixture.execute(COMMAND_SHOW).unwrap();
    let (_, _, idle) = fixture.pane();
    assert!(
        idle.starts_with(
            "Nothing to suggest here: the caret is in no struct value, `match` or `impl` of a trait.\n"
        ),
        "{idle}"
    );
    assert!(idle.contains("the arms of a `match`") && idle.contains("to Anthropic"));
    fixture.caret("struct Order {");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("the struct is seen", |fixture| {
        fixture.pane().2.contains("Use Claude")
    });
    std::thread::sleep(Duration::from_millis(1200));
    fixture.execute(COMMAND_SHOW).unwrap();
    assert_eq!(fixture.lines("started"), 0);
    fixture.follow("Use Claude");
    fixture.settle("the model answers", |fixture| {
        fixture.names() == ["customer", "lines"]
    });
}

#[test]
fn nothing_is_told_of_a_hidden_file() {
    let mut fixture = Fixture::new("claude", TEXT);
    fs::create_dir(fixture.path(".secret")).unwrap();
    fixture.open(".secret/order.rs", &format!("{TEXT}{FUNCTIONS}"));
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("struct Order {");
    fixture.wait(Duration::from_millis(1200));
    fixture.go("let mut sum");
    let refused = fixture.execute(COMMAND_CHECK).unwrap_err();
    assert!(refused.to_string().contains("no hidden files"), "{refused}");
    assert_eq!(fixture.lines("started"), 0);
}

#[test]
fn fields_in_use_come_before_what_a_model_proposes() {
    let mut fixture = Fixture::new("none", TEXT);
    let missing = |field: &str, line| Diagnostic {
        start: TextPoint::new(line, 1),
        end: TextPoint::new(line, 2),
        severity: Severity::Error,
        message: format!("no field `{field}` on type `&Order`"),
        source: "rustc".into(),
        details: Default::default(),
    };
    fixture.caret("struct Order {");
    fixture.execute(COMMAND_SHOW).unwrap();
    let session = fixture.session();
    session.set_diagnostics(vec![missing("total", 5), missing("total", 6)]);
    fixture.settle("the use is seen", |fixture| fixture.names() == ["total"]);
    let (rows, _, text) = fixture.pane();
    assert_eq!(rows, ["total"]);
    assert!(text.contains(&markdown_text("order.rs:5")), "{text}");
    // The caret goes to the missing type.
    fixture.execute(COMMAND_INSERT).unwrap();
    assert!(
        fixture.text().contains("{\n    pub total: ,\n}"),
        "{}",
        fixture.text()
    );
    assert_eq!(session.replacement_cursor(), Some(TextPoint::new(3, 16)));
}

#[test]
fn a_value_gets_the_fields_that_it_lacks() {
    let text = "\
/// What a customer sends.
pub struct Order {
    /// Who pays.
    pub customer: String,
    pub count: u32,
    /// What they *said*.
    pub note: Option<String>,
}

pub fn first(count: u32) -> Order {
    Order {}
}
";
    let mut fixture = Fixture::analyzed("none", text);
    fixture.caret("    Order {");
    fixture.execute(COMMAND_SHOW).unwrap();
    // The first answer can come before the server has read the standard
    // library. The documentation arrives after the names and the types.
    let expected = ["customer: String", "count: u32", "note: Option<String>"];
    fixture.settle("rust-analyzer knows the fields", |fixture| {
        let (rows, _, text) = fixture.pane();
        rows == expected && text.contains("Who pays.")
    });
    let (_, selected, shown) = fixture.pane();
    assert_eq!(selected, Some(0));
    assert!(shown.starts_with("Missing in Order\n"), "{shown}");
    assert!(shown.contains("customer: String::new()"), "{shown}");
    assert!(!shown.contains("Claude"), "{shown}");

    // The value is selected, so that typing replaces it.
    fixture.execute(COMMAND_INSERT).unwrap();
    let code = fixture.text();
    assert!(
        code.contains("    Order { customer: String::new() }\n"),
        "{code}"
    );
    let start = code.find("String::new()").unwrap();
    let session = fixture.session();
    assert_eq!(
        session.replacement_blanks().concat().first(),
        Some(&(start..start + "String::new()".len()))
    );
    // A variable that fits is taken.
    fixture.caret("customer: String::new()");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("one is there", |fixture| {
        fixture.names() == ["count", "note"]
    });
    fixture.execute(COMMAND_INSERT).unwrap();
    let code = fixture.text();
    assert!(
        code.contains("Order { customer: String::new(), count }\n"),
        "{code}"
    );

    // A model finds a better value with what is known of the field.
    fixture.answer(&[("note", "")]);
    fixture.caret("::new(), count");
    fixture
        .event(ViewEvent::OpenLink("assistant:claude".into()))
        .unwrap();
    fixture.settle("the model answers", |fixture| {
        fixture.pane().2.contains("note: default()")
    });
    let question = fs::read_to_string(fixture.path("questions")).unwrap();
    let lacked = r"It lacks these fields:\n```rust\n/// What they *said*.\nnote: Option<String>,\n";
    assert!(question.contains(lacked), "{question}");
    fixture.execute(COMMAND_INSERT).unwrap();
    let code = fixture.text();
    assert!(code.contains("count, note: default() }\n"), "{code}");
    fixture.caret("note: default()");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("nothing is missing", |fixture| {
        fixture
            .pane()
            .2
            .starts_with("Nothing is missing in `Order`.")
    });
    // A field that is taken out is missing again.
    let code = code.replace(", count, note", ", note");
    fixture.session().edit(code.as_str().into());
    fixture.caret("note: default()");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("one is gone", |fixture| fixture.names() == ["count"]);
}

#[test]
fn a_match_and_an_impl_get_what_they_lack() {
    let text = "\
/// What can be drawn.
pub enum Shape {
    /// It has no corners.
    Circle { radius: f32 },
    Square(f32),
    Point,
}

pub trait Measure {
    type Unit;
    /// How large it is.
    fn size(&self) -> f32;
    fn is_empty(&self) -> bool {
        false
    }
}

impl Measure for Shape {}

pub fn corners(shape: &Shape) -> u32 {
    match shape {
        Shape::Square(_) => 4,
    }
}
";
    let mut fixture = Fixture::analyzed("none", text);
    fixture.caret("=> 4,");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("rust-analyzer knows the arms", |fixture| {
        let (rows, _, text) = fixture.pane();
        rows == ["Shape::Circle { radius }", "Shape::Point"] && text.contains("no corners")
    });
    let (_, _, shown) = fixture.pane();
    assert!(shown.starts_with("Missing in match shape\n"), "{shown}");
    fixture.execute(COMMAND_INSERT).unwrap();
    let code = fixture.text();
    let arm =
        "        Shape::Square(_) => 4,\n        Shape::Circle { radius } => todo!(),\n    }\n";
    assert!(code.contains(arm), "{code}");
    let start = code.find("todo!()").unwrap();
    assert_eq!(
        fixture.session().replacement_blanks().concat().first(),
        Some(&(start..start + "todo!()".len()))
    );
    // The last one is listed, too.
    fixture.go("Shape::Circle { radius } => todo!(),");
    fixture.settle("one arm is left", |fixture| {
        fixture.pane().0 == ["Shape::Point"]
    });
    // A pattern that covers the others leaves nothing to add.
    fixture.retype("Shape::Circle { radius }", "_");
    fixture.settle("nothing is missing", |fixture| fixture.names().is_empty());

    fixture.go("for Shape {");
    fixture.settle("rust-analyzer knows the items", |fixture| {
        let (rows, _, text) = fixture.pane();
        rows == ["type Unit", "fn size(&self) -> f32"] && text.contains("impl Measure for Shape")
    });
    fixture.event(ViewEvent::RowSelect(1)).unwrap();
    fixture.settle("the selected one is described", |fixture| {
        fixture.pane().2.contains("How large it is.")
    });
    fixture.execute(COMMAND_INSERT).unwrap();
    let code = fixture.text();
    let size = "for Shape {\n    fn size(&self) -> f32 {\n        todo!()\n    }\n}\n";
    assert!(code.contains(size), "{code}");
    fixture.go("fn size(&self) -> f32 {\n        todo!()\n    }");
    fixture.settle("one is there", |fixture| fixture.names() == ["type Unit"]);
    // An `impl` that lacks nothing is not taken for no `impl` at all.
    fixture.execute(COMMAND_INSERT).unwrap();
    fixture.go("type Unit = ");
    fixture.settle("nothing is missing", |fixture| {
        let why = "Nothing is missing in `impl Measure for Shape`.";
        fixture.pane().2.starts_with(why)
    });
    // A model helps with functions here, so it can still be chosen.
    let (_, _, text) = fixture.pane();
    assert!(text.contains("[Use Claude]("), "{text}");
}

const FUNCTIONS: &str = "\
fn total(prices: &[u32]) -> u32 {
    let mut sum = 0;
    for price in prices {
        sum += price;
    }
    sum
}

fn highest(prices: &[u32]) -> u32 {
    let known = prices.iter().copied().max();
    known.unwrap_or_default().min(99)
}
";

/// More than the time until a function counts as left.
const LEFT: Duration = Duration::from_millis(2600);

#[test]
fn a_changed_function_is_read_once_the_caret_has_left_it() {
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    fixture.remark(&[("        sum += price;", "It can `overflow`.", false)]);
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("let mut sum");
    fixture.settle("the function is known", |fixture| {
        fixture.pane().2.contains("[Check `total` now]")
    });
    fixture.go("fn highest");
    fixture.wait(LEFT);
    // Nothing is asked while the caret is there, or if the code is the same.
    fixture.retype("let mut sum = 0;", "let mut sum = 0; // None");
    fixture.go("let known");
    fixture.wait(LEFT);
    fixture.retype("let mut sum = 0;", "let mut sum = 1;");
    fixture.wait(LEFT);
    assert_eq!(fixture.questions(), [""; 0]);
    fixture.go("let known");
    fixture.settle("the remark is there", |fixture| {
        fixture.pane().2.contains("It can `overflow`.")
    });
    let (_, _, text) = fixture.pane();
    assert!(
        text.starts_with(
            "Claude (sonnet) read `total` and found 1 thing that you may have overlooked.\n"
        ),
        "{text}"
    );
    let question = &fixture.questions()[0];
    assert!(question.contains("The function is `total`") && question.contains("let mut sum = 1;"));

    // The remark leads to its line, also after lines were added above it.
    fixture.retype("let mut sum = 1;", "let mut sum = 1;\n\n");
    fixture.settle("the line is followed", |fixture| {
        fixture.pane().2.contains("order\\.rs:6")
    });
    fixture.follow("`total` in order\\.rs:6");
    fixture.platform.flush_requests().unwrap();
    assert_eq!(fixture.shown_place(), Some(TextPoint::new(6, 1)));
    let pane = ViewId::literal(VIEW_SUGGESTIONS);
    fixture.platform.shell_mut().close_view_tab(&pane);
    fixture.retype("let mut sum = 1;", "\n    let mut sum = 1;");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("the line is found again", |fixture| {
        fixture.pane().2.contains("order\\.rs:7")
    });
    fixture.follow("Make it a comment");
    let (_, _, text) = fixture.pane();
    assert!(!text.contains("overflow"), "{text}");
    // The pane had something to suggest, so it does not say what it is for.
    assert!(text.starts_with("Nothing to suggest here"), "{text}");
    assert!(!text.contains("This pane tells"), "{text}");
    assert_eq!(
        fixture.comments(),
        [(7, false, "It can `overflow`.".into())]
    );

    // The model gets to know what was said already.
    fixture.remark(&[]);
    fixture.retype("sum += price;", "sum += *price;");
    fixture.go("let known");
    fixture.settle("the function is right", |fixture| {
        fixture
            .pane()
            .2
            .starts_with("Claude (sonnet) read `total` and found nothing that you overlooked.")
    });
    let question = &fixture.questions()[1];
    assert!(
        question.ends_with("Do not repeat them:\n- It can `overflow`.\n"),
        "{question}"
    );
}

/// Functions of a module that others can call.
const TIME: &str = "\
pub struct Duration;

/// Reads a [duration](assistant:claude) such as `1h30m`.
pub fn read_duration(text: &str) -> Option<Duration> {
    None
}

pub fn wait(duration: Duration) {}
";

/// A new function without its body.
const BEGUN: &str = "fn parse_duration(text: &str) -> Option<Duration> {\n}\n";

#[test]
fn similar_functions_are_listed_while_a_new_one_is_begun() {
    let mut fixture = Fixture::in_project("none", "fn main() {\n    run();\n}\n\n// Here.\n");
    fixture.write_functions();
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("run();");
    fixture.wait(Duration::from_millis(400));
    assert!(!fixture.pane().2.contains("Similar"));

    fixture.retype("// Here.\n", BEGUN);
    fixture.go("fn parse_duration");
    fixture.settle("the project was searched", |fixture| {
        fixture.pane().2.contains("Similar in the project")
    });
    let (_, _, text) = fixture.pane();
    let title = "`read_duration(text: &str) -> Option<Duration>`";
    assert!(text.contains(&format!("[{title}](")), "{text}");
    assert!(text.contains(" in time\\.rs:4\n"), "{text}");
    // Nothing in the documentation can be a link of the pane.
    let docs = markdown_text("Reads a [duration](assistant:claude) such as `1h30m`.");
    assert!(text.contains(&docs), "{text}");
    assert!(!text.contains("wait"), "{text}");
    // A model could tell more.
    assert!(text.contains("[Use Claude]("), "{text}");

    // What the new function calls is no news.
    fixture.retype(
        "Option<Duration> {\n}",
        "Option<Duration> {\n    read_duration(text)\n}",
    );
    fixture.settle("the call is seen", |fixture| {
        !fixture.pane().2.contains("Similar")
    });
    fixture.retype("{\n    read_duration(text)\n}", "{\n}");
    fixture.go("fn parse_duration");
    fixture.settle("the call is gone", |fixture| {
        fixture.pane().2.contains("Similar")
    });
    fixture.follow(title);
    fixture.platform.flush_requests().unwrap();
    fixture.settle("the function is open", |fixture| {
        fixture.is_in_front("time.rs")
    });
    assert_eq!(fixture.shown_place(), Some(TextPoint::new(4, 1)));
    assert_eq!(fixture.questions(), Vec::<String>::new());
}

#[test]
fn a_model_tells_which_function_does_the_same() {
    let mut fixture = Fixture::in_project("claude", "// Here.\n");
    fixture.write_functions();
    let say = |fixture: &Fixture, project: &[(usize, &str)], rust: &[(&str, &str)]| {
        let project = project
            .iter()
            .map(|(number, how)| serde_json::json!({ "number": number, "how": how }));
        let rust = rust
            .iter()
            .map(|(path, how)| serde_json::json!({ "path": path, "how": how }));
        let answer = serde_json::json!({
            "project": project.collect::<Vec<_>>(),
            "standard_library": rust.collect::<Vec<_>>(),
        });
        fixture.say("same", answer);
    };
    say(&fixture, &[(1, "It *reads* the same.")], &[]);
    fixture.execute(COMMAND_SHOW).unwrap();
    // Without a body, the signature is not finished.
    fixture.retype(
        "// Here.\n",
        "/// How long it takes.\nfn parse_duration(text: &str) -> Option<Duration>",
    );
    fixture.settle("the project was searched", |fixture| {
        fixture.pane().2.contains("Similar in the project")
    });
    fixture.wait(Duration::from_millis(1300));
    fixture.retype("Option<Duration>", "Option<Duration> {\n}");
    fixture.settle("the model answers", |fixture| {
        fixture.pane().2.contains("has this already")
    });
    assert_eq!(
        purposes(&fixture),
        ["Search for a function that does the same"]
    );
    let questions = fixture.questions();
    let [question] = &questions[..] else {
        panic!("{questions:?}");
    };
    assert!(
        question.contains("```rust\n/// How long it takes.\nfn parse_duration(text: &str) -> Option<Duration>\n```"),
        "{question}"
    );
    assert!(
        question.contains("\n1. fn read_duration(text: &str) -> Option<Duration> // Reads a [duration](assistant:claude) such as `1h30m`.\n"),
        "{question}"
    );
    let (_, _, text) = fixture.pane();
    assert!(
        text.contains("**The project has this already**, says Claude (haiku)\n\n[`read_duration("),
        "{text}"
    );
    let how = markdown_text("It *reads* the same.");
    assert!(text.contains(&format!("\n\n{how}\n")), "{text}");
    assert!(!text.contains("Similar"), "{text}");

    // The answer stays while the body is written, until it is not wanted.
    fixture.retype("Option<Duration> {\n}", "Option<Duration> {\n    None\n}");
    fixture.wait(Duration::from_millis(1300));
    assert!(fixture.pane().2.contains("has this already"));
    fixture.follow("Write it anyway");
    assert!(!fixture.pane().2.contains("has this already"));

    say(
        &fixture,
        &[],
        &[("str::split_once", "It splits at the first one.")],
    );
    fixture.retype(
        "/// How long",
        "fn cut(text: &str, at: char) -> Option<(&str, &str)> {}\n\n/// How long",
    );
    fixture.go("Option<(&str, &str)> {");
    fixture.settle("the model knows Rust", |fixture| {
        let link = "**Rust has this already**, says Claude (haiku)\n\n\
                    [`str::split_once`](https://doc.rust-lang.org/std/?search=str::split_once)\n\n\
                    It splits at the first one\\.\n";
        fixture.pane().2.contains(link)
    });
    fixture.wait(Duration::from_millis(1300));
    assert_eq!(fixture.questions().len(), 2);

    // Another signature is another question, but not for ever.
    say(&fixture, &[], &[]);
    for (count, ty) in [(3, "u8"), (4, "u16"), (4, "u32")] {
        let before = fixture.text();
        let start = before.find("at: ").unwrap() + 4;
        let end = start + before[start..].find(')').unwrap();
        let text = [&before[..start], ty, &before[end..]].concat();
        fixture.session().edit(text.as_str().into());
        fixture.go("Option<(&str, &str)> {");
        if fixture.questions().len() < count {
            fixture.settle("the model is asked again", |fixture| {
                fixture.questions().len() == count
            });
        }
        fixture.wait(Duration::from_millis(1300));
    }
}

#[test]
fn a_remark_goes_along_with_a_renamed_file() {
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    fixture.remark(&[("        sum += price;", "It can `overflow`.", false)]);
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("let mut sum");
    fixture.retype("let mut sum = 0;", "let mut sum = 1;");
    fixture.go("let known");
    fixture.settle("the remark is there", |fixture| {
        fixture.pane().2.contains("order\\.rs:")
    });
    let (old, new) = (fixture.path("order.rs"), fixture.path("bill.rs"));
    fs::rename(&old, &new).unwrap();
    (fixture.platform.shell_mut()).files_moved(vec![(old, new)]);
    fixture.settle("the remark names the new file", |fixture| {
        fixture.pane().2.contains("bill\\.rs:")
    });
}

#[test]
fn only_what_the_user_types_is_read_by_itself() {
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    fixture.remark(&[("known.unwrap_or_default().min(99)", "Why 99?", false)]);
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("let mut sum");
    fixture.wait(Duration::from_millis(500));
    // A formatter or another program changes a function elsewhere.
    let text = fixture.text().replace("99", "90");
    fixture.session().edit(text.as_str().into());
    fixture.go("let mut sum");
    fixture.wait(LEFT);
    // Code with mistakes that the compiler finds is not read, and neither is
    // what is to be done.
    fixture.retype("sum += price;", "sum += todo!();");
    fixture.go("let known");
    fixture.wait(LEFT);
    let session = fixture.session();
    session.set_diagnostics(vec![Diagnostic {
        start: TextPoint::new(4, 9),
        end: TextPoint::new(4, 12),
        severity: Severity::Error,
        message: "mismatched types".into(),
        source: "rustc".into(),
        details: Default::default(),
    }]);
    fixture.retype("sum += todo!();", "sum += \"\";");
    fixture.go("let known");
    fixture.wait(LEFT);
    // The user can have any function read.
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("the remark is there", |fixture| {
        fixture.pane().2.contains("Why 99?")
    });
    assert!(fixture.questions()[0].contains("The function is `highest`"));
    // The line is not in the function, so its name stands for it.
    assert!(fixture.pane().2.contains("order\\.rs:9"));
    fixture.follow("Dismiss");
    assert!(!fixture.pane().2.contains("Why 99?"));
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("it is asked again", |fixture| {
        fixture.questions().len() == 2
    });
    assert!(fixture.questions()[1].contains("Do not repeat them:\n- Why 99?"));
}

#[test]
fn a_critical_remark_is_checked_before_it_becomes_a_comment() {
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    fixture.remark(&[("sum += price;", "It loses money.", true)]);
    let check = |holds: bool, remark: &str| serde_json::json!({ "holds": holds, "remark": remark });
    fixture.say("checked", check(true, "It loses **all** money."));
    fixture.go("let mut sum");
    fixture.wait(Duration::from_millis(500));
    // With the pane hidden, nothing is read until the user wants it.
    fixture.retype("let mut sum = 0;", "let mut sum = 1;");
    fixture.go("let known");
    fixture.wait(LEFT);
    fixture.execute(COMMAND_CRITICAL).unwrap();
    fixture.settle("the setting is read", |fixture| {
        let critical = CommandId::literal(COMMAND_CRITICAL);
        fixture.platform.command_checked(&critical) == Some(true)
    });
    fixture.go("let mut sum");
    fixture.wait(Duration::from_millis(500));
    fixture.retype("let mut sum = 1;", "let mut sum = 2;");
    fixture.go("let known");
    fixture.settle("the comment is there", |fixture| {
        fixture.comments().len() == 1
    });
    assert_eq!(
        fixture.comments(),
        [(4, true, "It loses **all** money.".into())]
    );
    assert!(!fixture.platform.shell().is_view_shown(VIEW_SUGGESTIONS));
    let status = fixture.platform.shell().status();
    assert_eq!(
        status,
        "Claude commented on a critical mistake in order.rs:4"
    );
    let questions = fixture.questions();
    assert!(questions[1].contains("The function is `total` in `order.rs`"));
    assert!(
        questions[1].contains("on disk it is older") && questions[1].contains("It loses money.")
    );
    let both = ["Check of a function", "Check of a remark"];
    assert_eq!(purposes(&fixture), both);

    // A claim that does not hold is not told.
    fixture.say("checked", check(false, ""));
    fixture.retype("let mut sum = 2;", "let mut sum = 3;");
    fixture.go("let known");
    fixture.settle("the claim is checked", |fixture| {
        fixture.questions().len() == 4
    });
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("the claim is dropped", |fixture| {
        fixture
            .pane()
            .2
            .starts_with("Claude (sonnet) read `total` and found nothing that you overlooked.")
    });
    assert_eq!(fixture.comments().len(), 1);

    // Without the setting it is told in the pane.
    fixture.follow("Stop that");
    fixture.settle("the setting is read", |fixture| {
        fixture.pane().2.contains("[Turn that on]")
    });
    fixture.say("checked", check(true, "It loses money."));
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.go("let mut sum");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("it is in the pane", |fixture| {
        fixture
            .pane()
            .2
            .contains("**Critical** · [`total` in order\\.rs:4]")
    });
    assert_eq!(fixture.comments().len(), 1);
}

#[test]
fn after_a_failure_nothing_is_asked_until_the_user_goes_on() {
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    // There is no answer yet, so the program ends without one.
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("let mut sum");
    fixture.wait(Duration::from_millis(500));
    fixture.retype("let mut sum = 0;", "let mut sum = 1;");
    fixture.go("let known");
    fixture.settle("the failure is told", |fixture| {
        fixture
            .pane()
            .2
            .starts_with("Claude (sonnet) gave no answer about `total`.")
    });
    fixture.retype("let known =", "let known: Option<u32> =");
    fixture.go(".min(99)\n}\n");
    fixture.wait(LEFT);
    fixture.remark(&[("sum", "It is wrong.", false)]);
    fixture.follow("Go on");
    fixture.settle("both are read", |fixture| {
        fixture.pane().2.matches("It is wrong.").count() == 2
    });
    assert_eq!(fixture.questions().len(), 3);

    // What the user stops is not asked again by itself.
    let slow = fs::read_to_string(fixture.path("claude")).unwrap() + "sleep 60\n";
    write_script(&fixture.path("claude"), &slow);
    fs::write(fixture.path("remarks"), "").unwrap();
    fixture.retype("let mut sum = 1;", "let mut sum = 2;");
    fixture.go("let known");
    fixture.settle("the question", |fixture| fixture.questions().len() == 4);
    fixture.execute(retrowork_assistant::COMMAND_STOP).unwrap();
    let (_, _, text) = fixture.pane();
    assert!(text.contains("You stopped this"), "{text}");
    fixture.follow("Go on");
    fixture.wait(LEFT);
}

#[test]
fn a_stopped_check_of_a_critical_remark_is_told() {
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    fixture.remark(&[("sum += price;", "It loses money.", true)]);
    // The question about the remark gets no answer.
    let slow = fs::read_to_string(fixture.path("claude")).unwrap();
    let slow = slow.replace("cat checked", "sleep 60");
    write_script(&fixture.path("claude"), &slow);
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.go("let mut sum");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("the check", |fixture| fixture.questions().len() == 2);
    fixture.execute(retrowork_assistant::COMMAND_STOP).unwrap();
    let (_, _, text) = fixture.pane();
    let told = "Claude (sonnet) did not finish checking a remark on `total` that it called \
                critical, so that remark may be wrong.\n\nYou stopped this\n";
    assert!(text.starts_with(told), "{text}");
    assert!(text.contains("It loses money."), "{text}");
}

#[test]
fn what_the_pane_is_for_stays_away_after_a_restart() {
    let mut fixture = Fixture::new("claude", TEXT);
    fixture.caret("fn main");
    fixture.execute(COMMAND_SHOW).unwrap();
    assert!(fixture.pane().2.contains("This pane tells"));
    fixture.caret("struct Order {");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("the model answers", |fixture| !fixture.names().is_empty());
    fixture.restart();
    fixture.go("fn main");
    let (_, _, text) = fixture.pane();
    assert!(text.starts_with("Nothing to suggest here"), "{text}");
    assert!(!text.contains("This pane tells"), "{text}");
}

#[test]
fn what_came_of_asking_about_a_new_function_is_said() {
    let mut fixture = Fixture::in_project("claude", "// Here.\n");
    let answer = serde_json::json!({ "project": [], "standard_library": [] });
    fixture.say("same", answer);
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.retype("// Here.\n", "fn parse_duration(text: &str) {\n}\n");
    fixture.go("fn parse_duration");
    fixture.settle("the model found nothing", |fixture| {
        fixture.pane().2.starts_with(
            "Claude (haiku) looked for a function that does what `parse_duration` does and \
             found none.\n",
        )
    });
    // Without an answer, the program ends without one.
    fs::remove_file(fixture.path("same")).unwrap();
    fixture.retype(
        "fn parse_duration",
        "fn read_date(text: &str) {\n}\n\nfn parse_duration",
    );
    fixture.go("fn read_date(text: &str) {");
    fixture.settle("the failure is told", |fixture| {
        fixture.pane().2.starts_with(
            "Claude (haiku) gave no answer about whether `read_date` is there already.\n",
        )
    });
}
