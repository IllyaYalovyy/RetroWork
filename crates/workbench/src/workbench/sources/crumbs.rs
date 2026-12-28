//! The line above a text that says where it is: the project, the folders and the file,
//! and then the code that the caret is in. A folder leads to its place among the files
//! of the project. A piece of code lists what stands beside it, such as the other
//! functions of the same type, and leads there.

use super::{menus::ChoiceRow, *};
use gpui::{
    Anchor,
    assets::IconName,
    component::{
        highlighter::SyntaxHighlighter,
        menu::{DropdownMenu as _, PopupMenu},
    },
};
use retrowork_platform::changes::{Head, beside, heads_at};
use std::path::{Path, PathBuf};

const HEIGHT: f32 = 22.;

/// The longest text whose structure is read for a list, in bytes.
const MAX_READ: usize = 1 << 20;

/// A piece of code that the caret is in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    /// The zero-based line that starts it.
    line: usize,
    name: SharedString,
    /// All that the line says.
    text: SharedString,
}

impl Piece {
    fn new(head: &Head, file: &Path) -> Self {
        Self {
            line: head.line,
            name: head.name(file).to_owned().into(),
            text: head.text.to_owned().into(),
        }
    }
}

/// The code around the caret of an editor, and what it was found for: the revision and
/// the length of the text, and the line of the caret.
#[derive(Default)]
pub(super) struct Surroundings {
    found_for: Option<(u64, usize, usize)>,
    pieces: Rc<[Piece]>,
}

impl Surroundings {
    fn at_caret(&mut self, file: &Path, revision: u64, editor: &EditorState) -> Rc<[Piece]> {
        let text = editor.text();
        let line = text.offset_to_point(editor.cursor()).row;
        let found_for = Some((revision, text.len(), line));
        if self.found_for != found_for {
            let heads = heads_at(file, &text.to_string(), line)
                .iter()
                .map(|head| Piece::new(head, file))
                .collect();
            *self = Self {
                found_for,
                pieces: heads,
            };
        }
        Rc::clone(&self.pieces)
    }
}

/// What stands beside the piece of code that the zero-based `line` starts, with itself,
/// in the order of the text.
fn neighbours(file: &Path, language: &str, text: &Rope, line: usize) -> Vec<Piece> {
    let mut read = SyntaxHighlighter::new(language);
    if text.len() <= MAX_READ {
        read.update(None, text, None);
    }
    let root = read.tree().map(|tree| tree.root_node());
    // What a line in the middle of a text or a comment is a part of starts above it.
    let goes_on = |line: usize| {
        let start = text.line_start_offset(line);
        let code = text.slice_line(line).to_string();
        let first = start + code.len() - code.trim_start().len();
        root.and_then(|root| root.named_descendant_for_byte_range(first, first))
            .is_some_and(|node| node.start_byte() < start)
    };
    (beside(file, &text.to_string(), line, goes_on).iter())
        .map(|head| Piece::new(head, file))
        .collect()
}

impl Workbench {
    /// The line above the text of `view`, unless the user hides it or the text has no
    /// file.
    pub(super) fn render_crumbs(
        &mut self,
        view: &DocumentView,
        model: &SourceModel,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !model.style.breadcrumbs {
            return None;
        }
        let document = self.platform.shell().document(view.document)?;
        let file = document.backing_file()?.to_owned();
        let revision = (model.editing.as_ref()).map_or(0, DocumentSession::revision);
        let editors = [&mut self.source_editors, &mut self.mirrors];
        let editor = (editors.into_iter())
            .filter_map(|editors| editors.get_mut(&view.document))
            .find(|editor| editor.place == view.place)?;
        let input = editor.input.clone();
        let pieces = (editor.surroundings).at_caret(&file, revision, input.read(cx));

        let id = format!("{}.crumbs", view.prefix);
        let (folders, show) = self.folders_of(&file);
        let said: Vec<_> = (folders.iter().map(|(name, _)| name.as_str()))
            .chain(pieces.iter().map(|piece| piece.name.as_ref()))
            .collect();
        let said = said.join(" › ");
        let mut crumbs = Vec::new();
        for (index, (name, path)) in folders.into_iter().enumerate() {
            crumbs.push(self.folder_crumb(format!("{id}.{index}"), name, path, show.clone(), cx));
        }
        for (index, piece) in pieces.iter().enumerate() {
            let id = format!("{id}.code.{index}");
            crumbs.push(self.code_crumb(id, view.document, &file, &input, piece, cx));
        }
        let last = crumbs.len() - 1;
        let crumbs = crumbs.into_iter().enumerate().map(|(index, crumb)| {
            let arrow = Icon::new(IconName::ChevronRight).size(px(12.));
            div()
                .flex()
                .flex_none()
                .items_center()
                .child(crumb)
                .when(index < last, |div| div.child(arrow))
        });
        // What does not fit is cut off at the start.
        let line = div()
            .id(eid(id.clone()))
            .relative()
            .flex_none()
            .h(px(HEIGHT))
            .px_1()
            .flex()
            .items_center()
            .justify_end()
            .overflow_hidden()
            .text_color(text_muted())
            .bg(surface())
            .border_b_1()
            .border_color(border_light())
            .children(crumbs)
            .child(div().flex_1())
            .child(
                Probe::new(id, Role::Text, "Place of the caret")
                    .value(said)
                    .element(&self.frame),
            );
        Some(line.into_any_element())
    }

