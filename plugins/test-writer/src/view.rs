//! Shows the tests that a model wrote.

use std::rc::Rc;

use retrowork_assistant::Provider;
use retrowork_platform::{
    CommandContext, CommandError, MarkdownModel, Shell, TableColumn, TableModel, TableRow,
    TextLine, Tone, ViewContent, ViewEvent, ViewProvider, markdown_text,
};

use crate::{
    trying::Found,
    writer::{Step, Test, Work, Writer},
};

/// The most of a test's output that is shown, in characters.
const MAX_OUTPUT: usize = 8 * 1024;

/// The links in the text of the view.
const USE_CLAUDE: &str = "test-writer:use-claude";
const STOP: &str = "test-writer:stop";
const AGAIN: &str = "test-writer:again";
const INSERT: &str = "test-writer:insert";
const INSERT_PASSING: &str = "test-writer:insert-passing";

/// Shows the tests and carries out what the user asks for there.
pub(crate) struct TestsView(pub(crate) Rc<Writer>);

impl Work {
    /// One line about the function and how far its tests are.
    fn summary(&self) -> String {
        let (name, by) = (&self.subject.name, &self.by);
        let price = (self.price).map_or_else(String::new, |price| format!(", worth ${price:.3}"));
        match &self.step {
            Step::Unasked => format!("Tests for {name}"),
            Step::Asked { doing, .. } => format!("Tests for {name}: {by} {doing}…"),
            Step::Running { tests, .. } => match tests.tests.len() {
                1 => format!("Tests for {name}: running the one that {by} wrote{price}…"),
                many => format!("Tests for {name}: running {many} that {by} wrote{price}…"),
            },
            Step::Failed(_) | Step::Done => format!("Tests for {name}, by {by}{price}"),
        }
    }

    /// What can be done now, as links.
    fn links(&self) -> String {
        match self.step {
            Step::Unasked => format!("[Use Claude]({USE_CLAUDE})"),
            Step::Asked { .. } | Step::Running { .. } => format!("[Stop]({STOP})"),
            Step::Failed(_) => format!("[Try again]({AGAIN})"),
            Step::Done => {
                let is_new = (self.tests.get(self.selected)).is_some_and(|test| !test.is_inserted);
                let links = [
                    is_new.then(|| format!("[Insert this test]({INSERT})")),
                    (self.passing().len() > 1)
                        .then(|| format!("[Insert all that pass]({INSERT_PASSING})")),
                    Some(format!("[Ask for others]({AGAIN})")),
                ];
                links.into_iter().flatten().collect::<Vec<_>>().join(" · ")
            }
        }
    }

    /// The rows of the tests that pass and are not in the file yet.
    fn passing(&self) -> Vec<usize> {
        let passes = |row: &usize| {
            let test = &self.tests[*row];
            test.found == Found::Passed && !test.is_inserted
        };
        (0..self.tests.len()).filter(passes).collect()
    }
}

impl Test {
    fn row(&self) -> TableRow {
        let (found, tone) = match &self.found {
            _ if self.is_inserted => ("inserted", Tone::Muted),
            Found::Passed => ("passes", Tone::Success),
            Found::Failed(_) => ("fails", Tone::Error),
            Found::Unusable(_) => ("did not run", Tone::Warning),
        };
        TableRow {
            cells: vec![self.proposed.checks.clone(), found.into()],
            tone,
            kind: None,
        }
    }

    /// Its code, and why it does not pass, as Markdown.
    fn details(&self, function: &str) -> String {
        let code = format!("```rust\n{}\n```\n", self.proposed.code.trim());
        match &self.found {
            Found::Passed => code,
            Found::Failed(output) => {
                let output: String = output.chars().take(MAX_OUTPUT).collect();
                format!(
                    "This test expects something wrong, or it has found a mistake in \
                     `{function}`:\n```text\n{output}\n```\n{code}"
                )
            }
            Found::Unusable(problem) => format!("{}\n\n{code}", markdown_text(problem)),
        }
    }
}

impl ViewProvider for TestsView {
    fn content(&self, _: &Shell) -> ViewContent {
        let state = self.0.state.borrow();
        let Some(work) = &state.work else {
            return ViewContent::Markdown(MarkdownModel {
                empty_hint: "Put the caret in a function and choose Write Tests in the Code menu. \
                             The tests run before you see them. You choose which ones get into \
                             your file."
                    .into(),
                ..MarkdownModel::default()
            });
        };
        let (summary, links) = (work.summary(), work.links());
        let Some(test) = work.tests.get(work.selected) else {
            let text = match &work.step {
                Step::Unasked => format!(
                    "Claude can write tests for this function. The program `claude` sends the \
                     function to Anthropic, with other code of the project that Claude reads to \
                     see how it is used. The tests run before you see them, where they can \
                     change nothing. You choose which ones get into your file.\n\n{links}"
                ),
                Step::Failed(problem) => format!("{}\n\n{links}", markdown_text(problem)),
                _ => links,
            };
            return ViewContent::Markdown(MarkdownModel {
                header: Some(TextLine::new(summary, Tone::Muted)),
                text: text.into(),
                ..MarkdownModel::default()
            });
        };
        let table = TableModel {
            columns: vec![
                TableColumn::new("What it checks", None),
                TableColumn::new("Result", Some(110.)),
            ],
            rows: Rc::new(work.tests.iter().map(Test::row).collect()),
            selected: Some(work.selected),
            filter: None,
            summary,
        };
        // The row can be too short for all of it. The links stay in view.
        let checks = markdown_text(&test.proposed.checks);
        let details = test.details(&work.subject.name);
        let text = MarkdownModel {
            text: format!("{checks}\n\n{links}\n\n{details}").into(),
            ..MarkdownModel::default()
        };
        ViewContent::TableText(table, text)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let writer = &self.0;
        let of_work = |rows: &dyn Fn(&Work) -> Vec<usize>| {
            (writer.state.borrow().work.as_ref()).map_or_else(Vec::new, rows)
        };
        let result = match event {
            ViewEvent::RowSelect(row) => {
                if let Some(work) = &mut writer.state.borrow_mut().work {
                    work.selected = row;
                }
                Ok(())
            }
            ViewEvent::RowActivate(row) => writer.insert(&[row], cx.shell),
            ViewEvent::OpenLink(link) => match link.as_str() {
                USE_CLAUDE => writer.assistant.choose(Provider::Claude, cx.shell),
                INSERT => writer.insert(&of_work(&|work| vec![work.selected]), cx.shell),
                INSERT_PASSING => writer.insert(&of_work(&Work::passing), cx.shell),
                STOP => {
                    writer.stop();
                    Ok(())
                }
                AGAIN => {
                    writer.ask();
                    Ok(())
                }
                _ => Ok(()),
            },
            _ => Ok(()),
        };
        result.map_err(CommandError::failed)
    }
}
