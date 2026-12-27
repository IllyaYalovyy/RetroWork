//! Semantic UI registry.
//!
//! Every interactive or informative element the workbench draws registers a
//! [`UiNode`] under a stable id together with the bounds it was actually laid
//! out at. The registry is rebuilt on every frame from the real element tree,
//! so it describes laid-out controls. Pixel capture verifies the painted frame
//! separately.
//!
//! The same snapshot type is what headless GPUI tests assert on and what the
//! automation channel returns from a running application.
//!
//! # Id scheme
//!
//! | Id | Element |
//! |---|---|
//! | `menu.<menu>` | menu title in the menu bar |
//! | `menu.<menu>.<item>` | item of the open menu |
//! | `menu.<menu>.<item>.<choice>` | choice of a choosing command in its submenu |
//! | `menu.<menu>.<item>.<command>` | command that changes the choices, at the end of the submenu |
//! | `toolbar.<item>` | toolbar button, whose value says what it would do; for a selector, its value is the selected choice |
//! | `toolbar.<item>.<choice>` | item of a toolbar selector's open dropdown; its value is why the choice cannot run |
//! | `toolbar.<item>.<command>` | a command that changes the choices of a selector, after them in its dropdown |
//! | `toolbar.profile` | selector of the profile, at the right end of the toolbar |
//! | `toolbar.<group>.<n>`, `toolbar.<group>.add` | button at position `n` of a group that the user made; the button that adds the first one |
//! | `toolbar.<item>.tooltip`, `toolbar.<item>.unavailable` | shown tooltip; why a selector's choice cannot run |
//! | `dialog.<view>.close` | Close button of a view's dialog |
//! | `dialog.<question>.cancel`, `.confirm`, `.message` | buttons and wording of a yes-or-no question, such as `discard` |
//! | `dialog.<question>.name`, `.problem` | text field of a question for a name, such as `rename-file`, and why the name in it was refused |
//! | `dock.<left\|left-lower\|bottom\|right>` | a shown dock or pane of the left dock; its bounds are its size, and it is absent while hidden or empty |
//! | `dock.area` | the area shared by the docks and documents |
//! | `dock.<location>.tab.<view>` | tab of a docked view |
//! | `dock.<location>.close` | button that closes the front tab of the bottom or right dock |
//! | `dock.<location>.target` | the place that takes a view while its tab is carried by the pointer |
//! | `doc.target`, `doc.target.<right\|down>` | the same for a document: the other editor group, or where a second one will be |
//! | `dock.<bottom\|right>.more`, `.hide` | list of all views that can be in the dock, and the button that hides it |
//! | `view.<view>.action.<command>` (`.<choice>`) | button of the view, beside the tabs of its dock, and an item of the list it opens |
//! | `view.<view>.input` (`.caption`, `.<action>`) | text field above a view's content, what it is for, and its buttons |
//! | `view.<view>.field.<field>` (`.problem`) | field of a form or above a list, valued with its text, choice, or `on` or `off`; a covered text is `hidden`; why its last value was refused |
//! | `view.<view>.field.<field>.<n>` | option of such a field: a row of its open list, or a check box |
//! | `view.<view>.field.<field>.reset` | button that gives a field its default |
//! | `view.<view>.form.title`, `.form.problem` | what a form is about, and what went wrong with it |
//! | `view.<view>.button.<action>` | button beside the title of a form, behind the fields above a list or below a tree |
//! | `view.<view>.summary`, `.problem` | text behind the fields above a list: what it shows, or why the fields make no sense (`busy` until the rows answer the fields) |
//! | `view.<view>.node.<node>` | tree node |
//! | `view.<view>.typed` | what the user typed to find a node, labelled with the number of nodes found |
//! | `view.<view>.node.<node>.check`, `.disclosure`, `.severity`, `.<command>` | check box of a tree node, valued `on`, `partly` or `off`; the button that opens a build target; the mark of its worst problem; a button that runs a command for it |
//! | `view.<view>.row.<n>` | table row; value is its cells joined by tabs |
//! | `view.<view>.stacked.<n>` | the top cell of a table row that stacks its cells; present only while the table is too narrow for its columns |
//! | `view.<view>.lines` | lines of text; value is the selected part, up to 1024 characters |
//! | `view.<view>.line.<n>`, `view.<view>.caret` | a line of the text on the screen, and the caret in it |
//! | `view.terminal.screen` | the terminal in front; value is the text on its screen |
//! | `view.terminal.tab.<id>`, `view.terminal.tab.<id>.close` | tab of a terminal and its close button |
//! | `view.terminal.link.<n>` | a place in a file or a web address in the text of the terminal |
//! | `view.terminal.message`, `view.terminal.retry` | why the shell does not run, and the button that starts it again |
//! | `view.<view>.place.<n>.<k>` | button on a place in a file that line `n` names, counted from the start of the line |
//! | `view.<view>.find.query`, … | search bar of the text, with the parts of `doc.find` but for replacing |
//! | `view.<view>.text` | formatted text; value is its first 4000 characters as Markdown |
//! | `view.<view>.header` | the line above a text that does not scroll |
//! | `view.<view>.report` | what a tool printed about the chosen row of a list |
//! | `view.<view>.text.<part>` | such a text beside a tree, with the parts of a view of lines, such as `.line.<n>` |
//! | `source.choices`, `.row.<n>`, `.text`, `.empty` | list at the caret, a row valued with its type, what is known about the selected row, and what is said instead of rows |
//! | `view.<view>.prop.<name>` | property row; value is the property value |
//! | `view.<view>.empty` | hint shown for empty content |
//! | `doc.tab.<kind>:<resource>` (`.close`, `.unpin`) | document tab, valued with the folders that tell apart tabs of the same name, and the button that closes it or, on a pinned one, lets it go |
//! | `doc.tabs` (`.<kind>:<resource>`) | button that lists the tabs of the group, and a tab in that list |
//! | `tabs.used.<n>` | row of the list that appears while the user goes through the document tabs, the one used last first |
//! | `doc.filter` | filter field of the active document; value is its text |
//! | `doc.summary` | summary line of the active document |
//! | `doc.caret` | the caret of the active source, as the editor last laid it out |
//! | `doc.review.summary`, `.place`, `.note` | the size of a review; the change the user is at and the number of changes; why the review is not complete |
//! | `doc.review.previous`, `.next`, `.sides`, `.unchanged`, `.collapse` | toolbar buttons of a review |
//! | `doc.review.base` (`.<base>`) | chooses what a review compares with; its value is the choice |
//! | `doc.review.previous-base`, `.next-base`, `.restore` | buttons that compare with the commit or version before and after the chosen one, and one that gives a file the chosen version |
//! | `doc.review.<path>` | header of a file in view; value is its kind, size and whether it is saved, selected while the user is in it |
//! | `doc.review.<path>.toggle`, `.stage`, `.open`, `.discard` | buttons in the header of a file; the value of `.stage` says what is staged |
//! | `doc.review.<path>.old`, `.source`, `.caret` | the old text, the working text, and its caret |
//! | `doc.review.<path>.change.<n>.stage`, `.revert` | check box and undo button of the n-th change of a file, from 1 |
//! | `doc.review.merge` | the merge that waits for the user; its value is what is left to decide |
//! | `doc.review.merge.next`, `.continue`, `.abort` | buttons for the next conflict and the end of the merge |
//! | `doc.review.<path>.merged` | what is left to decide in a file that Git could not merge |
//! | `doc.review.<path>.merged.ours`, `.theirs`, `.keep`, `.delete` | buttons that decide the file as a whole |
//! | `doc.review.<path>.merged.all` (`.ours`, `.theirs`, `.both`) | decides all conflicts of a file at once |
//! | `doc.review.<path>.conflict.<n>.ours`, `.theirs`, `.both`, `.combine` | buttons that decide the n-th conflict of a file, from 1 |
//! | `doc.review.<path>.conflict.<n>.ancestor` | title above what both sides of a conflict started from |
//! | `doc.review.<path>.hidden.<line>` (`.above`, `.below`) | bar in place of the unchanged lines from a one-based working line, and its buttons that show some of them |
//! | `doc.review.<path>.whitespace` | says that all changes of a file are left out, which are only in white space |
//! | `doc.review.<path>.empty`, `doc.review.empty` | why a file has no texts; hint when nothing changed |
//! | `doc.gutter.<line>` | the place beside a one-based source line; the value describes its marks |
//! | `doc.gutter-bar.<line>`, `doc.gutter-action.<line>` | bar and icon beside a line that a click acts on |
//! | `context.<context>` | the open context menu: `editor`, `tree.<view>`, `list.<view>` or `view.<view>` |
//! | `context.<context>.<item>` | item of the open context menu |
//! | `palette.query` | search field of the command palette; value is its text |
//! | `palette.item.<entry>` | row of the command palette: label is the menu path, value the shortcut, selected while highlighted |
//! | `palette.count`, `palette.empty` | count of matching commands; hint shown when none match |
//! | `palette.pin`, `palette.hide`, `palette.button`, `palette.shortcut` | buttons of the highlighted palette row |
//! | `palette.hidden` | button that lists the hidden commands, and leads back |
//! | `view.<view>.query`, `view.<view>.row.<n>` | search field and rows of a list over the window, such as Find File |
//! | `view.<view>.summary`, `.empty`, `.command.<command>` | line below such a list, its hint without rows, and its buttons |
//! | `shortcut.command`, `shortcut.keys`, `shortcut.message` | shortcut dialog: its command, the field that waits for keys, what they do now |
//! | `shortcut.save`, `shortcut.cancel`, `shortcut.remove`, `shortcut.default` | buttons of the shortcut dialog |
//! | `doc.shortcut-search`, `doc.shortcut.<entry>` | search field and row of Keyboard Shortcuts; a row's value is the shortcut in each scope |
//! | `doc.crumbs`, `.<n>` | line above a text, valued with all its parts; a folder in it or the file |
//! | `doc.crumbs.code.<n>`, `.<line>` | a piece of code around the caret, and one in its list of those beside it |
//! | `doc.find.query`, `doc.find.replacement` | search and replacement fields of a source's bar; value is the text |
//! | `doc.find.case`, `.word`, `.regex`, `.selection` | option toggles of the bar; selected while on |
//! | `doc.find.previous`, `.next`, `.replace`, `.replace-all`, `.close` | buttons of the bar |
//! | `doc.find.count`, `doc.find.message` | the current match and the number of matches, such as `2/7`, or `No matches`; what the last action found wrong or did |
//! | `doc.goto.line`, `.go`, `.close`, `.message` | line field, button, close button and message of the go-to-line bar |
//! | `doc.row.<n>` | table row of the active document; value is its cells joined by tabs |
//! | `doc.empty` | present while no document is open |
//! | `doc.start.<item>` (`.<choice>`) | command to begin with while no document is open, valued with its shortcut; a project used before, valued with its whole path |
//! | `status.message` | the last message, until its time is over |
//! | `status.position`, `status.indentation`, `status.line-breaks`, `status.language`, `status.read-only` | the text the user works on |
//! | `status.modules` | how many modules could not be loaded |
//! | `doc.notice` | what the user has to know about the file of an editor |
//! | `doc.refusal`, `doc.refusal.button.<action>` | why a file cannot be shown, and the button that may help |

