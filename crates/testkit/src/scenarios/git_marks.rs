//! Git marks in the source gutter keep their place while the text changes.

use std::{cell::RefCell, collections::BTreeMap, path::Path};

use retrowork_workbench::semantics::UiSnapshot;
use serde::Serialize;

use super::git::{git_fixture, git_menu, git_row, open_git_changes};
use crate::driver::{Outcome, Ui};

/// Types, undoes, saves and switches tabs beside existing Git marks.
pub const GIT_MARKS: &str = "git-marks-while-typing";
/// Drops the Enter that moves the marks below it.
pub const DROPPED_MARKED_EDIT: &str = "dropped-keyboard-beside-git-marks";

const DIFF: &str = "doc.comparison";
const NOTE: &str = "src/note.txt";
const STAGED: &str = "src/staged.txt";
const TABS: &str = "doc.tab.projects.source:";

/// The kind of Git mark on each visible line that has one.
type Marks = BTreeMap<usize, String>;

/// The marks one prepared frame shows, and the document it shows them for.
#[derive(Clone, Serialize)]
struct MarkFrame {
    frame: u64,
    tab: String,
    marks: Marks,
}

impl MarkFrame {
    fn read(snapshot: &UiSnapshot) -> Self {
        let tab = snapshot
            .with_prefix(TABS)
            .into_iter()
            .find(|tab| tab.selected)
            .map_or_else(String::new, |tab| tab.id.clone());
        let marks = snapshot
            .with_prefix("doc.gutter.")
            .into_iter()
            .filter_map(|node| {
                let line = node.id.strip_prefix("doc.gutter.")?.parse().ok()?;
                let mut kinds = (node.value.as_deref()?.split("Git: ").skip(1))
                    .filter_map(|mark| mark.split_whitespace().next());
                let first = kinds.next()?;
                Some((
                    line,
                    kinds.fold(first.to_owned(), |all, kind| all + "+" + kind),
                ))
            })
            .collect();
        Self {
            frame: snapshot.frame,
            tab,
            marks,
        }
    }
}

/// Every change of the marks that consecutive frames showed, oldest first.
#[derive(Default)]
struct Frames(RefCell<Vec<MarkFrame>>);

impl Frames {
    fn push(&self, snapshot: &UiSnapshot) -> MarkFrame {
        let frame = MarkFrame::read(snapshot);
        let mut frames = self.0.borrow_mut();
        if (frames.last()).is_none_or(|last| last.tab != frame.tab || last.marks != frame.marks) {
            frames.push(frame.clone());
        }
        frame
    }

    /// Records frames until `condition` holds.
    fn watch(
        &self,
        ui: &mut Ui<'_>,
        what: &str,
        condition: impl Fn(&UiSnapshot, &MarkFrame) -> bool,
    ) -> Outcome {
        ui.wait_for(what, |snapshot| {
            let frame = self.push(snapshot);
            condition(snapshot, &frame)
        })
        .map(drop)
    }

    fn len(&self) -> usize {
        self.0.borrow().len()
    }

    /// Requires the marks of the file at `path` to pass through `states` in
    /// order in the frames from `start` on. They may skip a state, but a mark
    /// that disappears and returns adds a state that is not listed.
    fn expect_steady(&self, start: usize, path: &str, states: &[&Marks]) -> Outcome {
        let frames = self.0.borrow();
        let mut expected = states.iter();
        let mut current = None;
        for frame in frames[start..].iter().filter(|it| it.tab.ends_with(path)) {
            if current == Some(&&frame.marks) {
                continue;
            }
            current = expected.find(|state| **state == &frame.marks);
            if current.is_none() {
                return Err(format!(
                    "unsteady Git marks in {path}: frame {} shows {:?}; expected in order {states:?}; frames: {:?}",
                    frame.frame,
                    frame.marks,
                    frames[start..]
                        .iter()
                        .map(|frame| (frame.frame, &frame.marks))
                        .collect::<Vec<_>>()
                ));
            }
        }
        Ok(())
    }
}

fn marks<const N: usize>(lines: [(usize, &str); N]) -> Marks {
    (lines.into_iter())
        .map(|(line, kind)| (line, kind.to_owned()))
        .collect()
}

