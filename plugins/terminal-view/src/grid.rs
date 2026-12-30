//! Draws the screen of a terminal: rows of characters in cells of one size.

use std::rc::Rc;

use gpui::{
    AnyElement, App, AvailableSpace, BorderStyle, Bounds, CursorStyle, Div, Font, FontFeatures,
    FontStyle, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Point, ShapedLine, Size, Stateful, StatefulInteractiveElement as _, StrikethroughStyle,
    Styled as _, TextAlign, TextRun, UnderlineStyle, Window, canvas, component::ActiveTheme as _,
    div, fill, outline, point, size,
};
use retrowork_platform::ModuleGuard;
use retrowork_terminal::{
    Color, Cursor, CursorShape, Flags, Look, NamedColor, Part, Picture, Screen, Target, TermMode,
    WindowSize,
};
use retrowork_workbench::{
    px,
    semantics::{Control, Role},
    views::Observer,
};

use crate::{colors::Colors, pointer::Pointer};

/// The size of the characters, like those in the output of builds.
const TEXT: f32 = 12.5;

/// The most characters of the screen that automation sees.
const MOST_TEXT: usize = 8_000;

/// Passes on that the user follows a link.
pub(crate) type Follow = Rc<dyn Fn(&Target, &mut Window, &mut App)>;

/// The font of a terminal, the size of a cell and where the first one is.
struct Letters {
    font: Font,
    cell: Size<Pixels>,
    origin: Point<Pixels>,
}

/// A screen that is ready to be painted.
struct Laid {
    /// What is behind the text, from back to front.
    fields: Vec<(Bounds<Pixels>, Hsla)>,
    text: Vec<(Point<Pixels>, ShapedLine)>,
    /// Lines around or beside the character at the cursor.
    cursor: Option<(Bounds<Pixels>, Hsla, bool)>,
    /// Links, and what automation sees.
    controls: Vec<AnyElement>,
}