use std::{cell::RefCell, rc::Rc};

use gpui::{Bounds, IntoElement, Pixels, Point, Styled, canvas};
use serde::{Deserialize, Serialize};

/// A rectangle in window-relative logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    /// Distance from the window's left edge.
    pub x: f32,
    /// Distance from the window's top edge.
    pub y: f32,
    /// Extent along x.
    pub width: f32,
    /// Extent along y.
    pub height: f32,
}

impl Rect {
    /// The centre point, where a pointer click aims.
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.width / 2., self.y + self.height / 2.)
    }

    /// Whether a place in the window is in the rectangle.
    pub(crate) fn contains(&self, place: Point<Pixels>) -> bool {
        let (x, y) = (f32::from(place.x), f32::from(place.y));
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        Self {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        }
    }
}

/// What kind of control an element is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// A top-level menu in the menu bar.
    Menu,
    /// An entry of an open menu.
    MenuItem,
    /// A clickable button.
    Button,
    /// A tab of a tab strip.
    Tab,
    /// A dock or pane container.
    Dock,
    /// A node of a tree.
    TreeItem,
    /// A row of a list or table.
    Row,
    /// An editable text field.
    TextField,
    /// Static text.
    Text,
    /// A named value that is not itself a control.
    Property,
}

/// One drawn element under its stable id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    /// Stable identifier; unique within a snapshot.
    pub id: String,
    /// What kind of control this is.
    pub role: Role,
    /// The text the element shows as its name.
    pub label: String,
    /// Content beyond the label, such as field text or row cells.
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    /// Whether the element is the selected tab, row or item.
    pub selected: bool,
    /// Why this control cannot currently execute its command.
    #[serde(default)]
    pub disabled_reason: Option<String>,
    #[serde(default)]
    /// Whether the element holds keyboard focus.
    pub focused: bool,
    /// Where layout placed the element.
    pub bounds: Rect,
    /// The part of `bounds` inside every enclosing clip (scroll area).
    /// `None` when the element is scrolled out of view.
    pub visible: Option<Rect>,
}