/// `marks` with those from line `first` on moved by `by` lines.
fn shifted(marks: &Marks, first: usize, by: isize) -> Marks {
    (marks.iter())
        .map(|(&line, kind)| {
            let line = if line < first {
                line
            } else {
                line.strict_add_signed(by)
            };
            (line, kind.clone())
        })
        .collect()
}

fn with(marks: &Marks, line: usize, kind: &str) -> Marks {
    let mut marks = marks.clone();
    marks.insert(line, kind.to_owned());
    marks
}

/// Edits of one open file whose marks are watched in every frame.
struct Editing<'a> {
    frames: &'a Frames,
    path: &'a str,
    marks: Marks,
}

impl Editing<'_> {
    /// Presses `chord` and watches until the caret is at `position` and the
    /// refreshed comparison shows `settled`. Until then the marks are those
    /// from before the edit or `moved`, where the edit itself puts them.
    fn press(
        &mut self,
        ui: &mut Ui<'_>,
        chord: &str,
        position: &str,
        moved: &Marks,
        settled: Marks,
    ) -> Outcome {
        let start = self.frames.len();
        ui.press(chord)?;
        let what = format!("{position} with Git marks {settled:?} after {chord}");
        let waited = self.frames.watch(ui, &what, |snapshot, frame| {
            at(snapshot, position) && frame.marks == settled
        });
        (self.frames).expect_steady(start, self.path, &[&self.marks, moved, &settled])?;
        self.marks = settled;
        waited
    }

    /// Types `text` on a marked line one key at a time, which changes no mark.
    fn type_text(&self, ui: &mut Ui<'_>, text: &str, line: usize, column: usize) -> Outcome {
        for (index, key) in text.char_indices() {
            let start = self.frames.len();
            ui.type_text(key.encode_utf8(&mut [0; 4]))?;
            let position = format!("Ln {line}, Col {}", column + index + 1);
            let waited = self
                .frames
                .watch(ui, &position, |snapshot, _| at(snapshot, &position));
            (self.frames).expect_steady(start, self.path, &[&self.marks])?;
            waited?;
        }
        Ok(())
    }

    /// Types `text` at the end of the marked `line` and starts another line,
    /// whose Added mark proves that the comparison was refreshed.
    fn add_line(&mut self, ui: &mut Ui<'_>, text: &str, line: usize, column: usize) -> Outcome {
        self.type_text(ui, text, line, column)?;
        let settled = with(&self.marks, line + 1, "Added");
        let kept = self.marks.clone();
        let position = format!("Ln {}, Col 1", line + 1);
        self.press(ui, "enter", &position, &kept, settled)
    }
}

fn at(snapshot: &UiSnapshot, position: &str) -> bool {
    (snapshot.text("doc.position"))
        .and_then(|text| text.split_once("Ln "))
        .is_some_and(|(_, rest)| {
            let shown = rest.split(" · ").next().unwrap_or_default();
            format!("Ln {shown}") == position
        })
}

/// Puts the caret at the start of `line` with the keyboard.
fn go_to(ui: &mut Ui<'_>, line: usize) -> Outcome {
    ui.press("ctrl-home")?;
    ui.press_repeatedly("down", line - 1)?;
    let position = format!("Ln {line}, Col 1");
    ui.wait_for(&position, |snapshot| at(snapshot, &position))
        .map(drop)
}

/// Opens the changed note from Changes and waits for its marks.
pub fn prepare_git_marks(ui: &mut Ui<'_>) -> Outcome {
    open_git_changes(ui)?;
    let note = git_row(ui, &format!(":file:{NOTE}"))?;
    ui.double_click(&note)?;
    ui.expect_text_contains(DIFF, "2 hunks")?;
    ui.click("doc.source")?;
    go_to(ui, 7)?;
    ui.press("end")?;
    ui.wait_for("the Git marks of the note", |snapshot| {
        at(snapshot, "Ln 7, Col 8") && MarkFrame::read(snapshot).marks == initial()
    })
    .map(drop)
}

fn initial() -> Marks {
    marks([(1, "Modified"), (2, "Deleted"), (7, "Modified")])
}

/// Types and breaks the last marked line without disturbing a mark.
pub fn extend_marked_line(ui: &mut Ui<'_>) -> Outcome {
    let frames = Frames::default();
    let mut note = Editing {
        frames: &frames,
        path: NOTE,
        marks: initial(),
    };
    let result = note.add_line(ui, " typed", 7, 8);
    ui.record("compared-typing-frames", &*frames.0.borrow())?;
    result
}

