//! Marks beside the text of an editor: bars at the text for changed lines,
//! tinted numbers for measured ones, and signs and buttons left of the numbers.
//! The editor paints the bars and keeps them at their text while it is typed in.

use super::*;
use gpui::{
    AvailableSpace, BorderStyle, Bounds, CursorStyle, DispatchPhase, HitboxBehavior, Hsla,
    PathBuilder, WeakEntity,
    component::input::{
        GutterColumn, GutterDecoration, GutterDecorationCollection, InputHitArea, LineDecoration,
        LineDecorationCollection, LineDecorationProvider,
    },
    outline, point, size,
};
use retrowork_platform::{
    Contributions, GutterClick, GutterShape, MenuContext, PlacedGutterMark, Tone,
};

use crate::workbench::menus::MenuOrigin;
use std::cell::RefCell;

const BAR_WIDTH: Pixels = gpui::px(3.);
/// Room between a bar and the margin of the text.
const BAR_GAP: Pixels = gpui::px(4.);
/// Room between the line numbers and the text: the bars with their gap, and
/// the margin of the text.
const BESIDE_NUMBERS: Pixels = gpui::px(3. + 4. + 6.);
/// Width of the editor's column for the arrows that fold, right of the numbers.
const FOLD_COLUMN: Pixels = gpui::px(18.);
/// Side of a disc or an arrow.
const SIGN: f32 = 11.;
/// Width of the editor's column for signs, as a part of the line height.
const SIGN_COLUMN: f32 = 0.8;

/// The lines that stand out as a whole, such as the one a program stands at.
/// Makes the editor keep a column for signs and buttons.
#[derive(Default)]
struct Bands(RefCell<Vec<(usize, Hsla)>>);

impl LineDecorationProvider for Bands {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        (self.0.borrow().iter())
            .filter(|(row, _)| rows.contains(row))
            .map(|(row, color)| LineDecoration::new(*row).with_background(*color))
            .collect()
    }

    fn has_gutter_icons(&self) -> bool {
        true
    }
}

/// What a click on the marks of one kind does.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MarkAction {
    kind: String,
    /// The command to run, with its title in the menu of the kind. Without it
    /// the click opens the menu, which has several.
    only: Option<(CommandId, String)>,
}

impl MarkAction {
    /// What modules contributed to the menus of marks.
    pub(super) fn all(contributions: &Contributions) -> Vec<Self> {
        (contributions.menu_contexts().into_iter())
            .filter_map(|context| {
                let MenuContext::Gutter(kind) = context else {
                    return None;
                };
                let only = match contributions.context_menu_items(context)[..] {
                    [item] => Some((item.command.clone(), item.title.clone())),
                    _ => None,
                };
                let kind = kind.clone();
                Some(Self { kind, only })
            })
            .collect()
    }
}

/// The marks of one editor.
pub(super) struct SourceGutter {
    bars: GutterDecorationCollection,
    /// The bars again, along the scroll bar.
    ruler: OverviewRulerDecorationCollection,
    bands: Rc<Bands>,
    lines: LineDecorationCollection,
    marks: Rc<[PlacedGutterMark]>,
    revision: u64,
    /// The change of the theme after which they were coloured.
    theme: u32,
    actions: Rc<[MarkAction]>,
}

impl SourceGutter {
    pub(super) fn new(input: &Entity<EditorState>, cx: &mut App) -> Self {
        let bands = Rc::new(Bands::default());
        input.update(cx, |state, cx| {
            state.set_gutter_decorations_width(BAR_WIDTH, cx);
            let outward = [
                GutterColumn::Decorations,
                GutterColumn::FoldIcons,
                GutterColumn::LineNumbers,
                GutterColumn::Icons,
            ];
            state.set_gutter_order(outward, cx);
            Self {
                bars: state.create_gutter_decorations_collection(Vec::new(), cx),
                ruler: state.create_overview_ruler_decorations_collection(Vec::new(), cx),
                lines: state.create_line_decorations_collection(bands.clone(), cx),
                bands,
                marks: Rc::from([]),
                revision: 0,
                theme: theme_changes(),
                actions: Rc::from([]),
            }
        })
    }

