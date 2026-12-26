//! Forms: values that the user reads and changes, each in a control of its own.
//!
//! A view describes its form with a [`FormModel`]. The front end draws the
//! controls and sends [`ViewEvent::FieldChanged`] once the user is done with
//! one: at once for a switch or a choice, and for a text when Enter is pressed,
//! when something else gets the keyboard, and in any case before the user does
//! anything else in the view. A view refuses a value by returning an error. What
//! was typed then stays in the field, with the reason below it.
//!
//! [`ViewEvent::FieldChanged`]: crate::ViewEvent::FieldChanged

use crate::model::InputAction;

/// The fields of a view and what can be done with them as a whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormModel {
    /// Names what the fields are about.
    pub title: String,
    /// Says more about it, below the title.
    pub detail: Option<String>,
    /// What went wrong, above the fields.
    pub problem: Option<String>,
    /// The fields in groups, in display order.
    pub sections: Vec<FormSection>,
    /// Buttons beside the title. They send [`ViewEvent::InputAction`] without a
    /// text.
    ///
    /// [`ViewEvent::InputAction`]: crate::ViewEvent::InputAction
    pub actions: Vec<InputAction>,
}

/// Values above the rows of a list that decide what it lists, such as the text
/// to search for. They take as little room as they can. Unlike in a form, a text
/// reaches the view with every change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BarModel {
    /// The values in display order.
    pub fields: Vec<FormField>,
    /// Buttons behind them. They send [`ViewEvent::InputAction`] without a text.
    ///
    /// [`ViewEvent::InputAction`]: crate::ViewEvent::InputAction
    pub actions: Vec<InputAction>,
    /// What the list shows, such as how many rows there are. An empty text keeps
    /// its place, so that the fields do not move when there is something to tell.
    pub summary: Option<String>,
    /// Why the values make no sense, in place of the summary. The list then has
    /// the rows of the last ones that did.
    pub problem: Option<String>,
    /// Whether the list still has the rows for the values before. Enter in a text
    /// then waits for the new ones.
    pub busy: bool,
}

/// Fields that belong together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormSection {
    /// Names the group. The first group often needs no name.
    pub title: Option<String>,
    /// The fields in display order.
    pub fields: Vec<FormField>,
}

/// A named value of a form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormField {
    /// Identifies the field in its form. A field that keeps its id keeps the
    /// keyboard when its form is about something else.
    pub id: String,
    /// Names the value, beside its control.
    pub label: String,
    /// The file name, without extension, of an icon in the front end's icon
    /// catalog that stands for the name in a [`BarModel`].
    pub icon: Option<&'static str>,
    /// What the value is for, below its control.
    pub detail: Option<String>,
    /// The value and the way it is changed.
    pub value: FieldValue,
    /// Names a button behind the control that gives the field its default, such as
    /// `Reset to 4`. A field that has its default needs none.
    pub reset: Option<String>,
}

impl FormField {
    /// A field without a description.
    pub fn new(id: impl Into<String>, label: impl Into<String>, value: FieldValue) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            detail: None,
            value,
            reset: None,
        }
    }

    /// Shows the icon `name` where there is no room for the label.
    pub fn with_icon(mut self, name: &'static str) -> Self {
        self.icon = Some(name);
        self
    }

    /// Offers to give the field its default with a button of this name.
    pub fn with_reset(mut self, name: impl Into<String>) -> Self {
        self.reset = Some(name.into());
        self
    }

    /// Says what the value is for.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

/// The value of a field, which decides its control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldValue {
    /// A line of text.
    Text {
        /// The value.
        text: String,
        /// Shown while the field is empty.
        hint: String,
        /// Whether the text is covered until the user asks to see it.
        secret: bool,
    },
    /// One of several options, in a list that opens.
    OneOf {
        /// What there is to choose from.
        options: Vec<String>,
        /// Position of the chosen option. There is none when the value is not
        /// among the options.
        chosen: Option<usize>,
        /// Shown while no option is chosen.
        otherwise: String,
    },
    /// Any number of options, each with a check box and whether it is on.
    AnyOf(Vec<(String, bool)>),
    /// On or off.
    Switch(bool),
    /// A text that cannot be changed here.
    Fixed(String),
}

impl FieldValue {
    /// A line of text, with `hint` while it is empty.
    pub fn text(text: impl Into<String>, hint: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            hint: hint.into(),
            secret: false,
        }
    }
}

/// What the user made of a field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldInput {
    /// The new text.
    Text(String),
    /// The position of an option: the chosen one, or the one that is switched
    /// among several.
    Option(usize),
    /// On or off.
    Switch(bool),
    /// The default of the field.
    Default,
}