/// The elements the workbench registered while painting one frame.
///
/// Elements register when GPUI paints them, before the frame is handed to the
/// GPU. A snapshot therefore shows the state the window is about to present; it
/// does not prove that the frame reached the screen. They do not register
/// earlier, because a list that scrolls to one of its items lays them out twice
/// and paints only the last layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiSnapshot {
    /// Increases with every painted frame.
    pub frame: u64,
    /// Window width in logical pixels.
    pub width: f32,
    /// Window height in logical pixels.
    pub height: f32,
    /// Device pixels per logical pixel.
    pub scale: f32,
    /// Whether the window system reports the window as active.
    pub window_active: bool,
    /// Newest trace sequence when this frame began rendering.
    pub trace_seq: u64,
    /// Every registered element, in registration order.
    pub nodes: Vec<UiNode>,
    /// Bounds of the automation-only marker painted with this frame.
    pub marker: Option<Rect>,
    /// Missing or duplicate observed controls make this frame invalid for testing.
    pub errors: Vec<String>,
}

impl UiSnapshot {
    /// Rejects incomplete or ambiguous control observations.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(error) = self.errors.first() {
            return Err(error.clone());
        }
        let mut seen = std::collections::BTreeSet::new();
        for node in &self.nodes {
            if !seen.insert(&node.id) {
                return Err(format!("duplicate element id `{}`", node.id));
            }
        }
        Ok(())
    }

    /// The element with id `id`, if it was drawn.
    pub fn find(&self, id: &str) -> Option<&UiNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// Nodes whose id starts with `prefix`, in the order they were drawn.
    pub fn with_prefix(&self, prefix: &str) -> Vec<&UiNode> {
        self.nodes
            .iter()
            .filter(|node| node.id.starts_with(prefix))
            .collect()
    }

    /// The value of node `id`, or its label when it has no value.
    pub fn text(&self, id: &str) -> Option<&str> {
        self.find(id)
            .map(|node| node.value.as_deref().unwrap_or(&node.label))
    }
}

