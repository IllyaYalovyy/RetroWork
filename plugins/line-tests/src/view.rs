//! Shows the tests that run the lines that the user looks at.

use std::{ops::Range, rc::Rc};

use retrowork_platform::{
    CommandContext, CommandError, MarkdownModel, Shell, TableColumn, TableModel, TextLine, Tone,
    ViewContent, ViewEvent, ViewProvider, counted, markdown_text,
};
use retrowork_projects::TestsOf;

use crate::finder::{Answer, Finder, MAX_RUN, Search, Step};

/// The links in the text of the view.
const FIND: &str = "line-tests:find";
const FIND_IN_OTHERS: &str = "line-tests:find-in-others";
const STOP: &str = "line-tests:stop";
const RUN: &str = "line-tests:run";

/// Shows the tests and carries out what the user asks for there.
pub(crate) struct TestsView(pub(crate) Rc<Finder>);

/// What was looked for: in the tests of the package itself, and in others.
type Searches<'a> = [Option<&'a Search>; 2];

/// Names `lines`, which are counted from zero, as people count them.
fn named(lines: &Range<usize>) -> String {
    match lines.len() {
        0 | 1 => format!("line {}", lines.start + 1),
        _ => format!("lines {} to {}", lines.start + 1, lines.end),
    }
}

/// The verb for this many tests.
fn run(tests: usize) -> &'static str {
    if tests > 1 { "run" } else { "runs" }
}

fn is_running(searches: &Searches<'_>) -> bool {
    searches.iter().flatten().any(|search| search.is_running())
}

/// One line about the tests that run the lines.
fn summary(answer: &Answer, searches: &Searches<'_>) -> String {
    let lines = format!("{} of {}", named(&answer.lines), answer.file);
    let found = searches
        .iter()
        .flatten()
        .filter_map(|search| search.found.as_ref());
    if found.map(|found| found.count()).sum::<usize>() == 0 {
        return format!("Tests that run {lines}");
    }
    if !answer.has_code && answer.tests.is_empty() {
        return if answer.is_edited {
            format!("The tests were built before {lines} was written")
        } else {
            format!("There is no code to run in {lines}")
        };
    }
    let package = &answer.package.name;
    let tests = match answer.tests.len() {
        0 if searches[1].is_some() => format!("No test of {package} or of what uses it"),
        0 => format!("No test of {package}"),
        count => counted(count, "test"),
    };
    let run = run(answer.tests.len());
    let line = match answer {
        Answer {
            is_edited: true, ..
        } => format!("{tests} ran the code at {lines} before it changed"),
        Answer { is_older: true, .. } => format!("{tests} ran {lines} before the file changed"),
        _ => format!("{tests} {run} {lines}"),
    };
    if is_running(searches) {
        format!("{line} so far")
    } else {
        line
    }
}

