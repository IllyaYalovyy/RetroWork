//! The Suggestions module through the platform's public API, with the real
//! rust-analyzer and a script in the place of the program that asks a model.

use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use retrowork_assistant::AssistantModule;
use retrowork_comments::{
    COMMAND_SHOW as COMMAND_SHOW_COMMENTS, COMMAND_UNASKED, CommentsModule, VIEW_COMMENTS,
    pane::{Card, PaneEvent, PaneModel},
};
use retrowork_editor::{COMMAND_SAVE, DOCUMENT_SOURCE, EditorModule};
use retrowork_language_server::LanguageServerModule;
use retrowork_platform::{
    CommandError, CommandId, DocumentKind, GutterClick, MarkdownModel, NativeValue, Platform,
    PlatformBuilder, Severity, TextPoint, ViewContent, ViewEvent, ViewId, ViewTarget,
    core::COMMAND_TOGGLE_LEFT_DOCK,
    document_session::{Diagnostic, DocumentSession},
    markdown_text,
    test_support::write_script,
};
use retrowork_projects::{ProjectWorkspace, ProjectsModule};
use retrowork_suggestions::{
    COMMAND_CHECK, COMMAND_INSERT, COMMAND_SHOW, SuggestionsModule, VIEW_SUGGESTIONS,
};
use serde_json::json;

