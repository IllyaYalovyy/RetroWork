//! The values of a stopped program, as rows that load what is below them when
//! they are opened.
//!
//! An adapter forgets what its references stand for when the program goes on. A
//! row is therefore known by the names that lead to it, so that the next stop
//! opens the same rows again and shows which values are new.

use std::collections::BTreeMap;

use retrowork_platform::{
    RowKind, RowMark, Tone, TreeNode,
    dap::types::{Scope, ScopePresentationhint, Variable},
};

use super::names::short;

/// How many more values a row shows when the user asks for them.
const PAGE: usize = 100;
/// How many values one frame shows.
const MAX_VALUES: usize = 5000;
/// How many scopes one frame shows.
const MAX_SCOPES: usize = 32;
/// How much of a value its tooltip shows.
const LONGEST_TITLE: usize = 600;
/// Starts the id of the row that asks for more values below another one.
const MORE: &str = "more:";

/// The state of a value that was another one at the stop before.
const CHANGED: RowMark = RowMark {
    meaning: "Changed",
    sign: "",
    tone: Tone::Warning,
};
/// The look of a row that is not what the user looks for, such as the reason
/// why there is no value.
pub(super) const QUIET: RowMark = RowMark {
    meaning: "",
    sign: "",
    tone: Tone::Muted,
};

/// Rows of values and what the user made of them.
#[derive(Default)]
pub(super) struct Values {
    rows: Vec<Row>,
    /// How many values the user wants to see below a row, by its id. A closed
    /// row has none.
    wanted: BTreeMap<String, usize>,
    /// The row that the user chose last.
    pub selected: Option<String>,
    /// What rows showed at the stop before, by their ids.
    pub before: BTreeMap<String, String>,
}

/// A value, or a group of them.
#[derive(Default)]
struct Row {
    /// The names that lead to it.
    id: String,
    name: String,
    /// What the adapter shows for it. A group has none.
    text: Option<String>,
    /// Why there is no value.
    problem: Option<String>,
    type_name: Option<String>,
    /// The expression that the adapter gave for it.
    expression: Option<String>,
    /// What the adapter knows the values below it by, or zero without any.
    reference: i64,
    below: Below,
}

/// The values below a row.
#[derive(Default)]
enum Below {
    /// The adapter was not asked for them or has not answered yet.
    #[default]
    Unknown,
    /// The first ones, and whether there are more.
    Known(Vec<Row>, bool),
    /// Why they cannot be shown.
    Failed(String),
}

/// What to ask the adapter for: the first values below a row.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Fetch {
    /// The id of the row.
    pub row: String,
    pub reference: i64,
    /// One more than the row shows, which tells whether there are more.
    pub count: usize,
}

/// Where a value of the program is kept, to put another one there.
pub(super) struct Slot {
    /// What the adapter knows the values beside it by.
    pub container: i64,
    pub name: String,
    /// What it is now.
    pub text: String,
}

/// What an adapter said about a value.
pub(super) struct Reading {
    pub text: String,
    pub type_name: Option<String>,
    pub reference: i64,
}

impl Reading {
    /// The value in one line. One that has only parts is shown by its type.
    pub fn summary(&self) -> String {
        let text = if !self.text.is_empty() {
            &self.text
        } else if self.reference > 0 {
            (self.type_name.as_deref())
                .filter(|name| !name.is_empty())
                .unwrap_or("<structured value>")
        } else {
            "<unavailable>"
        };
        short(&bounded(text)).replace(['\n', '\r'], " ")
    }
}

impl Values {
    /// Forgets the rows, whose references are not valid any more. What is open
    /// and selected stays for the next ones.
    pub fn clear(&mut self) {
        self.rows.clear();
    }

    /// Removes the row `id` at the top, and what was open below it.
    pub fn forget(&mut self, id: &str) {
        let is_other = |row: &String| row.split('/').next() != Some(id);
        self.rows.retain(|row| row.id != id);
        self.wanted.retain(|row, _| is_other(row));
        self.before.retain(|row, _| is_other(row));
    }

    /// Shows the scopes of a frame, except the processor's registers, and
    /// returns what to ask for. The arguments and the locals are open at first.
    pub fn show_scopes(&mut self, scopes: Vec<Scope>) -> Vec<Fetch> {
        let is = |scope: &Scope, hidden: &str| match &scope.presentation_hint {
            Some(ScopePresentationhint::Registers) => hidden == "registers",
            Some(ScopePresentationhint::String(hint)) => hidden == hint,
            _ => false,
        };
        self.rows = (scopes.into_iter())
            .filter(|scope| !is(scope, "registers"))
            .take(MAX_SCOPES)
            .map(|scope| {
                let name = bounded(&scope.name);
                if !scope.expensive && !is(&scope, "globals") {
                    self.wanted.entry(name.clone()).or_insert(PAGE);
                }
                Row {
                    id: name.clone(),
                    name,
                    reference: scope.variables_reference,
                    ..Row::default()
                }
            })
            .collect();
        (self.rows.iter())
            .filter_map(|row| fetch(&self.wanted, row))
            .collect()
    }

