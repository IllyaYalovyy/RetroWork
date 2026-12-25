//! The Suggestions module through the platform's public API, with the real
//! rust-analyzer and a script in the place of the program that asks a model.

use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

use retrowork_assistant::AssistantModule;
use retrowork_editor::{DOCUMENT_SOURCE, EditorModule};
use retrowork_language_server::LanguageServerModule;
use retrowork_platform::{
    CommandError, CommandId, DocumentKind, MarkdownModel, Platform, PlatformBuilder, Severity,
    TextPoint, ViewContent, ViewEvent, ViewId, ViewTarget,
    document_session::{Diagnostic, DocumentSession},
    markdown_text,
    test_support::write_script,
};
use retrowork_suggestions::{COMMAND_INSERT, COMMAND_SHOW, SuggestionsModule, VIEW_SUGGESTIONS};

/// Counts the programs and the questions, and proposes two fields.
const PROPOSE: &str = r#"
echo >> started
read -r question
echo "$question" >> questions
cat answer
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
}

impl Fixture {
    /// Opens a Rust file with `text`. The user has chosen `provider`.
    fn new(provider: &str, text: &str) -> Self {
        let plain = Platform::builder()
            .module(EditorModule)
            .module(LanguageServerModule);
        Self::with(plain, provider, text)
    }

    /// Opens a Rust file in a package that rust-analyzer reads.
    fn analyzed(provider: &str, text: &str) -> Self {
        let modules = Platform::builder()
            .module(EditorModule)
            .module(retrowork_projects::ProjectsModule::default())
            .module(retrowork_cargo::CargoModule)
            .module(LanguageServerModule)
            .module(retrowork_rust::RustModule);
        Self::with(modules, provider, text)
    }

    fn with(modules: PlatformBuilder, provider: &str, text: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let start = format!("cd {}\n{PROPOSE}", folder.path().display());
        write_script(&path("claude"), &start);
        let settings = format!(
            "[assistant]\nprogram = {:?}\nprovider = {provider:?}\n",
            path("claude")
        );
        fs::write(path("settings.toml"), settings).unwrap();
        fs::write(path("order.rs"), text).unwrap();
        let manifest =
            "[package]\nname = \"order\"\nedition = \"2024\"\n\n[lib]\npath = \"order.rs\"\n";
        fs::write(path("Cargo.toml"), manifest).unwrap();
        let mut platform = modules
            .user_settings(path("settings.toml"))
            .module(AssistantModule)
            .module(SuggestionsModule)
            .build();
        assert!(platform.modules().iter().all(|module| module.is_active()));
        let source = path("order.rs");
        (platform.shell_mut()).open_document(
            DocumentKind::literal(DOCUMENT_SOURCE),
            source.to_str().unwrap(),
        );
        platform.flush_requests().unwrap();
        let mut fixture = Self { folder, platform };
        fixture.settle("the file is open", |fixture| {
            let document = fixture.platform.shell().active_document();
            document.is_some_and(|document| document.provider.session().is_some())
        });
        fixture.answer(&[("customer", "u64"), ("lines", "Vec<Line>")]);
        fixture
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
        let outcome = serde_json::json!({
            "type": "result",
            "structured_output": { "fields": fields },
            "total_cost_usd": 0.001,
        });
        fs::write(self.path("answer"), format!("{outcome}\n")).unwrap();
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
            ViewContent::Markdown(MarkdownModel {
                header,
                text,
                empty_hint,
                ..
            }) => {
                let header = header.map_or(empty_hint, |header| header.text);
                (Vec::new(), None, format!("{header}\n{text}"))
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
        // A language server reads the whole standard library first.
        let deadline = Instant::now() + Duration::from_secs(60);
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
    assert!(
        text.starts_with("Fields for Order, by Claude (haiku)\n"),
        "{text}"
    );
    assert!(
        text.contains("/// The customer.\npub customer: u64,"),
        "{text}"
    );
    assert!(text.contains("1 question so far, worth $0.001"), "{text}");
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
    fixture.answer(&[("state", "State")]);
    fixture
        .event(ViewEvent::OpenLink("suggestions:ask-again".into()))
        .unwrap();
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
    assert!(fixture.pane().2.contains("between the braces"));
    fixture.caret("struct Order {");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("the struct is seen", |fixture| {
        fixture.pane().2.contains("Use Claude")
    });
    std::thread::sleep(Duration::from_millis(1200));
    fixture.execute(COMMAND_SHOW).unwrap();
    assert_eq!(fixture.lines("started"), 0);
    fixture
        .event(ViewEvent::OpenLink("suggestions:use-claude".into()))
        .unwrap();
    fixture.settle("the model answers", |fixture| {
        fixture.names() == ["customer", "lines"]
    });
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
    let session = fixture.session();
    session.set_diagnostics(vec![missing("total", 5), missing("total", 6)]);
    fixture.caret("struct Order {");
    fixture.execute(COMMAND_SHOW).unwrap();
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
        session.replacement_selection(),
        Some(start..start + "String::new()".len())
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
        .event(ViewEvent::OpenLink("suggestions:use-claude".into()))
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
        fixture.pane().2.starts_with("Nothing is missing in Order")
    });
    // A field that is taken out is missing again.
    let code = code.replace(", count, note", ", note");
    fixture.session().edit(code.as_str().into());
    fixture.caret("note: default()");
    fixture.execute(COMMAND_SHOW).unwrap();
    fixture.settle("one is gone", |fixture| fixture.names() == ["count"]);
}