/// Counts the programs and the questions, and answers with a file: `remarks`
/// about a function, `confirmed` about the remarks on one, `holds` about an earlier
/// comment, `same` about a new function, and `answer` about a struct. It confirms no
/// remark that says what Clippy finds.
const PROPOSE: &str = r#"
echo >> started
read -r question
echo "$question" >> questions
case "$question" in
  *"The comment was made on"*) cat holds ;;
  *"The remarks:"*"[clippy::needless_range_loop]"*) cat none ;;
  *"The remarks:"*) cat confirmed ;;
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
    platform: Platform,
    /// Goes after the platform, which writes to it until its end.
    folder: tempfile::TempDir,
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
        fixture.open_project();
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

    /// Opens a Rust file in a project whose code may run, so that Clippy can look at it. The
    /// assistant comments by itself down to `level`.
    fn commented(level: &str, text: &str) -> Self {
        let modules = Platform::builder()
            .module(EditorModule)
            .module(ProjectsModule::default())
            .module(retrowork_cargo::CargoModule)
            .module(LanguageServerModule)
            .module(retrowork_rust::RustModule);
        let mut fixture = Self::with(modules, "claude", text);
        fixture.open_project();
        fixture.execute("projects.allow-code").unwrap();
        fixture.comment_up_to(level);
        fixture.settle("the assistant may comment", |fixture| {
            fixture.pane_of_comments().notice.is_none()
        });
        fixture.go("fn ");
        fixture
    }

    fn open_project(&mut self) {
        let open = CommandId::literal(retrowork_projects::COMMAND_OPEN);
        let folder = json!({ "directory": self.folder.path() });
        self.platform.execute(&open, Some(&folder)).unwrap();
        self.settle("Cargo tells about the project", |fixture| {
            let workspace = fixture.platform.services().get::<ProjectWorkspace>();
            let file = fixture.path("order.rs");
            workspace.unwrap().root_of(&file).is_some()
        });
    }

    /// Chooses how far down the list the assistant comments by itself.
    fn comment_up_to(&mut self, level: &str) {
        let choose = CommandId::literal(COMMAND_UNASKED);
        let args = json!({ "level": level });
        self.platform.execute(&choose, Some(&args)).unwrap();
        self.settle("the setting is read", |fixture| {
            let choices = fixture.platform.command_choices(&choose).unwrap();
            choices.iter().any(|it| it.id == level && it.selected)
        });
    }

    /// Types `new` in the place of `old`, saves that and goes behind `then`.
    fn change(&mut self, old: &str, new: &str, then: &str) {
        self.retype(old, new);
        self.wait(REST);
        self.go(then);
        self.save();
    }

    fn save(&mut self) {
        self.execute(COMMAND_SAVE).unwrap();
        self.settle("the file is saved", |fixture| {
            !fixture.session().status().dirty
        });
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
        fs::write(self.path(name), text).unwrap();
        self.show(name);
    }

    /// Opens a file that exists.
    fn show(&mut self, name: &str) {
        let path = self.path(name);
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
                json!({
                    "name": name,
                    "type": ty,
                    "doc": format!("The {name}."),
                    "value": "default()",
                })
            })
            .collect();
        self.say("answer", json!({ "fields": fields }));
    }

    /// Sets what is said about functions from now on: a line, the topic, the remark on it,
    /// and whether it is critical. All of that is confirmed.
    fn remark(&self, remarks: &[(&str, &str, &str, bool)]) {
        let (remarks, confirmed): (Vec<_>, Vec<_>) = (remarks.iter().enumerate())
            .map(|(index, (line, topic, remark, critical))| {
                let confirmed = json!({
                    "number": index + 1,
                    "remark": format!("Yes: {remark}"),
                    "critical": critical,
                });
                let remark = json!({
                    "line": line, "topic": topic, "remark": remark, "critical": critical,
                });
                (remark, confirmed)
            })
            .unzip();
        self.say("remarks", json!({ "remarks": remarks }));
        self.say("confirmed", json!({ "confirmed": confirmed }));
        self.say("none", json!({ "confirmed": [] }));
    }

    fn say(&self, file: &str, answer: serde_json::Value) {
        let outcome = json!({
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

    fn pane_of_comments(&self) -> PaneModel {
        let view = ViewId::literal(VIEW_COMMENTS);
        let Some(ViewContent::Native(model)) = self.platform.view_content(&view) else {
            panic!("the comments have a pane of their own");
        };
        model.get::<PaneModel>().unwrap().clone()
    }

    /// The open comments on the file.
    fn cards(&self) -> Vec<Card> {
        let files = self.pane_of_comments().files;
        files.iter().flat_map(|file| file.cards.clone()).collect()
    }

    /// The line of each open comment, its topic and its text.
    fn comments(&self) -> Vec<(usize, &'static str, String)> {
        let topic = |card: &Card| card.topic.map_or("", |topic| topic.name());
        (self.cards().iter())
            .map(|card| {
                (
                    card.rows.start + 1,
                    topic(card),
                    card.entries[0].text.clone(),
                )
            })
            .collect()
    }

    /// Does what the user asks for in the pane of the comments.
    fn ask_comments(&mut self, event: PaneEvent) {
        let pane = ViewTarget::View(ViewId::literal(VIEW_COMMENTS));
        let event = ViewEvent::Native(NativeValue::new(event));
        self.platform.view_event(&pane, event).unwrap();
    }

    /// Clicks the mark beside a line with a comment.
    fn click_mark(&mut self, line: usize) {
        let document = self.platform.shell().active_document().unwrap().id;
        let click = GutterClick {
            document,
            line,
            revision: self.session().revision(),
        };
        let show = CommandId::literal(COMMAND_SHOW_COMMENTS);
        let click = serde_json::to_value(click).unwrap();
        self.platform.execute(&show, Some(&click)).unwrap();
    }

    /// What the icon of the assistant shows beside it.
    fn unread(&self) -> String {
        let shell = self.platform.shell();
        let mut entries = self.platform.contributions().status_entries(shell);
        let icon = entries.find(|(id, ..)| *id == Some("status.assistant"));
        icon.unwrap().1.parts[0].text.clone()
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

/// More than the time until the text is looked at.
const REST: Duration = Duration::from_millis(400);
/// More than the time until a function counts as left, and Clippy has seen it.
const LEFT: Duration = Duration::from_millis(3500);

/// Eight functions that differ in a number.
fn numbered() -> String {
    let function = |n: usize| {
        format!(
            "/// Adds.\n#[must_use]\npub const fn add_{n}(price: u32, tax: u32) -> u32 {{\n    let sum = price + tax;\n    \
             sum.saturating_add({n})\n}}\n\n"
        )
    };
    let functions: String = (1..=8).map(function).collect();
    format!("//! Prices.\n\n{functions}/// Ends.\npub struct End;\n")
}

/// Changes the function with this number in the text of [`numbered`].
fn change_number(fixture: &mut Fixture, n: usize) {
    let (old, new) = (format!("add({n})"), format!("add({n}{n})"));
    fixture.retype(&old, &new);
    fixture.wait(REST);
    fixture.go("pub struct End");
}

/// The line of the sum in the function with this number.
fn line_of(n: usize) -> usize {
    7 * n - 1
}

#[test]
fn each_step_of_the_choice_has_its_own_remarks() {
    let mut fixture = Fixture::commented("critical-mistakes", &numbered());
    // The topic of the step, and one that comes further down.
    let steps = [
        ("critical-mistakes", ("mistake", true), ("mistake", false)),
        ("mistakes", ("mistake", false), ("concurrency", false)),
        (
            "concurrency-and-performance",
            ("performance", false),
            ("naming", false),
        ),
        (
            "names-and-structure",
            ("structure", false),
            ("idiom", false),
        ),
        ("idiom", ("idiom", false), ("nitpick", false)),
        ("nitpicks", ("nitpick", false), ("requested", false)),
    ];
    for (index, (level, (topic, critical), (beyond, _))) in steps.into_iter().enumerate() {
        let n = index + 1;
        fixture.comment_up_to(level);
        let line = "let sum = price + tax;";
        fixture.remark(&[
            (line, topic, "At the step.", critical),
            (line, beyond, "Beyond it.", false),
        ]);
        change_number(&mut fixture, n);
        fixture.save();
        fixture.settle("the comment is there", |fixture| {
            !fixture.comments().is_empty()
        });
        let text = "Yes: At the step.".to_owned();
        assert_eq!(fixture.comments(), [(line_of(n), topic, text)], "{level}");
        assert_eq!(fixture.cards()[0].critical, critical);
        let news = "Claude commented on a critical mistake in order.rs:6";
        assert_eq!(fixture.platform.shell().status() == news, critical);
        let questions = fixture.questions();
        let [.., read, confirm] = &questions[..] else {
            panic!("two questions")
        };
        assert!(read.contains(&format!("The function is `add_{n}`")));
        assert!(
            confirm.contains("At the step.") && !confirm.contains("Beyond it."),
            "{confirm}"
        );
        assert!(
            confirm.contains("report nothing on this function"),
            "{confirm}"
        );
        assert_eq!(fixture.unread(), "1");
        fixture.click_mark(line_of(n));
        assert_eq!(fixture.unread(), "");
        let id = fixture.cards()[0].id.clone();
        fixture.ask_comments(PaneEvent::Resolve(id, true));
    }
    let read = "Check of a function";
    assert_eq!(purposes(&fixture)[..2], [read, "Check of remarks"]);
    let view = ViewId::literal(retrowork_assistant::VIEW_REQUESTS);
    let Some(ViewContent::Text(requests)) = fixture.platform.view_content(&view) else {
        panic!("the requests are lines of text");
    };
    let is_by = |line: &str, purpose: &str, model: &str| {
        line.contains(&format!("· {purpose} · Claude ({model}) ·"))
    };
    let mut lines = requests.lines.iter();
    assert!(lines.any(|line| is_by(&line.text, read, "haiku")));
    assert!(lines.any(|line| is_by(&line.text, "Check of remarks", "sonnet")));

    fixture.comment_up_to("off");
    change_number(&mut fixture, 7);
    fixture.save();
    fixture.wait(LEFT);
}

#[test]
fn what_clippy_finds_is_no_comment() {
    // The project does not want to hear of it, but it is still nothing for a comment.
    let text = "\
//! Prices.

/// Adds.
#[allow(clippy::needless_range_loop)]
pub fn total(prices: &[u32]) -> u32 {
    let mut sum = 0;
    for index in 0..prices.len() {
        sum += prices[index];
    }
    sum
}

/// Ends.
pub struct End;
";
    let mut fixture = Fixture::commented("idiom", text);
    let line = "for index in 0..prices.len() {";
    fixture.remark(&[(line, "idiom", "Go through the prices.", false)]);
    fixture.change("let mut sum = 0;", "let mut sum = 1;", "pub struct End");
    fixture.settle("both questions are put", |fixture| {
        fixture.questions().len() == 2
    });
    let question = &fixture.questions()[1];
    let finding = "- `for index in 0..prices.len() {`: the loop variable `index` is only used to \
                   index `prices`";
    assert!(question.contains(finding), "{question}");
    // Groups that are off everywhere count, too.
    assert!(
        question.contains("[clippy::must_use_candidate]"),
        "{question}"
    );
    assert_eq!(question.matches("only used to index").count(), 1);
    fixture.wait(REST);
    assert!(fixture.comments().is_empty());
    let problems = ViewId::literal("projects.problems");
    let Some(ViewContent::TableText(problems, _)) = fixture.platform.view_content(&problems) else {
        panic!("a table of problems");
    };
    assert!(problems.rows.is_empty(), "{:?}", problems.rows);
}

#[test]
fn nothing_more_is_read_while_five_comments_are_unread() {
    let mut fixture = Fixture::commented("nitpicks", &numbered());
    fixture.remark(&[("let sum = price + tax;", "nitpick", "Short.", false)]);
    (1..=7).for_each(|n| change_number(&mut fixture, n));
    fixture.save();
    fixture.settle("five comments", |fixture| fixture.comments().len() == 5);
    fixture.wait(LEFT);
    assert_eq!((fixture.comments().len(), &*fixture.unread()), (5, "5"));
    assert_eq!(fixture.questions().len(), 10);
    let notice = fixture.pane_of_comments().notice.unwrap();
    assert!(notice.starts_with("5 comments are unread."), "{notice}");

    // One is opened from its mark, and one is seen in the pane.
    let line = fixture.comments()[0].0;
    fixture.click_mark(line);
    fixture.go("pub struct End");
    fixture.settle("a sixth comment", |fixture| fixture.comments().len() == 6);
    let unread = fixture
        .cards()
        .into_iter()
        .find(|card| card.unread)
        .unwrap();
    fixture.ask_comments(PaneEvent::Seen(unread.id));
    fixture.settle("the last comment", |fixture| fixture.comments().len() == 7);
    assert_eq!(fixture.unread(), "5");
}

#[test]
fn a_dismissed_remark_does_not_come_back() {
    let mut fixture = Fixture::commented("idiom", &numbered());
    fixture.remark(&[("let sum = price + tax;", "idiom", "Too long.", false)]);
    change_number(&mut fixture, 1);
    fixture.save();
    fixture.settle("the comment is there", |fixture| {
        fixture.comments().len() == 1
    });
    let id = fixture.cards()[0].id.clone();
    fixture.ask_comments(PaneEvent::Dismiss(id));
    assert!(fixture.comments().is_empty());

    // The reader makes the same remark again. Nobody has to confirm that it is unwanted.
    fixture.change("add(11)", "add(12)", "pub struct End");
    fixture.settle("the function is read", |fixture| {
        fixture.questions().len() == 3
    });
    let question = &fixture.questions()[2];
    assert!(
        question.ends_with("Do not repeat them:\n- Yes: Too long.\n"),
        "{question}"
    );
    fixture.wait(LEFT);
    assert!(fixture.comments().is_empty());

    // About other functions it shows what the user does not want.
    change_number(&mut fixture, 2);
    fixture.save();
    fixture.settle("the other one is read", |fixture| {
        fixture.questions().len() == 5
    });
    let question = &fixture.questions()[4];
    assert!(
        question.ends_with("dismissed these remarks:\n- Yes: Too long.\n"),
        "{question}"
    );
}

#[test]
fn a_comment_that_does_not_hold_any_more_is_resolved() {
    let mut fixture = Fixture::commented("idiom", &numbered());
    fixture.remark(&[("let sum = price + tax;", "idiom", "Too long.", false)]);
    for n in [1, 2] {
        change_number(&mut fixture, n);
    }
    fixture.save();
    fixture.settle("both comments are there", |fixture| {
        fixture.comments().len() == 2
    });
    fixture.remark(&[]);

    fixture.say("holds", json!({ "holds": true }));
    fixture.change("add(11)", "add(12)", "pub struct End");
    fixture.settle("it is asked about", |fixture| {
        fixture.questions().len() == 5
    });
    let question = &fixture.questions()[4];
    let comment = "made on this line:\n```rust\nlet sum = price + tax;\n```\nYes: Too long.\n";
    assert!(question.ends_with(comment), "{question}");
    fixture.wait(LEFT);
    assert_eq!(fixture.comments().len(), 2);

    // The line is gone. The function is read again after its comment was resolved.
    fixture.say("holds", json!({ "holds": false }));
    let long = "    let sum = price + tax;\n    sum.saturating_add(12)\n";
    fixture.change(
        long,
        "    price.saturating_add(tax).saturating_add(12).saturating_mul(3)\n",
        "pub struct End",
    );
    fixture.settle("it is read again", |fixture| fixture.questions().len() == 7);
    assert_eq!(fixture.comments().len(), 1);
    fixture.ask_comments(PaneEvent::ShowResolved(true));
    let said = fixture.cards()[0].entries[1].text.clone();
    assert_eq!(
        said,
        "The code has changed, and this does not hold any more."
    );
    fixture.ask_comments(PaneEvent::ShowResolved(false));

    // The other comment goes with its function, and nobody has to be asked.
    let text = fixture.text();
    let start = text
        .find("/// Adds.\n#[must_use]\npub const fn add_2")
        .unwrap();
    let end = text
        .find("/// Adds.\n#[must_use]\npub const fn add_3")
        .unwrap();
    fixture.change(&text[start..end], "", "pub struct End");
    fixture.settle("it is resolved", |fixture| fixture.comments().is_empty());
    assert_eq!(fixture.questions().len(), 7);
}

#[test]
fn a_function_waits_until_it_is_saved_and_its_package_compiles() {
    let mut fixture = Fixture::commented("idiom", &numbered());
    fixture.remark(&[("let sum = price + tax;", "idiom", "Too long.", false)]);
    // The error is in another function.
    fixture.retype("add(2)", "add(\"two\")");
    fixture.wait(REST);
    change_number(&mut fixture, 1);
    fixture.wait(LEFT);
    fixture.save();
    fixture.wait(LEFT);
    // A formatter or another program changes a function, which nobody reads.
    let text = fixture.text().replace("add(3)", "add(33)");
    fixture.session().edit(text.as_str().into());
    fixture.go("pub struct End");
    fixture.wait(REST);
    fixture.change("add(\"two\")", "add(2)", "pub struct End");
    fixture.settle("it is read", |fixture| fixture.comments().len() == 1);
    fixture.wait(LEFT);
    assert_eq!(fixture.comments()[0].0, line_of(1));
    assert_eq!(fixture.questions().len(), 2);
}

#[test]
fn after_a_failure_nothing_is_asked_until_the_user_wants_it() {
    let mut fixture = Fixture::commented("idiom", &numbered());
    // There is no answer yet, so the program ends without one.
    change_number(&mut fixture, 1);
    fixture.save();
    fixture.settle("the failure is told", |fixture| {
        let notice = fixture.pane_of_comments().notice;
        notice.is_some_and(|it| it.contains("There was no answer about add_1"))
    });
    change_number(&mut fixture, 2);
    fixture.save();
    fixture.wait(LEFT);

    // What the user stops is not asked again by itself.
    let slow = fs::read_to_string(fixture.path("claude")).unwrap() + "sleep 60\n";
    write_script(&fixture.path("claude"), &slow);
    fixture.go("fn add_3");
    fixture.execute(COMMAND_CHECK).unwrap();
    assert_eq!(fixture.pane_of_comments().notice, None);
    fixture.settle("the question", |fixture| fixture.questions().len() >= 2);
    fixture.execute(retrowork_assistant::COMMAND_STOP).unwrap();
    let notice = fixture.pane_of_comments().notice.unwrap();
    assert!(notice.ends_with("You stopped this"), "{notice}");
    fixture.wait(LEFT);
}

#[test]
fn a_comment_comes_also_after_the_file_was_closed_or_renamed() {
    let mut fixture = Fixture::commented("idiom", &numbered());
    fixture.remark(&[("let sum = price + tax;", "idiom", "Too long.", false)]);
    let slow = fs::read_to_string(fixture.path("claude")).unwrap();
    let slow = slow.replace("case", "while [ ! -e go ]; do sleep 0.05; done\ncase");
    write_script(&fixture.path("claude"), &slow);
    change_number(&mut fixture, 1);
    fixture.save();
    fixture.settle("the function is read", |fixture| {
        fixture.questions().len() == 1
    });
    fs::write(fixture.path("other.rs"), "").unwrap();
    let (old, new) = (fixture.path("other.rs"), fixture.path("others.rs"));
    fs::rename(&old, &new).unwrap();
    (fixture.platform.shell_mut()).files_moved(vec![(old, new)]);
    fixture
        .execute(retrowork_platform::core::COMMAND_CLOSE_DOCUMENT)
        .unwrap();
    fs::write(fixture.path("go"), "").unwrap();
    fixture.settle("the comment is there", |fixture| fixture.unread() == "1");
    fixture.show("order.rs");
    fixture.settle("it is on its line", |fixture| fixture.comments().len() == 1);
    assert_eq!(fixture.comments()[0].0, line_of(1));
}

#[test]
fn the_user_can_have_any_function_read() {
    // The assistant is not to comment by itself.
    let mut fixture = Fixture::commented("off", FUNCTIONS);
    fixture.remark(&[
        (
            "known.unwrap_or_default().min(99)",
            "mistake",
            "Why 99?",
            false,
        ),
        ("not in it", "mistake", "Elsewhere.", false),
        ("let known", "idiom", "Not asked for.", false),
    ]);
    fixture.go("let known");
    fixture.execute(COMMAND_CHECK).unwrap();
    assert!(fixture.platform.shell().is_view_shown(VIEW_COMMENTS));
    assert_eq!(fixture.platform.shell().status(), "Claude reads highest…");
    fixture.settle("all that holds is there", |fixture| {
        fixture.comments().len() == 2
    });
    // The line is not in the function, so its name stands for it.
    let texts = [(9, "Yes: Elsewhere."), (11, "Yes: Why 99?")];
    let texts = texts.map(|(line, text)| (line, "mistake", text.to_owned()));
    assert_eq!(fixture.comments(), texts);
    // Clippy has looked at it for this, too.
    let finding = "`fn highest(prices: &[u32]) -> u32 {`: function `highest` is never used";
    let question = &fixture.questions()[1];
    assert!(question.contains(finding), "{question}");
    // The user asked for it, so it is nothing that they have to be told of.
    assert_eq!(fixture.unread(), "");

    fixture.remark(&[]);
    fixture.go("let mut sum");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("nothing was found", |fixture| {
        fixture.platform.shell().status() == "Claude read total and has nothing to say about it"
    });
    fs::remove_file(fixture.path("remarks")).unwrap();
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("the failure is told", |fixture| {
        fixture
            .platform
            .shell()
            .status()
            .starts_with("There is no answer about total")
    });
    fixture.go(".min(99)\n}\n");
    assert!(fixture.execute(COMMAND_CHECK).is_err());
}

#[test]
fn nothing_is_read_that_clippy_has_not_looked_at() {
    let mut fixture = Fixture::commented("off", &numbered());
    fixture.remark(&[("let sum = price + tax;", "mistake", "Wrong.", false)]);
    let status = |fixture: &Fixture| fixture.platform.shell().status().to_owned();

    // Clippy sees only what is saved, so the function waits for that.
    fixture.retype("add(1)", "add(11)");
    fixture.execute(COMMAND_CHECK).unwrap();
    let waits = "Claude reads add_1 as soon as you save order.rs";
    assert_eq!(status(&fixture), waits);
    fixture.wait(LEFT);
    fixture.save();
    fixture.settle("the comment is there", |fixture| {
        fixture.comments().len() == 1
    });
    assert_eq!(fixture.comments()[0].0, line_of(1));
    assert!(fixture.questions()[1].contains("report nothing on this function"));

    // A change of another function does not matter.
    fixture.retype("add(11)", "add(\"one\")");
    fixture.go("fn add_2");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("a second comment", |fixture| fixture.comments().len() == 2);

    let refuses = |fixture: &mut Fixture| {
        fixture.settle("the reason is told", |fixture| {
            status(fixture).ends_with("does not compile or leaves the file out")
        });
        assert_eq!(fixture.questions().len(), 4);
    };
    fixture.save();
    fixture.go("fn add_4");
    fixture.execute(COMMAND_CHECK).unwrap();
    refuses(&mut fixture);
    fixture.retype("add(\"one\")", "add(1)");
    fixture.save();
    // No module has this file yet.
    fixture.open("extra.rs", FUNCTIONS);
    fixture.go("let known");
    fixture.execute(COMMAND_CHECK).unwrap();
    refuses(&mut fixture);

    let mut fixture = Fixture::analyzed("claude", FUNCTIONS);
    fixture.open_project();
    fixture.go("let known");
    let refused = format!("{:?}", fixture.execute(COMMAND_CHECK).unwrap_err());
    assert!(
        refused.contains("Allow Project to Run Its Code"),
        "{refused}"
    );
}

#[test]
fn findings_belong_to_their_lines_although_the_user_types_above() {
    let text = "\
//! Prices.

/// Adds.
pub fn total(prices: &[u32]) -> u32 {
    let mut sum = 0;
    for index in 0..prices.len() {
        sum += prices[index];
    }
    sum
}
";
    let mut fixture = Fixture::commented("off", text);
    let build = "\
use std::{fs, path::Path, thread, time::Duration};
fn main() {
    fs::write(\"building\", \"\").unwrap();
    while !Path::new(\"built\").exists() {
        thread::sleep(Duration::from_millis(20));
    }
}
";
    fs::write(fixture.path("build.rs"), build).unwrap();
    fixture.remark(&[("sum += prices[index];", "mistake", "Too large.", false)]);
    fixture.go("let mut sum");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("Clippy runs", |fixture| fixture.path("building").exists());
    fixture.retype("//! Prices.\n", "//! Prices.\n//!\n//! All of them.\n");
    fs::write(fixture.path("built"), "").unwrap();
    fixture.settle("both questions are put", |fixture| {
        fixture.questions().len() == 2
    });
    let question = &fixture.questions()[1];
    let finding = "- `for index in 0..prices.len() {`: the loop variable `index` is only used to \
                   index `prices`";
    assert!(question.contains(finding), "{question}");
}

#[test]
fn a_critical_mistake_is_checked_in_the_project_after_clippy_ran() {
    let mut fixture = Fixture::commented("off", &numbered());
    fixture.remark(&[("let sum = price + tax;", "mistake", "It loses money.", true)]);
    fixture.go("let sum");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.settle("the comment is there", |fixture| {
        fixture.comments().len() == 1
    });
    assert!(fixture.cards()[0].critical);
    let question = &fixture.questions()[1];
    assert!(question.contains("(mistake, critical)"), "{question}");
    assert!(
        question.contains("report nothing on this function"),
        "{question}"
    );
}

#[test]
fn a_check_after_a_save_goes_before_what_the_assistant_wants_to_know() {
    let mut fixture = Fixture::commented("off", &numbered());
    // Clippy runs long enough to be stopped by the save.
    let build = "fn main() { std::thread::sleep(std::time::Duration::from_secs(1)); }";
    fs::write(fixture.path("build.rs"), build).unwrap();
    fixture.remark(&[("let sum = price + tax;", "mistake", "Wrong.", false)]);
    fixture.go("let sum");
    fixture.execute(COMMAND_CHECK).unwrap();
    fixture.retype("//! Prices.", "//! Prices.\n//!\n//! All of them.");
    fixture.save();
    fixture.settle("the comment is there", |fixture| {
        fixture.comments().len() == 1
    });
    assert!(fixture.questions()[1].contains("report nothing on this function"));
}

#[test]
fn the_pane_says_why_the_assistant_does_not_comment() {
    let notice = |fixture: &mut Fixture, part: &str| {
        fixture.settle("the reason is told", |fixture| {
            let notice = fixture.pane_of_comments().notice;
            notice.is_some_and(|notice| notice.contains(part))
        });
    };
    let mut fixture = Fixture::new("claude", FUNCTIONS);
    assert_eq!(fixture.pane_of_comments().notice, None);
    fixture.comment_up_to("idiom");
    notice(&mut fixture, "in no open project. Open its folder.");
    let mut fixture = Fixture::in_project("claude", FUNCTIONS);
    fixture.comment_up_to("idiom");
    notice(&mut fixture, "no tool knows projects such as order.");
    let mut fixture = Fixture::analyzed("claude", FUNCTIONS);
    fixture.open_project();
    fixture.comment_up_to("idiom");
    notice(&mut fixture, "Choose “Allow Project to Run Its Code”.");
    fixture.execute("projects.allow-code").unwrap();
    fixture.settle("nothing is in the way", |fixture| {
        fixture.pane_of_comments().notice.is_none()
    });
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
            .map(|(number, how)| json!({ "number": number, "how": how }));
        let rust = rust
            .iter()
            .map(|(path, how)| json!({ "path": path, "how": how }));
        let answer = json!({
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
    let answer = json!({ "project": [], "standard_library": [] });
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