    pub(super) fn show(
        &mut self,
        marks: Rc<[PlacedGutterMark]>,
        revision: u64,
        actions: Vec<MarkAction>,
        input: &Entity<EditorState>,
        cx: &mut App,
    ) {
        let theme = theme_changes();
        if Rc::ptr_eq(&self.marks, &marks)
            && (self.revision, self.theme) == (revision, theme)
            && self.actions.as_ref() == actions
        {
            return;
        }
        let text = input.read(cx).text();
        let (mut bars, mut ruler, mut bands) = (Vec::new(), Vec::new(), Vec::new());
        for row in marks.chunk_by(|a, b| a.mark.line == b.mark.line) {
            let line = row[0].mark.line;
            if line > text.lines_len() {
                continue;
            }
            let start = text.line_start_offset(line - 1);
            let end = if line < text.lines_len() {
                text.line_start_offset(line)
            } else {
                text.len()
            };
            for (shape, range) in [
                (GutterShape::Bar, start..end),
                (GutterShape::Gap, start..start),
            ] {
                if let Some(mark) = strongest(row, |other| other == shape) {
                    let color = mark_color(mark.tone, cx);
                    bars.push(
                        GutterDecoration::new(range.clone())
                            .with_color(color)
                            .with_folded_color(gpui::transparent_black()),
                    );
                    ruler.push(
                        OverviewRulerDecoration::new(range)
                            .with_lane(OverviewRulerLane::Left)
                            .with_color(color),
                    );
                }
            }
            if let Some(mark) = strongest(row, |shape| shape == GutterShape::Arrow) {
                bands.push((line - 1, mark_color(mark.tone, cx).opacity(0.18)));
            }
        }
        self.bars.set(bars, cx);
        self.ruler.set(ruler, cx);
        *self.bands.0.borrow_mut() = bands;
        self.marks = marks;
        self.revision = revision;
        self.theme = theme;
        self.actions = actions.into();
    }

    pub(super) fn remove(self, cx: &mut App) {
        self.bars.dispose(cx);
        self.ruler.dispose(cx);
        self.lines.dispose(cx);
    }