/// How far a search is, and what went wrong.
fn progress(search: &Search) -> Option<String> {
    let (count, expected) =
        (search.found.as_ref()).map_or((0, 0), |found| (found.count(), found.expected));
    let ran = format!("{count} of {} ran", counted(expected, "test"));
    let step = match &search.step {
        Step::Building(None) => Some("Building the tests with coverage…".to_owned()),
        Step::Building(Some(doing)) => Some(format!("Building the tests with coverage: {doing}")),
        Step::Running => Some(ran),
        Step::Failed(problem) if count == expected => Some(problem.clone()),
        Step::Failed(problem) => Some(format!("{problem}. {ran}")),
        Step::Done => (expected == 0).then(|| "There are no tests".to_owned()),
    };
    let unknown = search.found.as_ref().and_then(|found| {
        let (name, problem) = found.unknown.first()?;
        let count = found.unknown.len();
        let (tests, run) = (counted(count, "test"), run(count));
        let line = format!("It is not known what {tests} {run}. {name}: {problem}");
        Some(line)
    });
    let lines: Vec<_> = step.into_iter().chain(unknown).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What can be done now, as links.
fn links(answer: &Answer, searches: &Searches<'_>) -> String {
    let link = |title: &str, address: &str| format!("[{title}]({address})");
    let mut links = Vec::new();
    match answer.tests.len() {
        0 => {}
        1 => links.push(link("Run this test", RUN)),
        count if count > MAX_RUN => links.push(link(&format!("Run the first {MAX_RUN}"), RUN)),
        count => links.push(link(&format!("Run these {count} tests"), RUN)),
    }
    let [own, others] = searches;
    if is_running(searches) {
        links.push(link("Stop", STOP));
    } else if own.is_none() {
        links.push(link("Look for the tests", FIND));
    } else {
        links.push(link("Look again", FIND));
        if answer.others > 0 {
            let again = if others.is_some() { "again " } else { "" };
            let packages = counted(answer.others, "package");
            let use_it = if answer.others == 1 { "uses" } else { "use" };
            let name = markdown_text(&answer.package.name);
            let title = format!("Look {again}in the {packages} that {use_it} {name}");
            links.push(link(&title, FIND_IN_OTHERS));
        }
    }
    links.join(" · ")
}

/// What the view does before the first search, as Markdown.
fn explanation(package: &str) -> String {
    format!(
        "It is not known yet which tests run this code. To find out, the tests of {} are built \
         with coverage, and then each of them runs by itself. That can take some minutes.\n\nAfter \
         that, this view follows the caret and tells the tests of each line at once, also while \
         you edit. Documentation tests are left out.",
        markdown_text(package)
    )
}

impl ViewProvider for TestsView {
    fn content(&self, shell: &Shell) -> ViewContent {
        let Some(answer) = self.0.answer(shell) else {
            return ViewContent::Markdown(MarkdownModel {
                empty_hint: "Put the caret in code of a project to see which tests run it.".into(),
                ..MarkdownModel::default()
            });
        };
        let state = self.0.state.borrow();
        let searches = [TestsOf::OwnPackage, TestsOf::OtherPackages]
            .map(|of| state.search(&answer.package, of));
        let summary = summary(&answer, &searches);
        let mut parts = Vec::new();
        if searches[0].is_none() {
            parts.push(explanation(&answer.package.name));
        }
        parts.push(links(&answer, &searches));
        let told = searches
            .iter()
            .flatten()
            .filter_map(|search| progress(search));
        parts.extend(told.map(|told| markdown_text(&told)));
        let selected = state.selected(&answer);
        let Some(test) = answer.tests.get(selected) else {
            return ViewContent::Markdown(MarkdownModel {
                header: Some(TextLine::new(summary, Tone::Muted)),
                text: parts.join("\n\n").into(),
                ..MarkdownModel::default()
            });
        };
        let alone = if test.passed {
            ""
        } else {
            " It fails when it runs by itself."
        };
        parts.push(format!(
            "{} runs {} of {}.{alone}",
            markdown_text(&test.name),
            counted(test.amount, "line"),
            markdown_text(&answer.package.name),
        ));
        let table = TableModel {
            columns: vec![
                TableColumn::new("Test", None),
                TableColumn::new("In", Some(160.)),
                TableColumn::new("By Itself", Some(80.)),
            ],
            rows: Rc::clone(&answer.rows),
            selected: Some(selected),
            filter: None,
            summary,
        };
        let text = MarkdownModel {
            text: parts.join("\n\n").into(),
            ..MarkdownModel::default()
        };
        ViewContent::TableText(table, text)
    }

    fn handle(&self, event: ViewEvent, cx: &mut CommandContext<'_>) -> Result<(), CommandError> {
        let finder = &self.0;
        match event {
            ViewEvent::RowSelect(row) => finder.select(row, cx.shell),
            ViewEvent::RowActivate(row) => {
                finder.open(row, cx.shell).map_err(CommandError::Failed)?;
            }
            ViewEvent::OpenLink(link) => match link.as_str() {
                FIND => finder.find(TestsOf::OwnPackage, cx)?,
                FIND_IN_OTHERS => finder.find(TestsOf::OtherPackages, cx)?,
                STOP => finder.stop(),
                RUN => finder.run(cx)?,
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }
}