/// Elements registered while one frame was painted. The workbench clears
/// `nodes` and increments `frame` at the start of each render; probes append
/// while they are painted, so the list is complete once a frame is.
#[derive(Default)]
pub(crate) struct SemanticFrame {
    pub(crate) frame: u64,
    pub(crate) nodes: Vec<UiNode>,
    pub(crate) trace_seq: u64,
    pub(crate) marker: Option<Rect>,
    pub(crate) expected: Vec<String>,
}

/// Shared between the workbench, which reads and resets it, and the probes
/// of the elements it draws, which write to it.
pub(crate) type SharedFrame = Rc<RefCell<SemanticFrame>>;

/// Description of an element, before layout.
pub struct Control {
    pub(crate) id: String,
    pub(crate) role: Role,
    pub(crate) label: String,
    pub(crate) value: Option<String>,
    pub(crate) selected: bool,
    pub(crate) disabled_reason: Option<String>,
    pub(crate) focused: bool,
    pub(crate) covers: bool,
}

impl Control {
    /// Describes one observed control before layout assigns its bounds.
    pub fn new(id: impl Into<String>, role: Role, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            role,
            label: label.into(),
            value: None,
            selected: false,
            disabled_reason: None,
            focused: false,
            covers: false,
        }
    }

    /// Adds a meaningful value beyond the control label.
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    /// Explains why the control cannot currently be used.
    pub fn disabled_reason(mut self, reason: Option<String>) -> Self {
        self.disabled_reason = reason;
        self
    }

    /// Records selection independently of keyboard focus.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Records whether this control owns keyboard focus.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Records only the last of several controls with this id. For one that stays in
    /// view above a list while its own row scrolls away under it.
    pub(crate) fn covering(mut self) -> Self {
        self.covers = true;
        self
    }

    /// An invisible child that fills its parent and records the parent's
    /// laid-out bounds, clipped by the active content mask, into `frame`.
    pub(crate) fn element(self, frame: &SharedFrame) -> impl IntoElement + use<> {
        let frame = Rc::clone(frame);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                self.record(&frame, bounds, window.content_mask().bounds);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Records the control at `bounds`, of which the part inside `clip` can
    /// be seen, into `frame`. For places that are not elements of their own,
    /// such as the caret in a text.
    pub(crate) fn record(self, frame: &SharedFrame, bounds: Bounds<Pixels>, clip: Bounds<Pixels>) {
        let clipped = bounds.intersect(&clip);
        let visible = (clipped.size.width > Pixels::ZERO && clipped.size.height > Pixels::ZERO)
            .then(|| Rect::from_bounds(clipped));
        let nodes = &mut frame.borrow_mut().nodes;
        if self.covers {
            nodes.retain(|node| node.id != self.id);
        }
        nodes.push(UiNode {
            id: self.id,
            role: self.role,
            label: self.label,
            value: self.value,
            selected: self.selected,
            disabled_reason: self.disabled_reason,
            focused: self.focused,
            bounds: Rect::from_bounds(bounds),
            visible,
        });
    }
}