/// Edits beside existing marks in a comparison, in the ordinary editor and
/// across quick tab changes. Leaves the saved note active.
pub(super) fn git_marks(ui: &mut Ui<'_>) -> Outcome {
    prepare_git_marks(ui)?;
    ui.checkpoint("marks-before-typing")?;
    extend_marked_line(ui)?;
    let frames = Frames::default();
    let result = edit_ordinary_source(ui, &frames);
    ui.record("ordinary-editing-frames", &*frames.0.borrow())?;
    result
}

fn edit_ordinary_source(ui: &mut Ui<'_>, frames: &Frames) -> Outcome {
    let mut note = Editing {
        frames,
        path: NOTE,
        marks: with(&initial(), 8, "Added"),
    };
    git_menu(ui, "close-comparison")?;
    frames.watch(ui, "the closed comparison", |snapshot, _| {
        snapshot.find(DIFF).is_none()
    })?;
    frames.expect_steady(0, NOTE, &[&note.marks])?;
    ui.click("doc.source")?;
    go_to(ui, 8)?;
    for (index, word) in ["steady", "marks", "here"].into_iter().enumerate() {
        note.add_line(ui, word, 8 + index, 1)?;
    }
    ui.checkpoint("marks-after-typing")?;

    // The empty last line keeps its mark when the whole line above it goes.
    go_to(ui, 10)?;
    ui.press("shift-down")?;
    let complete = note.marks.clone();
    let mut shorter = complete.clone();
    shorter.remove(&11);
    note.press(ui, "delete", "Ln 10, Col 1", &shorter, shorter.clone())?;
    let returned = shifted(&shorter, 10, 1);
    note.press(ui, "ctrl-z", "Ln 11, Col 1", &returned, complete)?;

    // A line typed above moves the marks below it at once; undo moves them back.
    go_to(ui, 3)?;
    ui.press("end")?;
    let before = note.marks.clone();
    let below = shifted(&before, 4, 1);
    let inserted = with(&below, 4, "Added");
    note.press(ui, "enter", "Ln 4, Col 1", &below, inserted)?;
    ui.checkpoint("marks-after-insertion")?;
    note.press(ui, "ctrl-z", "Ln 3, Col 6", &before, before.clone())?;

    // Deleting an unmarked line and undoing it does the same. The new Deleted
    // mark stays with its line until the comparison finds the text restored.
    go_to(ui, 3)?;
    ui.press("shift-down")?;
    let above = shifted(&before, 3, -1);
    let deleted = with(&above, 3, "Deleted");
    note.press(ui, "delete", "Ln 3, Col 1", &above, deleted.clone())?;
    ui.checkpoint("marks-after-deletion")?;
    let restored = shifted(&deleted, 3, 1);
    note.press(ui, "ctrl-z", "Ln 4, Col 1", &restored, before)?;
    save(ui, &note)?;
    switch_tabs(ui, note)
}

fn save(ui: &mut Ui<'_>, file: &Editing<'_>) -> Outcome {
    let start = file.frames.len();
    ui.press("ctrl-s")?;
    let waited = file.frames.watch(ui, "the saved file", |snapshot, _| {
        snapshot.text("doc.save-state") == Some("Saved")
    });
    (file.frames).expect_steady(start, file.path, &[&file.marks])?;
    waited
}