    /// The names of the folders down to `file` and of itself with their paths, from
    /// the project on, and the command that shows them.
    fn folders_of(&self, file: &Path) -> (Vec<(String, PathBuf)>, Option<CommandId>) {
        let shell = self.platform.shell();
        let named = shell.named_folders().around(file);
        let home = (shell.computer().home.as_deref()).filter(|home| file.starts_with(home));
        let (root, name, show) = match (named, home) {
            (Some((root, folder)), _) => {
                (root.to_owned(), folder.name.clone(), folder.show.clone())
            }
            (None, Some(home)) => (home.to_owned(), "~".to_owned(), None),
            (None, None) => (PathBuf::from("/"), "/".to_owned(), None),
        };
        let mut path = root.clone();
        let mut folders = vec![(name, root.clone())];
        for part in file.strip_prefix(&root).unwrap_or(file) {
            path.push(part);
            folders.push((part.to_string_lossy().into_owned(), path.clone()));
        }
        (folders, show)
    }

    /// The part of the line for the folder or file `path`, which `show` leads to.
    fn folder_crumb(
        &self,
        id: String,
        name: String,
        path: PathBuf,
        show: Option<CommandId>,
        cx: &Context<Self>,
    ) -> Div {
        let shown = path.display().to_string();
        let Some(command) = show else {
            let tip = render::probed_tooltip(shown, format!("{id}.tooltip"), &self.frame);
            let name = div()
                .id(eid(id.clone()))
                .px_1()
                .text_xs()
                .child(name.clone())
                .tooltip(tip)
                .child(Probe::new(id, Role::Text, name).element(&self.frame));
            return div().relative().child(name);
        };
        let button = Button::new(eid(id.clone()))
            .ghost()
            .xsmall()
            .label(name.clone())
            .tooltip(shown.clone())
            .text_color(text_muted())
            .on_click(cx.listener(move |this, _, window, cx| {
                let path = Value::from(shown.clone());
                this.execute(&command, Some(&path), window, cx);
            }));
        div()
            .relative()
            .child(button)
            .child(Probe::new(id, Role::Button, name).element(&self.frame))
    }

    /// The part of the line for `piece` of the code in `input`, which lists what stands
    /// beside it.
    fn code_crumb(
        &self,
        id: String,
        document: DocumentId,
        file: &Path,
        input: &Entity<EditorState>,
        piece: &Piece,
        cx: &Context<Self>,
    ) -> Div {
        let list = {
            let (owner, frame) = (cx.weak_entity(), Rc::clone(&self.frame));
            let (id, file, line) = (id.clone(), file.to_owned(), piece.line);
            // The list outlives this frame.
            let input = input.downgrade();
            move |menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
                let Some(input) = input.upgrade() else {
                    return menu;
                };
                let state = input.read(cx);
                let pieces = neighbours(&file, &state.language_name(), state.text(), line);
                let height = window.viewport_size().height - px(CHROME_HEIGHT);
                (pieces.into_iter()).fold(menu.scrollable(true).max_h(height), |menu, piece| {
                    let (owner, id) = (owner.clone(), format!("{id}.{}", piece.line + 1));
                    let row = ChoiceRow::new(id, piece.name.to_string(), piece.line == line);
                    menu.item(
                        row.current_item(Rc::clone(&frame))
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.go_to_piece(document, piece.line, window, cx);
                                });
                            }),
                    )
                })
            }
        };
        let button = Button::new(eid(id.clone()))
            .ghost()
            .xsmall()
            .label(piece.name.clone())
            .tooltip(piece.text.clone())
            .dropdown_menu_with_anchor(Anchor::TopLeft, list);
        div()
            .relative()
            .font_family(cx.theme().mono_font_family.clone())
            .text_color(text())
            .child(button)
            .child(Probe::new(id, Role::Button, piece.name.clone()).element(&self.frame))
    }

    /// Puts the caret at the start of the code in the zero-based `line` of `document`.
    fn go_to_piece(
        &mut self,
        document: DocumentId,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.source_editors.get(&document) else {
            return;
        };
        let code = editor.input.read(cx).text().slice_line(line).to_string();
        let column = code
            .chars()
            .take_while(|letter| letter.is_whitespace())
            .count()
            + 1;
        let place = ViewEvent::Jump(Some(TextPoint::new(line + 1, column)));
        (self.platform.shell_mut()).request_focus(FocusTarget::DocumentEditor);
        self.view_event(&ViewTarget::Document(document), place, window, cx);
    }
}