    /// What stands over the gutter: the signs, the buttons and the texts about
    /// the marks. With `clickable`, a press beside a line is reported to the
    /// plugins unless it is on an arrow that folds, and one with the right button
    /// opens the menu of the line's mark. Without `explained` the marks have no
    /// tooltips, which would cover a menu.
    pub(super) fn controls(
        &self,
        view: DocumentView,
        input: &Entity<EditorState>,
        frame: &SharedFrame,
        workbench: WeakEntity<Workbench>,
        clickable: bool,
        explained: bool,
    ) -> AnyElement {
        let input = input.clone();
        let (pressed, target) = (input.clone(), workbench.clone());
        let (known, menus) = (self.marks.clone(), self.actions.clone());
        let frame = frame.clone();
        let marks = self.marks.clone();
        let revision = self.revision;
        let actions = self.actions.clone();
        let DocumentView {
            document, prefix, ..
        } = view;
        // The editor publishes its geometry in prepaint, before this sibling.
        canvas(
            move |_, window, cx| {
                let state = input.read(cx);
                let editor = state.input_bounds();
                let viewport = editor.intersect(&window.content_mask().bounds);
                let gutter = state.line_number_width();
                let clicked = Bounds::new(
                    viewport.origin,
                    size(gutter - BESIDE_NUMBERS, viewport.size.height),
                );
                let hitbox = window.insert_hitbox(clicked, HitboxBehavior::Normal);
                let height = state.line_height().unwrap_or_default();
                let lines: Vec<_> = (state.visible_row_range().into_iter().flatten())
                    .filter_map(|row| {
                        let folds = state.display_map();
                        let is_folded =
                            (folds.is_fold_candidate(row)).then(|| folds.is_folded_at(row));
                        Some((row + 1, state.row_bounds(row)?, is_folded))
                    })
                    .collect();
                let (mut shades, mut signs) = (Vec::new(), Vec::new());
                let mut controls = Vec::new();
                for (line, row, is_folded) in lines {
                    let at = gpui::point(editor.left(), row.top());
                    let column = Bounds::new(at, size(height * SIGN_COLUMN, height));
                    let numbers = Bounds::from_corners(
                        column.top_right(),
                        gpui::point(clicked.right(), column.bottom()),
                    );
                    if column.intersect(&viewport).size.height <= px(0.) {
                        continue;
                    }
                    let first = marks.partition_point(|item| item.mark.line < line);
                    let last = marks.partition_point(|item| item.mark.line <= line);
                    let row_marks = &marks[first..last];
                    if !clickable && row_marks.is_empty() {
                        continue;
                    }
                    let is_icon = |shape| matches!(shape, GutterShape::Icon(_));
                    let others: Vec<_> = (row_marks.iter())
                        .filter(|item| !is_icon(item.mark.shape))
                        .collect();
                    let shade = strongest(row_marks, |shape| shape == GutterShape::Shade);
                    shades.extend(shade.map(|mark| (mark.tone, numbers)));
                    let sign = strongest(row_marks, is_disc)
                        .or_else(|| strongest(row_marks, |shape| shape == GutterShape::Arrow));
                    signs.extend(sign.map(|mark| (mark.mark.shape, mark.tone, column.center())));
                    let icon = strongest(row_marks, is_icon).filter(|_| sign.is_none());
                    let beside_arrow = Bounds::from_corners(
                        numbers.origin,
                        numbers.bottom_right() - point(FOLD_COLUMN, px(0.)),
                    );
                    if let Some(is_folded) = is_folded.filter(|_| clickable) {
                        let arrow =
                            Bounds::from_corners(beside_arrow.top_right(), numbers.bottom_right());
                        Probe::new(
                            format!("{prefix}.fold.{line}"),
                            Role::Button,
                            format!("Fold line {line}"),
                        )
                        .selected(is_folded)
                        .record(&frame, arrow, viewport);
                    }
                    let id = format!("{prefix}.gutter.{line}");
                    let described: Vec<_> = (others.iter())
                        .map(|item| {
                            let mark = &item.mark;
                            format!("{} · {} · {}", item.owner, mark.kind, mark.description)
                        })
                        .collect();
                    Probe::new(
                        &id,
                        if clickable { Role::Button } else { Role::Text },
                        format!("Gutter line {line}"),
                    )
                    .value(described.join("\n"))
                    .selected(!others.is_empty())
                    .record(
                        &frame,
                        match icon {
                            Some(_) => beside_arrow,
                            None => column.union(&beside_arrow),
                        },
                        viewport,
                    );

                    let mut place = |control: AnyElement, bounds: Bounds<Pixels>, cx: &mut App| {
                        let mut control = control;
                        let space = bounds.size.map(AvailableSpace::Definite);
                        control.prepaint_as_root(bounds.origin, space, window, cx);
                        controls.push(control);
                    };
                    if explained && !others.is_empty() {
                        let texts: Vec<_> =
                            others.iter().map(|item| &*item.mark.description).collect();
                        let whole = Bounds::new(at, size(gutter, height));
                        place(about_line(id, texts.join("\n")), whole, cx);
                    }
                    let button = |mark: &PlacedGutterMark, name: &str, bounds| {
                        let action = actions
                            .iter()
                            .find(|action| action.kind == mark.mark.kind)?;
                        let id = format!("{prefix}.{name}.{line}");
                        Probe::new(&id, Role::Button, mark.mark.description.clone())
                            .record(&frame, bounds, viewport);
                        let click = GutterClick {
                            document,
                            line,
                            revision,
                        };
                        let workbench = workbench.clone();
                        Some(mark_button(
                            mark,
                            action.clone(),
                            click,
                            id,
                            bounds,
                            workbench,
                            explained,
                        ))
                    };
                    let is_bar = |shape| matches!(shape, GutterShape::Bar | GutterShape::Gap);
                    if let Some(mark) = strongest(row_marks, is_bar) {
                        let bar = Bounds::from_corners(
                            gpui::point(numbers.right() - gpui::px(2.), row.top()),
                            gpui::point(numbers.right() + BAR_WIDTH + BAR_GAP, column.bottom()),
                        );
                        let color = mark_color(mark.tone, cx).opacity(0.4);
                        if let Some(button) = button(mark, "gutter-bar", bar) {
                            let button = button.hover(move |button| button.bg(color));
                            place(button.into_any_element(), bar, cx);
                        }
                    }
                    if let Some(mark) = icon
                        && let Some(button) = button(mark, "gutter-action", column)
                    {
                        let hovered = cx.theme().muted;
                        let button = button
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_sm()
                            .hover(move |button| button.bg(hovered))
                            .children(mark_icon(mark, cx));
                        place(button.into_any_element(), column, cx);
                    }
                }
                (hitbox, shades, signs, controls)
            },
            move |_, (hitbox, shades, signs, mut controls), window, cx| {
                for (tone, numbers) in shades {
                    window.paint_quad(gpui::fill(numbers, mark_color(tone, cx).opacity(0.25)));
                }
                for (shape, tone, center) in signs {
                    paint_sign(shape, tone, center, window, cx);
                }
                for control in &mut controls {
                    control.paint(window, cx);
                }
                if !clickable {
                    return;
                }
                window.set_cursor_style(CursorStyle::PointingHand, &hitbox);
                window.on_mouse_event(move |press: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                        return;
                    }
                    let hit = pressed.read(cx).hit_test(press.position);
                    let Some((area, row)) =
                        (hit.filter(|hit| !hit.spacer)).and_then(|hit| Some((hit.area, hit.row?)))
                    else {
                        return;
                    };
                    let is_arrow_column = matches!(
                        area,
                        InputHitArea::Gutter {
                            column: Some(GutterColumn::FoldIcons),
                            ..
                        }
                    );
                    if press.button == MouseButton::Left
                        && is_arrow_column
                        && pressed.read(cx).display_map().is_fold_candidate(row)
                    {
                        pressed.update(cx, |state, cx| lines::toggle_fold(state, row, cx));
                        cx.stop_propagation();
                        window.prevent_default();
                        return;
                    }
                    let click = GutterClick {
                        document,
                        line: row + 1,
                        revision,
                    };
                    let has_menu = |kind: &str| menus.iter().any(|menu| menu.kind == kind);
                    let mark = (known.iter())
                        .filter(|mark| mark.mark.line == click.line && has_menu(&mark.mark.kind))
                        .max_by_key(|mark| is_disc(mark.mark.shape));
                    match (press.button, mark) {
                        (MouseButton::Left, _) => {
                            let _ = target.update(cx, |this, cx| {
                                this.platform.gutter_click(click);
                                this.after_change(window, cx);
                            });
                        }
                        (MouseButton::Right, Some(mark)) => {
                            let menu = MenuContext::Gutter(mark.mark.kind.clone());
                            let origin = Some(MenuOrigin::Gutter(click));
                            let _ = target.update(cx, |this, cx| {
                                this.open_context_menu(menu, press.position, origin, window, cx);
                            });
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                });
            },
        )
        .absolute()
        .inset_0()
        .size_full()
        .into_any_element()
    }
}