    /// Adds a value at the top, known by `id`, or replaces it. Returns what to
    /// ask for when it was open before.
    pub fn show(
        &mut self,
        id: &str,
        name: &str,
        reading: Result<Reading, String>,
    ) -> Option<Fetch> {
        let mut row = Row {
            id: id.to_owned(),
            name: name.to_owned(),
            ..Row::default()
        };
        match reading {
            Ok(reading) => {
                row.text = Some(reading.summary());
                row.type_name = reading.type_name;
                row.reference = reading.reference;
            }
            Err(problem) => row.problem = Some(bounded(&problem)),
        }
        let fetch = fetch(&self.wanted, &row);
        match self.rows.iter_mut().find(|row| row.id == id) {
            Some(old) => *old = row,
            None => self.rows.push(row),
        }
        fetch
    }

    /// Shows `variables` below the row `id`, and returns what to ask for because
    /// it was open before.
    pub fn show_below(&mut self, id: &str, variables: Vec<Variable>) -> Vec<Fetch> {
        let room = MAX_VALUES.saturating_sub(count(&self.rows));
        let shown = self.wanted.get(id).copied().unwrap_or(PAGE).min(room);
        let more = variables.len() > shown;
        let mut rows = Vec::<Row>::new();
        for variable in variables.into_iter().take(shown) {
            let mut name = bounded(&variable.name);
            // GDB lists a map as `key0`, `val0`, `key1` and so on.
            let number = name.strip_prefix("val");
            if let Some(key) = number
                .and_then(|number| rows.pop_if(|row| row.name.strip_prefix("key") == Some(number)))
            {
                name = format!("[{}]", key.text.unwrap_or(key.name));
            }
            let reading = Reading {
                text: variable.value,
                type_name: variable.type_field,
                reference: variable.variables_reference,
            };
            rows.push(Row {
                id: format!("{id}/{name}"),
                name,
                text: Some(reading.summary()),
                type_name: reading.type_name,
                expression: variable.evaluate_name,
                reference: reading.reference,
                ..Row::default()
            });
        }
        let fetches = (rows.iter())
            .filter_map(|row| fetch(&self.wanted, row))
            .collect();
        if let Some(row) = find(&mut self.rows, id) {
            row.below = Below::Known(rows, more);
        }
        fetches
    }

    /// Says below the row `id` why its values cannot be shown. Opening it again
    /// asks for them again.
    pub fn fail(&mut self, id: &str, problem: &str) {
        if let Some(row) = find(&mut self.rows, id) {
            row.below = Below::Failed(bounded(problem));
        }
    }

    /// Opens or closes the row `id`, or shows more of the values below a row,
    /// and returns what to ask for. A row that the current stop has not shown
    /// yet opens or closes when it does.
    pub fn toggle(&mut self, id: &str) -> Option<Fetch> {
        if let Some(id) = id.strip_prefix(MORE) {
            let row = find(&mut self.rows, id)?;
            if let Below::Known(rows, _) = &row.below {
                self.selected = rows.last().map(|row| row.id.clone());
            }
            *self.wanted.get_mut(id)? += PAGE;
            return fetch(&self.wanted, row);
        }
        self.selected = Some(id.to_owned());
        let row = find(&mut self.rows, id);
        if row.as_ref().is_some_and(|row| row.reference <= 0) {
            return None;
        }
        let open = self.wanted.get(id).is_some_and(|wanted| *wanted > 0);
        self.wanted
            .insert(id.to_owned(), if open { 0 } else { PAGE });
        let row = row.filter(|row| !open && !matches!(row.below, Below::Known(..)))?;
        row.below = Below::Unknown;
        fetch(&self.wanted, row)
    }

