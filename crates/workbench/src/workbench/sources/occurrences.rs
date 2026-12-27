//! Marks where the name at the caret is mentioned, behind the text and along the
//! scroll bar.

use super::*;

/// How much colour the marks have. A place that changes the value has more.
const READ: f32 = 0.13;
const WRITE: f32 = 0.28;
const ALONG_BAR: f32 = 0.5;

/// How many places automation sees.
const DESCRIBED: usize = 32;

/// The marks of one editor.
pub(super) struct Occurrences {
    places: RangeDecorationCollection,
    along_bar: OverviewRulerDecorationCollection,
    /// What is marked, and the change of the theme after which it was coloured.
    shown: Option<(Rc<[Occurrence]>, u32)>,
}

impl Occurrences {
    pub(super) fn new(input: &Entity<EditorState>, cx: &mut App) -> Self {
        let (places, along_bar) = input.update(cx, |input, cx| {
            let places = input.create_range_decorations_collection(Vec::new(), cx);
            let along_bar = input.create_overview_ruler_decorations_collection(Vec::new(), cx);
            (places, along_bar)
        });
        Self {
            places,
            along_bar,
            shown: None,
        }
    }

    /// Marks `places` of the text that the editor has now.
    pub(super) fn show(&mut self, places: Option<Rc<[Occurrence]>>, cx: &mut App) {
        let theme = theme_changes();
        let is_same = match (&self.shown, &places) {
            (Some((shown, change)), Some(places)) => Rc::ptr_eq(shown, places) && *change == theme,
            (shown, places) => shown.is_none() && places.is_none(),
        };
        if is_same {
            return;
        }
        let color = cx.theme().info;
        let marked = places.as_deref().unwrap_or_default().iter();
        let fills = marked.clone().map(|place| {
            let share = if place.writes { WRITE } else { READ };
            RangeDecoration::new(place.range.clone())
                .with_style(RangeDecorationStyle::Fill)
                .with_color(color.opacity(share))
        });
        let along_bar = marked.map(|place| {
            OverviewRulerDecoration::new(place.range.clone())
                .with_lane(OverviewRulerLane::Center)
                .with_color(color.opacity(ALONG_BAR))
        });
        self.places.set(fills.collect(), cx);
        self.along_bar.set(along_bar.collect(), cx);
        self.shown = places.map(|places| (places, theme));
    }

    /// The first marked places as lines and columns, for example
    /// `2:5 4:9 writes`.
    pub(super) fn describe(&self, text: &Rope) -> String {
        let places = self.shown.iter().flat_map(|(places, _)| places.iter());
        let places = places.take(DESCRIBED);
        let describe = |place: &Occurrence| {
            let at = text.offset_to_position(place.range.start);
            let writes = if place.writes { " writes" } else { "" };
            format!("{}:{}{writes}", at.line + 1, at.character + 1)
        };
        places.map(describe).collect::<Vec<_>>().join(" ")
    }
}