/// The most important mark of `row` with a shape that `is` one of those meant.
fn strongest(
    row: &[PlacedGutterMark],
    is: impl Fn(GutterShape) -> bool,
) -> Option<&PlacedGutterMark> {
    (row.iter())
        .filter(|mark| is(mark.mark.shape))
        .max_by_key(|mark| match mark.tone {
            Tone::Muted => 0,
            Tone::Normal => 1,
            Tone::Info => 2,
            Tone::Success => 3,
            Tone::Warning => 4,
            Tone::Error => 5,
        })
}

fn mark_color(tone: Tone, cx: &App) -> Hsla {
    match tone {
        Tone::Normal => cx.theme().primary,
        tone => crate::theme::tone(tone).into(),
    }
}

/// Tells what the marks of a line mean while the pointer is beside it.
fn about_line(id: String, text: String) -> AnyElement {
    div()
        .id(SharedString::from(id))
        .size_full()
        .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
        .into_any_element()
}

fn is_disc(shape: GutterShape) -> bool {
    matches!(shape, GutterShape::Disc | GutterShape::RuledDisc)
}

/// Paints a disc, or an arrow that points at the text. A muted disc is hollow.
fn paint_sign(
    shape: GutterShape,
    tone: Tone,
    center: gpui::Point<Pixels>,
    window: &mut Window,
    cx: &App,
) {
    let color = mark_color(tone, cx);
    let bounds = Bounds::centered_at(center, size(px(SIGN), px(SIGN)));
    if is_disc(shape) {
        let (disc, ink) = if tone == Tone::Muted {
            let ring = outline(bounds, color, BorderStyle::Solid);
            (ring.border_widths(px(1.5)), color)
        } else {
            (gpui::fill(bounds, color), cx.theme().background)
        };
        window.paint_quad(disc.corner_radii(px(SIGN / 2.)));
        for y in [-1.5, 1.5] {
            if shape == GutterShape::RuledDisc {
                let rule =
                    Bounds::centered_at(center + point(px(0.), px(y)), size(px(5.), gpui::px(1.)));
                window.paint_quad(gpui::fill(rule, ink));
            }
        }
        return;
    }
    let at = |x: f32, y: f32| bounds.origin + point(px(SIGN * x), px(SIGN * y));
    let mut arrow = PathBuilder::fill();
    arrow.add_polygon(
        &[
            at(0., 0.32),
            at(0.45, 0.32),
            at(0.45, 0.05),
            at(1., 0.5),
            at(0.45, 0.95),
            at(0.45, 0.68),
            at(0., 0.68),
        ],
        true,
    );
    if let Ok(arrow) = arrow.build() {
        window.paint_path(arrow, color);
    }
}