    /// The rows that lead to the selected one, which is the last.
    fn chosen(&self) -> Vec<&Row> {
        let mut path = Vec::new();
        let Some(id) = &self.selected else {
            return path;
        };
        let leads = |row: &&Row| {
            (id.strip_prefix(row.id.as_str()))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let mut rows = &self.rows;
        while let Some(row) = rows.iter().find(leads) {
            path.push(row);
            if row.id == *id {
                return path;
            }
            let Below::Known(below, _) = &row.below else {
                break;
            };
            rows = below;
        }
        Vec::new()
    }

    /// What the selected row shows.
    pub fn chosen_text(&self) -> Option<String> {
        self.chosen().last()?.text.clone()
    }

    /// The expression that names the selected value: the one the adapter gave,
    /// or the names that lead to it, such as `tokens[2].kind`.
    pub fn chosen_expression(&self) -> Option<String> {
        let path = self.chosen();
        let last = path.last()?;
        if last.expression.is_some() {
            return last.expression.clone();
        }
        let mut names = (path.iter().filter(|row| row.text.is_some())).map(|row| &row.name);
        let mut expression = names.next()?.clone();
        for name in names {
            if !name.starts_with('[') {
                expression.push('.');
            }
            expression += name;
        }
        Some(expression)
    }

    /// Where the selected value is kept, or why it cannot be replaced.
    pub fn chosen_slot(&self) -> Result<Slot, String> {
        let path = self.chosen();
        let ([.., above, row], Some(text)) = (
            path.as_slice(),
            path.last().and_then(|row| row.text.clone()),
        ) else {
            return Err("select a variable first".into());
        };
        let is_plain = |name: &str| !name.contains("::") && !name.starts_with(['*', '&', '(']);
        if row.reference > 0 || !row.type_name.as_deref().is_none_or(is_plain) {
            return Err("only numbers, characters and true or false can be changed".into());
        }
        Ok(Slot {
            container: above.reference,
            name: row.name.clone(),
            text,
        })
    }

    /// What the rows show now, by their ids.
    pub fn texts(&self) -> BTreeMap<String, String> {
        fn add(rows: &[Row], texts: &mut BTreeMap<String, String>) {
            for row in rows {
                if let Some(text) = &row.text {
                    texts.insert(row.id.clone(), text.clone());
                }
                if let Below::Known(rows, _) = &row.below {
                    add(rows, texts);
                }
            }
        }
        let mut texts = BTreeMap::new();
        add(&self.rows, &mut texts);
        texts
    }

    /// The rows as a tree shows them. When the adapter is `slow`, open rows say
    /// that their values are still to come.
    pub fn nodes(&self, slow: bool) -> Vec<TreeNode> {
        self.rows.iter().map(|row| self.node(row, slow)).collect()
    }

    /// The row `id` at the top as a tree shows it.
    pub fn top(&self, id: &str, slow: bool) -> Option<TreeNode> {
        let row = self.rows.iter().find(|row| row.id == id)?;
        Some(self.node(row, slow))
    }

    fn node(&self, row: &Row, slow: bool) -> TreeNode {
        let mut node = TreeNode::leaf(&row.id, &row.name);
        if let Some(text) = &row.text {
            let start = cut(text, LONGEST_TITLE);
            node.title = Some(match &row.type_name {
                Some(name) if name != text => {
                    format!("{} = {start}\n{}", row.name, cut(name, LONGEST_TITLE))
                }
                _ => format!("{} = {start}", row.name),
            });
            node = node.with_detail(text).of_kind(RowKind::Value);
            if self
                .before
                .get(&row.id)
                .is_some_and(|before| before != text)
            {
                node.mark = Some(CHANGED);
            }
        }
        if let Some(problem) = &row.problem {
            node.title = Some(format!("{}: {problem}", row.name));
            node = node.with_detail(problem);
            node.mark = Some(QUIET);
        }
        let Some(wanted) = (self.wanted.get(&row.id)).filter(|_| row.reference > 0) else {
            node.is_folder = row.reference > 0;
            return node;
        };
        node.is_folder = true;
        node.expanded = *wanted > 0;
        if !node.expanded {
            return node;
        }
        let note = |text: String| TreeNode::leaf(format!("note:{}", row.id), text);
        let quiet = |text: &str| TreeNode {
            mark: Some(QUIET),
            ..note(text.to_owned())
        };
        match &row.below {
            Below::Unknown if slow => node.children.push(quiet("Loading…")),
            Below::Unknown => {}
            Below::Failed(problem) => {
                let problem = note(format!("Unavailable: {problem}"));
                node.children.push(problem.of_kind(RowKind::Message));
            }
            Below::Known(rows, _) if rows.is_empty() => node.children.push(quiet("Empty")),
            Below::Known(rows, more) => {
                node.children = rows.iter().map(|row| self.node(row, slow)).collect();
                if *more {
                    let id = format!("{MORE}{}", row.id);
                    (node.children).push(TreeNode::folder(id, "More…", false, Vec::new()));
                }
            }
        }
        node
    }
}

/// Asks for the values below `row`, if it has any and is open.
fn fetch(wanted: &BTreeMap<String, usize>, row: &Row) -> Option<Fetch> {
    let wanted = wanted.get(&row.id).copied().unwrap_or_default();
    (wanted > 0 && row.reference > 0).then(|| Fetch {
        row: row.id.clone(),
        reference: row.reference,
        count: wanted + 1,
    })
}

/// How many rows there are in all.
fn count(rows: &[Row]) -> usize {
    (rows.iter())
        .map(|row| match &row.below {
            Below::Known(rows, _) => 1 + count(rows),
            _ => 1,
        })
        .sum()
}

/// The row with the id `id` among `rows` and the ones below them.
fn find<'a>(rows: &'a mut [Row], id: &str) -> Option<&'a mut Row> {
    for row in rows {
        if row.id == id {
            return Some(row);
        }
        if id.starts_with(row.id.as_str())
            && let Below::Known(rows, _) = &mut row.below
            && let Some(found) = find(rows, id)
        {
            return Some(found);
        }
    }
    None
}

/// `text`, cut when it is very long.
pub(super) fn bounded(text: &str) -> String {
    cut(text, 2048)
}

/// The start of `text` in at most about `length` bytes.
fn cut(text: &str, length: usize) -> String {
    let end = text.floor_char_boundary(length);
    if end == text.len() {
        text.into()
    } else {
        format!("{}…", &text[..end])
    }
}