/// Leaves a file while its comparison is being refreshed and returns. Each
/// file must show its own marks in every frame.
fn switch_tabs(ui: &mut Ui<'_>, mut note: Editing<'_>) -> Outcome {
    let frames = note.frames;
    let row = git_row(ui, &format!(":file:{STAGED}"))?;
    ui.double_click(&row)?;
    ui.expect_text_contains(DIFF, "No file in base")?;
    git_menu(ui, "close-comparison")?;
    ui.expect_absent(DIFF)?;
    ui.click("doc.source")?;
    go_to(ui, 1)?;
    let mut staged = Editing {
        frames,
        path: STAGED,
        marks: marks([]),
    };
    ui.wait_for("marks relative to the index", |snapshot| {
        MarkFrame::read(snapshot).marks.is_empty()
    })?;
    let modified = marks([(1, "Modified")]);
    staged.press(ui, "delete", "Ln 1, Col 1", &marks([]), modified)?;
    save(ui, &staged)?;

    let tab = |ui: &mut Ui<'_>, path: &str| -> Outcome<String> {
        let snapshot = ui.wait_for(path, |snapshot| {
            (snapshot.with_prefix(TABS).iter())
                .any(|tab| tab.id.ends_with(path) && tab.visible.is_some())
        })?;
        Ok((snapshot.with_prefix(TABS).iter())
            .find(|tab| tab.id.ends_with(path))
            .expect("the condition found the tab")
            .id
            .clone())
    };
    let (note_tab, staged_tab) = (tab(ui, NOTE)?, tab(ui, STAGED)?);
    let select = |ui: &mut Ui<'_>, tab: &str| {
        ui.click(tab)?;
        frames.watch(ui, tab, |_, frame| frame.tab == tab)
    };
    let start = frames.len();
    select(ui, &note_tab)?;
    ui.press("ctrl-end")?;
    let end = note.marks.keys().last().expect("marked lines") + 1;
    let position = format!("Ln {end}, Col 1");
    frames.watch(ui, &position, |snapshot, _| at(snapshot, &position))?;
    ui.press("enter")?;
    for _ in 0..3 {
        select(ui, &staged_tab)?;
        select(ui, &note_tab)?;
    }
    let settled = with(&note.marks, end, "Added");
    let waited = frames.watch(ui, "the marks of the edit left behind", |_, frame| {
        frame.marks == settled
    });
    frames.expect_steady(start, NOTE, &[&note.marks, &settled])?;
    frames.expect_steady(start, STAGED, &[&staged.marks])?;
    waited?;
    note.marks = settled;
    save(ui, &note)?;
    ui.checkpoint("marks-after-tab-changes")
}

/// Compares the shown marks with `git diff` of the saved note. Then takes the
/// marks away for a moment and requires the frame check to notice, although
/// the frames before and after are the same.
pub fn check_git_marks(ui: &mut Ui<'_>, root: &Path) -> Outcome {
    let diff = git_fixture(root, &["diff", "--no-ext-diff", "-U0", "--", NOTE])?;
    let expected = diff_marks(&diff)?;
    let frames = Frames::default();
    let shown = |ui: &mut Ui<'_>, what: &str, marks: &Marks| {
        frames.watch(ui, what, |_, frame| frame.marks == *marks)
    };
    shown(ui, &format!("the marks of {diff}"), &expected)?;
    git_fixture(root, &["add", NOTE])?;
    shown(ui, "no marks for staged text", &marks([]))?;
    git_fixture(root, &["reset", "-q", "--", NOTE])?;
    shown(ui, "the marks of unstaged text", &expected)?;
    ui.record("transient-control-frames", &*frames.0.borrow())?;
    match frames.expect_steady(0, NOTE, &[&expected]) {
        Err(error) if error.starts_with("unsteady Git marks") => Ok(()),
        result => Err(format!("missed marks that disappeared: {result:?}")),
    }
}

/// Reads the marks of a zero-context diff from its hunk headers.
fn diff_marks(diff: &str) -> Outcome<Marks> {
    let mut marks = Marks::new();
    for header in diff.lines().filter(|line| line.starts_with("@@ ")) {
        let range = |sign: char| -> Option<(usize, usize)> {
            let text = header.split(' ').find(|part| part.starts_with(sign))?;
            let (start, count) = text[1..].split_once(',').unwrap_or((&text[1..], "1"));
            Some((start.parse().ok()?, count.parse().ok()?))
        };
        let ((_, removed), (start, added)) = range('-')
            .zip(range('+'))
            .ok_or_else(|| format!("unexpected hunk header {header}"))?;
        for offset in 0..added {
            let kind = if offset < removed {
                "Modified"
            } else {
                "Added"
            };
            marks.insert(start + offset, kind.to_owned());
        }
        if removed > added {
            // An empty range names the line before the deletion.
            marks.insert(start + added.max(1), "Deleted".to_owned());
        }
    }
    if marks.is_empty() {
        return Err(format!("the note has no Git diff: {diff}"));
    }
    Ok(marks)
}