/// Encodes a frame number in two complementary rows of black and white cells.
/// The leading cells distinguish the marker from ordinary window content.
pub fn frame_marker_bit(frame: u64, cell: usize, row: usize) -> bool {
    let bit = match cell {
        0..=3 => cell.is_multiple_of(2),
        4..68 => frame & (1 << (cell - 4)) != 0,
        _ => false,
    };
    bit ^ (row == 1)
}

/// Draws the marker in the same scene as the observed controls.
pub(crate) fn frame_marker(shared: &SharedFrame) -> impl IntoElement + use<> {
    use gpui::{ParentElement as _, point, px, size};
    let shared = Rc::clone(shared);
    gpui::div()
        .absolute()
        .top_0()
        .right_0()
        .w(px(136.))
        .h(px(4.))
        .child(
            canvas(
                move |bounds, _, _| {
                    let mut shared = shared.borrow_mut();
                    shared.marker = Some(Rect::from_bounds(bounds));
                    shared.frame
                },
                |bounds, frame, window, _| {
                    for row in 0..2 {
                        for cell in 0..68 {
                            let origin =
                                bounds.origin + point(px(cell as f32 * 2.), px(row as f32 * 2.));
                            let colour = if frame_marker_bit(frame, cell, row) {
                                0xffffff
                            } else {
                                0
                            };
                            window.paint_quad(gpui::fill(
                                Bounds::new(origin, size(px(2.), px(2.))),
                                gpui::rgb(colour),
                            ));
                        }
                    }
                },
            )
            .size_full(),
        )
}

pub(crate) type Probe = Control;
