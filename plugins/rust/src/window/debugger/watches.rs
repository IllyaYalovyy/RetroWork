//! The expressions that the user watches. They stay from session to session.

use std::collections::BTreeMap;

use retrowork_platform::{CommandId, InputModel, RowAction, TreeModel, TreeNode};

use super::{
    panes::REMOVE_WATCH,
    values::{Fetch, QUIET, Reading, Values},
};

/// How many expressions are watched.
const MAX_WATCHES: usize = 100;

/// The expressions and what they are at the current stop.
#[derive(Default)]
pub(super) struct Watches {
    /// The expressions by number, in the order they were added.
    expressions: BTreeMap<u64, String>,
    /// A row for each expression that has a value, known by its number.
    pub values: Values,
    /// The expression that the field changes. Without one it adds another.
    edited: Option<u64>,
    /// How often the field got another text.
    drafts: u64,
}

impl Watches {
    /// The expressions, for the next launch.
    pub fn save(&self) -> Vec<&String> {
        self.expressions.values().collect()
    }

    /// Takes over what [`Self::save`] returned.
    pub fn restore(&mut self, expressions: Vec<String>) {
        self.expressions = (1..).zip(expressions).take(MAX_WATCHES).collect();
    }

    pub fn numbers(&self) -> Vec<u64> {
        self.expressions.keys().copied().collect()
    }

    pub fn expression(&self, number: u64) -> Option<&String> {
        self.expressions.get(&number)
    }

    /// Watches `expression`, in the place of the one being edited if there is
    /// one, and returns its number.
    pub fn put(&mut self, expression: String) -> Result<u64, String> {
        let next = self.expressions.keys().last().map_or(1, |last| last + 1);
        let known = (self.expressions.iter()).find(|(_, known)| **known == expression);
        let number = (self.edited.take())
            .filter(|edited| self.expressions.contains_key(edited))
            .or(known.map(|(number, _)| *number))
            .unwrap_or(next);
        if number == next && self.expressions.len() >= MAX_WATCHES {
            return Err(format!("remove a watch first; there are {MAX_WATCHES}"));
        }
        self.expressions.insert(number, expression);
        self.values.forget(&number.to_string());
        self.values.selected = Some(number.to_string());
        Ok(number)
    }

    /// The number of the watch whose row, or a row below it, is selected.
    pub fn chosen(&self) -> Option<u64> {
        let selected = self.values.selected.as_deref()?;
        let number = selected.split('/').next()?.parse().ok()?;
        self.expressions.contains_key(&number).then_some(number)
    }

    /// Puts the expression of the chosen watch into the field.
    pub fn edit(&mut self) {
        self.edited = self.chosen();
        self.drafts += 1;
    }

    /// Lets the field add watches again.
    pub fn stop_editing(&mut self) {
        if self.edited.take().is_some() {
            self.drafts += 1;
        }
    }

    /// Removes the chosen watch and chooses the one after it.
    pub fn remove(&mut self) {
        let Some(number) = self.chosen() else {
            return;
        };
        self.expressions.remove(&number);
        self.values.forget(&number.to_string());
        let after = self.expressions.range(number..).next();
        let next = after.or_else(|| self.expressions.iter().next_back());
        self.values.selected = next.map(|(number, _)| number.to_string());
        if self.edited == Some(number) {
            self.stop_editing();
        }
    }

    /// Shows what the watch `number` is at this stop, and returns what to ask
    /// for when it was open before.
    pub fn show(&mut self, number: u64, reading: Result<Reading, String>) -> Option<Fetch> {
        let expression = self.expressions.get(&number)?;
        (self.values).show(&number.to_string(), expression, reading)
    }

    /// The watches as rows. When the adapter is `slow`, those without a value say
    /// that it is still to come.
    pub fn tree(&self, slow: bool) -> TreeModel {
        let waiting = if slow { "Loading…" } else { "" };
        let roots = (self.expressions.iter())
            .map(|(number, expression)| {
                let id = number.to_string();
                let mut row = self.values.top(&id, slow).unwrap_or_else(|| TreeNode {
                    mark: Some(QUIET),
                    ..TreeNode::leaf(id, expression).with_detail(waiting)
                });
                row.actions.push(RowAction {
                    command: CommandId::literal(REMOVE_WATCH),
                    args: None,
                    icon: "x",
                    title: "Remove",
                });
                row
            })
            .collect();
        let edited = self.edited.and_then(|number| self.expression(number));
        TreeModel {
            roots,
            selected: self.values.selected.clone(),
            empty_hint: "Expressions entered above show their value whenever the program stops"
                .to_owned(),
            input: Some(InputModel {
                initial_text: edited.cloned().unwrap_or_default(),
                revision: self.drafts,
                placeholder: "Expression to watch".to_owned(),
                clear_on_submit: true,
                ..InputModel::default()
            }),
            ..TreeModel::default()
        }
    }
}