fn mark_icon(mark: &PlacedGutterMark, cx: &App) -> Option<Icon> {
    let GutterShape::Icon(name) = mark.mark.shape else {
        return None;
    };
    let icon = Icon::new(render::icon_named(name)?).size(px(SIGN + 1.));
    Some(icon.text_color(mark_color(mark.tone, cx)))
}

/// Lies over a mark and carries out its `action` on a click. A tooltip says so
/// when it is `explained`.
fn mark_button(
    mark: &PlacedGutterMark,
    action: MarkAction,
    click: GutterClick,
    id: String,
    bounds: Bounds<Pixels>,
    workbench: WeakEntity<Workbench>,
    explained: bool,
) -> Stateful<Div> {
    let mut about = mark.mark.description.clone();
    if let Some((_, title)) = &action.only {
        about.push_str(&format!("\nClick: {title}"));
    }
    div()
        .id(SharedString::from(format!(
            "{id}:{:?}:{}",
            click.document, click.revision
        )))
        .size_full()
        .when(explained, |button| {
            button.tooltip(move |window, cx| Tooltip::new(about.clone()).build(window, cx))
        })
        .block_mouse_except_scroll()
        .cursor(CursorStyle::PointingHand)
        .on_click(move |_, window, cx| {
            let _ = workbench.update(cx, |this, cx| {
                this.activated(&id);
                match &action.only {
                    Some((command, _)) => {
                        this.execute(command, Some(&serde_json::json!(click)), window, cx);
                    }
                    None => this.open_context_menu(
                        MenuContext::Gutter(action.kind.clone()),
                        gpui::point(bounds.left(), bounds.bottom()),
                        Some(MenuOrigin::Gutter(click)),
                        window,
                        cx,
                    ),
                }
            });
        })
}