impl Letters {
    fn of(origin: Point<Pixels>, window: &Window, cx: &App) -> Self {
        let font = Font {
            // Every character stays in its cell.
            features: FontFeatures::disable_ligatures(),
            ..gpui::font(cx.theme().mono_font_family.clone())
        };
        let run = TextRun {
            len: 1,
            font: font.clone(),
            color: cx.theme().foreground,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let letter = window
            .text_system()
            .shape_line("0".into(), px(TEXT), &[run], None);
        // The lines that programs draw with characters join only when rows are as
        // high as the font.
        let height = (letter.ascent + letter.descent).ceil();
        Self {
            font,
            cell: size(letter.width.max(px(1.)), height.max(px(1.))),
            origin,
        }
    }

    /// How many cells fit into `space`.
    fn fit(&self, space: Size<Pixels>) -> WindowSize {
        let count = |space: Pixels, cell: Pixels| (space / cell).floor().clamp(2., 1000.) as u16;
        WindowSize {
            num_cols: count(space.width, self.cell.width),
            num_lines: count(space.height, self.cell.height),
            cell_width: f32::from(self.cell.width).round() as u16,
            cell_height: f32::from(self.cell.height).round() as u16,
        }
    }

    /// The place of `columns` cells. Fields beside each other leave no gap.
    fn field(&self, row: usize, column: usize, width: usize) -> Bounds<Pixels> {
        let (left, right) = (self.at(row, column), self.at(row, column + width));
        let width = right.x.floor() - left.x.floor();
        Bounds::new(point(left.x.floor(), left.y), size(width, self.cell.height))
    }

    fn at(&self, row: usize, column: usize) -> Point<Pixels> {
        let (right, down) = (column as f32, row as f32);
        self.origin + point(self.cell.width * right, self.cell.height * down)
    }

    fn shape(
        &self,
        text: &str,
        width: usize,
        look: &Look,
        color: Hsla,
        window: &Window,
    ) -> ShapedLine {
        let has = |flag| look.flags.contains(flag);
        let is_underlined = look.flags.intersects(Flags::ALL_UNDERLINES);
        let mut font = self.font.clone();
        if has(Flags::BOLD) {
            font.weight = FontWeight::BOLD;
        }
        if has(Flags::ITALIC) {
            font.style = FontStyle::Italic;
        }
        let run = TextRun {
            len: text.len(),
            font,
            color,
            background_color: None,
            underline: is_underlined.then(|| UnderlineStyle {
                thickness: gpui::px(1.),
                color: Some(color),
                wavy: has(Flags::UNDERCURL),
            }),
            strikethrough: has(Flags::STRIKEOUT).then(|| StrikethroughStyle {
                thickness: gpui::px(1.),
                color: Some(color),
            }),
        };
        // A wide character has a part of its own.
        let is_wide = text.chars().count() < width;
        let cell = (!is_wide).then_some(self.cell.width);
        (window.text_system()).shape_line(text.to_owned().into(), px(TEXT), &[run], cell)
    }
}

/// The cells of `screen`, as many as there is room for.
pub(crate) fn grid(
    screen: Screen,
    pointer: Pointer,
    has_keyboard: bool,
    (observer, guard): (Observer, ModuleGuard),
    follow: Follow,
) -> impl IntoElement {
    let (followed, painted) = ((screen.clone(), pointer.clone()), guard.clone());
    canvas(
        move |bounds, window, cx| {
            let laid = guard.call(|| {
                let letters = Letters::of(bounds.origin, window, cx);
                let colors = Colors::of(cx.theme());
                screen.set_colors(colors.plain());
                screen.fit(letters.fit(bounds.size));
                let picture = screen.picture();
                pointer.drawn(&picture, bounds, letters.cell);
                let gets_keys = has_keyboard && window.is_window_active();
                let mut laid = lay_out(&picture, &letters, &colors, gets_keys, window, cx);
                // A program that wants the mouse gets the clicks.
                let links = if picture.mode.intersects(TermMode::MOUSE_MODE) {
                    Vec::new()
                } else {
                    screen.links(&picture)
                };
                let text = picture.text().chars().take(MOST_TEXT).collect::<String>();
                let seen = Control::new("screen", Role::TextField, "Terminal")
                    .value(text)
                    .focused(has_keyboard);
                let seen = div()
                    .size_full()
                    .child(observer.observe(seen))
                    .into_any_element();
                laid.control(seen, bounds, window, cx);
                for (number, link) in links.iter().enumerate() {
                    for (index, (row, columns)) in link.cells.iter().enumerate() {
                        let seen = (index == 0).then(|| {
                            let control = format!("link.{number}");
                            observer.observe(Control::new(control, Role::Button, &link.name))
                        });
                        let id = number * 100 + index;
                        let button = link_button(id, &link.target, &screen, (&follow, &guard), cx)
                            .children(seen);
                        let bounds = letters.field(*row, columns.start, columns.len());
                        laid.control(button.into_any_element(), bounds, window, cx);
                    }
                }
                laid
            });
            laid.ok()
        },
        move |bounds, laid, window, cx| {
            let (screen, pointer) = followed;
            let _ = painted.call(|| {
                pointer.follow(&screen, bounds, &painted, window);
                if let Some(laid) = laid {
                    laid.paint(window, cx);
                }
            });
        },
    )
    .size_full()
}

fn lay_out(
    picture: &Picture,
    letters: &Letters,
    colors: &Colors,
    gets_keys: bool,
    window: &Window,
    cx: &App,
) -> Laid {
    let mut laid = Laid {
        fields: Vec::new(),
        text: Vec::new(),
        cursor: None,
        controls: Vec::new(),
    };
    for (row, parts) in picture.rows.iter().enumerate() {
        for Part {
            column,
            width,
            text,
            look,
        } in parts
        {
            let field = letters.field(row, *column, *width);
            laid.fields
                .extend(colors.behind(look.background).map(|color| (field, color)));
            if look.is_selected {
                laid.fields.push((field, cx.theme().selection));
            }
            let mut color = colors.text(look.text, look.background);
            if look.flags.contains(Flags::DIM) {
                color = color.opacity(0.65);
            }
            let line = letters.shape(text, *width, look, color, window);
            laid.text.push((letters.at(row, *column), line));
        }
    }
    if let Some(cursor) = &picture.cursor {
        laid.cursor(cursor, letters, colors, gets_keys, window, cx);
    }
    laid
}

/// A line under a part of a link that follows it when it is clicked.
fn link_button(
    id: usize,
    target: &Target,
    screen: &Screen,
    (follow, guard): (&Follow, &ModuleGuard),
    cx: &App,
) -> Stateful<Div> {
    let (target, screen) = (target.clone(), screen.clone());
    let (follow, guard) = (Rc::clone(follow), guard.clone());
    div()
        .id(("terminal-link", id))
        .size_full()
        .border_b_1()
        .border_color(cx.theme().muted_foreground.opacity(0.6))
        .hover(|style| style.border_color(cx.theme().link))
        .cursor(CursorStyle::PointingHand)
        .on_click(move |_, window, cx| {
            // The press may have selected something instead.
            if guard.call(|| screen.selected_text().is_none()) == Ok(true) {
                follow(&target, window, cx);
            }
        })
}

impl Laid {
    /// Shows where the program writes next: as a full block only while it gets
    /// the keyboard.
    fn cursor(
        &mut self,
        cursor: &Cursor,
        letters: &Letters,
        colors: &Colors,
        gets_keys: bool,
        window: &Window,
        cx: &App,
    ) {
        let color = cx.theme().foreground;
        let mut field = letters.field(cursor.row, cursor.column, cursor.width);
        match cursor.shape {
            _ if !gets_keys => self.cursor = Some((field, color.opacity(0.6), true)),
            CursorShape::Beam => {
                field.size.width = px(2.);
                self.cursor = Some((field, color, false));
            }
            CursorShape::Underline => {
                field.origin.y += field.size.height - px(2.);
                field.size.height = px(2.);
                self.cursor = Some((field, color, false));
            }
            _ => {
                self.fields.push((field, color));
                let look = Look {
                    text: Color::Named(NamedColor::Background),
                    background: Color::Named(NamedColor::Foreground),
                    flags: Flags::empty(),
                    is_selected: false,
                };
                let over = colors.text(look.text, look.background);
                let line = letters.shape(&cursor.text, cursor.width, &look, over, window);
                (self.text).push((letters.at(cursor.row, cursor.column), line));
            }
        }
    }

    /// Puts `element` over the text at `bounds`.
    fn control(
        &mut self,
        mut element: AnyElement,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let space = bounds.size.map(AvailableSpace::Definite);
        element.prepaint_as_root(bounds.origin, space, window, cx);
        self.controls.push(element);
    }

    fn paint(mut self, window: &mut Window, cx: &mut App) {
        for (field, color) in self.fields {
            window.paint_quad(fill(field, color));
        }
        for (origin, line) in &self.text {
            // Painting fails only for a glyph that the font cannot draw.
            let _ = line.paint(
                *origin,
                line.ascent + line.descent,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        match self.cursor {
            Some((field, color, true)) => {
                window.paint_quad(outline(field, color, BorderStyle::Solid));
            }
            Some((field, color, false)) => window.paint_quad(fill(field, color)),
            None => {}
        }
        for control in &mut self.controls {
            control.paint(window, cx);
        }
    }
}
