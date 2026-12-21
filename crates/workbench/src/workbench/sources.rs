//! Source documents backed by the native editor's buffer, selection and undo history.
//!
//! The editor reports its cursor and selection to the document's editing session, for
//! commands that act on it, and underlines the diagnostics that the session
//! carries. Diagnostics are placed again after every edit, so their offsets
//! always fall inside the current text.
//!
//! The editor highlights a document with the Tree-sitter grammar named by its
//! model. It reparses only the edited region, within a short budget on the UI
//! thread and otherwise in the background, and discards a background result
//! whose text has since changed. Closing the document drops the editor and
//! with it the parser, its tree and any pending parse.

mod definition;
mod gutter;

use super::{find::SearchBar, *};
use gpui::component::{
    ActiveTheme as _, Rope,
    highlighter::{Diagnostic as EditorDiagnostic, DiagnosticSeverity},
    input::{
        AutoClosingPair, Editor, EditorState, InputEditsEvent, Position, RangeDecoration,
        RangeDecorationCollection, RangeDecorationStyle, RopeExt, SyntaxContext, TabSize,
        TextDecoration, TextDecorationCollection, language_config::LanguageConfig,
        set_language_config,
    },
};
use retrowork_platform::{
    DocumentId, Indentation, Reveal, Severity, SourceLanguage, SourceLanguages, SourceModel,
    TextPoint,
    brackets::{MAX_SCANNED_BYTES, matching_bracket},
    document_session::{
        Diagnostic, DocumentSession, SemanticColor, SemanticHighlighting, SemanticKind, SourceEdit,
    },
};
use std::sync::Arc;

/// Editor state retained only while its document remains open.
pub(super) struct SourceEditor {
    pub(super) input: Entity<EditorState>,
    /// Find, Replace and Go to Line.
    pub(super) bar: SearchBar,
    read_only: bool,
    text: Arc<str>,
    language: Option<&'static str>,
    match_brackets: bool,
    reveal: Option<Reveal>,
    /// The indentation the editor was last given.
    indentation: Option<Indentation>,
    /// How many session replacements the editor has shown.
    replacements: u64,
    /// The diagnostics in the editor and the session revision they were
    /// placed for.
    diagnostics: Option<(Rc<[Diagnostic]>, u64)>,
    semantic: Option<TextDecorationCollection>,
    semantic_colors: Option<(Rc<[SemanticColor]>, ThemeMode)>,
    brackets: BracketMatch,
    gutter: Option<gutter::SourceGutter>,
    _observation: Subscription,
    _edits: Subscription,
}
/// Reports where the editor is pointing for commands that act on source.
pub(super) fn report_session_selection(
    platform: &Platform,
    id: DocumentId,
    state: &EditorState,
    cursor: TextPoint,
) {
    if let Some(session) =
        (platform.shell().document(id)).and_then(|document| document.provider.analysis_session())
    {
        session.set_selection(cursor, state.selected_range());
    }
}

fn report_selection(
    platform: &mut Platform,
    id: DocumentId,
    state: &EditorState,
    cursor: TextPoint,
) {
    report_session_selection(platform, id, state, cursor);
    platform.shell_mut().set_cursor(id, cursor);
    platform
        .shell_mut()
        .set_text_selected(id, !state.selected_range().is_empty());
}
/// Whether a bracket is just before or just after `cursor`.
fn next_to_bracket(text: &Rope, cursor: usize) -> bool {
    // Brackets are ASCII, so a byte of a longer character never matches.
    let bracket = |byte: Option<u8>| byte.is_some_and(|byte| b"()[]{}".contains(&byte));
    bracket(text.bytes_at(cursor).prev()) || bracket(text.bytes_at(cursor).next())
}

/// The brackets the editor marks as a pair, with what they were found for.
#[derive(Default)]
struct BracketMatch {
    marks: Option<RangeDecorationCollection>,
    /// The cursor the pair was found for; cleared when the text changes.
    cursor: Option<usize>,
    /// Byte offsets of the opening and closing bracket.
    pair: Option<(usize, usize)>,
}

/// Semantic foregrounds chosen for contrast on the light and dark editor surfaces.
fn semantic_color(kind: SemanticKind, mode: ThemeMode) -> gpui::Hsla {
    let (light, dark) = match kind {
        SemanticKind::Type => (0x006b6b, 0x62dacf),
        SemanticKind::Trait => (0x3053a5, 0x93afff),
        SemanticKind::Function => (0x70438e, 0xd0a8f0),
        SemanticKind::Macro => (0x854807, 0xf5bc73),
        SemanticKind::Mutable => (0x9f2863, 0xff9bd1),
        SemanticKind::Lifetime => (0x496312, 0xb6d87b),
        SemanticKind::Unsafe => (0xa3291c, 0xff9d8b),
    };
    gpui::rgb(if mode == ThemeMode::Dark { dark } else { light }).into()
}

/// The editor can show input-method preedit before it reports a session edit.
fn semantic_for_text(session: &DocumentSession, displayed: &Rope) -> Option<SemanticHighlighting> {
    match session.semantic_highlighting()? {
        SemanticHighlighting::Colors(_) if displayed != &session.text() => None,
        highlighting => Some(highlighting),
    }
}

impl Workbench {
    /// Keeps editor cursor, selection and scrolling independent of streaming output.
    pub(super) fn render_source(
        &mut self,
        target: ViewTarget,
        model: SourceModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ViewTarget::Document(id) = target else {
            return self.hint("source", "Source content requires a document");
        };
        let table_focus = self.focused_component_table(window, cx);
        let definition = self
            .platform
            .shell()
            .document(id)
            .filter(|document| document.provider.analysis_session().is_some())
            .and_then(|_| {
                self.platform
                    .services()
                    .get::<retrowork_platform::SourceDefinition>()
            });
        let definition_hint = definition.as_ref().is_some_and(|definition| {
            self.platform
                .command_disabled_reason(&definition.0, None)
                .is_none()
        });
        self.source_editors
            .retain(|id, _| self.platform.shell().document(*id).is_some());
        let editor = self.source_editors.entry(id).or_insert_with(|| {
            let input = cx.new(|cx| {
                EditorState::new(window, cx)
                    .line_number(true)
                    .soft_wrap(false)
                    // The component's search panel has no whole-word or
                    // regular-expression option; the workbench's bar drives
                    // its search engine instead and takes the shortcuts.
                    .searchable(false)
            });
            let mut previous = None;
            let edits = cx.subscribe_in(
                &input,
                window,
                move |this, _, event: &InputEditsEvent, window, cx| {
                    if !event.edits().is_empty() && this.shutdown.is_none() {
                        if let Some(editor) = this.source_editors.get_mut(&id) {
                            editor.brackets.cursor = None;
                            editor.clear_semantic(cx);
                        }
                        this.refresh_search(id, false, cx);
                        let edits: Vec<_> = event
                            .edits()
                            .iter()
                            .map(|(edit, text)| SourceEdit {
                                old_range: edit.start_byte..edit.old_end_byte,
                                new_end: edit.new_end_byte,
                                text: text.clone(),
                            })
                            .collect();
                        let _ = this.platform.source_edits(id, &edits);
                        if this
                            .platform
                            .shell()
                            .source_choices()
                            .is_some_and(|list| list.document == id)
                            && let Some(editor) = this.source_editors.get(&id)
                        {
                            let state = editor.input.read(cx);
                            report_selection(
                                &mut this.platform,
                                id,
                                state,
                                text_point_at(state.text(), state.cursor()),
                            );
                        }
                        this.after_change(window, cx);
                    }
                },
            );
            let observation = cx.observe_in(&input, window, move |this, input, window, cx| {
                let state = input.read(cx);
                let current = (
                    state.selected_range(),
                    state.is_selection_reversed(),
                    state.scroll_offset(),
                    state.focus_handle(cx).is_focused(window),
                );
                let has_semantic = this
                    .platform
                    .shell()
                    .document(id)
                    .and_then(|document| document.provider.analysis_session())
                    .is_some_and(|session| {
                        matches!(
                            semantic_for_text(&session, state.text()),
                            Some(SemanticHighlighting::Colors(_))
                        )
                    });
                if previous.as_ref() != Some(&current) {
                    previous = Some(current);
                    report_selection(
                        &mut this.platform,
                        id,
                        state,
                        text_point_at(state.text(), state.cursor()),
                    );
                    // A native edit may notify its new caret before the edit
                    // batch reaches the session. Refresh from the edit handler
                    // once the caret and session describe the same text.
                    if this
                        .platform
                        .shell()
                        .source_choices()
                        .is_some_and(|list| list.document == id)
                        && this
                            .platform
                            .shell()
                            .document(id)
                            .and_then(|document| document.provider.analysis_session())
                            .is_some_and(|session| session.text() == *state.text())
                    {
                        this.refresh_source_choices();
                    }
                    cx.notify();
                }
                if let Some(editor) = this.source_editors.get_mut(&id)
                    && has_semantic != editor.semantic_colors.is_some()
                {
                    if !has_semantic {
                        editor.clear_semantic(cx);
                    }
                    cx.notify();
                }
            });
            SourceEditor {
                input,
                bar: SearchBar::new(id, window, cx),
                read_only: false,
                text: Arc::from(""),
                language: None,
                match_brackets: false,
                reveal: None,
                indentation: None,
                replacements: 0,
                diagnostics: None,
                semantic: None,
                semantic_colors: None,
                brackets: BracketMatch::default(),
                gutter: None,
                _observation: observation,
                _edits: edits,
            }
        });
        if editor.indentation != Some(model.style.indentation) {
            let Indentation { width, tabs, .. } = model.style.indentation;
            editor.input.update(cx, |input, cx| {
                input.set_tab_size(
                    TabSize {
                        tab_size: width,
                        hard_tabs: tabs,
                    },
                    cx,
                )
            });
            editor.indentation = Some(model.style.indentation);
        }
        if editor.language != model.language {
            let rules = model
                .language
                .and_then(|name| self.platform.services().get::<SourceLanguages>()?.get(name));
            if let Some(rules) = &rules {
                configure_language(rules, cx);
            }
            editor.input.update(cx, |input, cx| {
                input.set_highlighter(model.language.unwrap_or_default(), cx)
            });
            editor.language = model.language;
            editor.match_brackets = rules.is_some_and(|rules| rules.match_brackets);
            editor.brackets.cursor = None;
        }
        if !Arc::ptr_eq(&editor.text, &model.text) {
            editor.input.update(cx, |input, cx| {
                let text = model.editing.as_ref().map_or_else(
                    || model.text.to_string(),
                    |session| session.text().to_string(),
                );
                input.set_value(text, window, cx);
            });
            editor.text = model.text.clone();
            editor.brackets.cursor = None;
            editor.reveal = None;
            editor.replacements = model.editing.as_ref().map_or(0, |s| s.replacements());
        }
        if editor.reveal != model.reveal {
            if let Some(Reveal { point, .. }) = model.reveal {
                editor.input.update(cx, |input, cx| {
                    input.set_cursor_position(editor_position(point), window, cx)
                });
                // Revealing the source moves the caret and focuses the editor.
                // A focused table must keep receiving navigation keys.
                if let Some(focus) = table_focus {
                    focus.focus(window, cx);
                }
            }
            editor.reveal = model.reveal;
        }
        // The click left the keyboard with the window. While the source was
        // loading, the user may have given it to another control.
        if self.clicked_tab == Some(id) && model.editing.is_some() {
            self.clicked_tab = None;
            if self.focus.is_focused(window) {
                (editor.input).update(cx, |input, cx| input.focus(window, cx));
            }
        }
        let protected = model
            .editing
            .as_ref()
            .is_some_and(|session| session.edits_protected());
        let editable = model.editing.is_some() && !protected;
        let read_only = !editable;
        if editor.read_only != read_only {
            editor.read_only = read_only;
            editor
                .input
                .update(cx, |input, cx| input.set_readonly(read_only, cx));
        }
        editor.bar.set_editable(editable);
        if let Some(session) = &model.editing {
            editor.show_replacement(session, window, cx);
            editor.show_diagnostics(session, cx);
        }
        let semantic = self
            .platform
            .shell()
            .document(id)
            .and_then(|document| document.provider.analysis_session())
            .and_then(|session| semantic_for_text(&session, editor.input.read(cx).text()));
        editor.show_semantic(semantic.as_ref(), cx);
        let clickable = self.platform.has_gutter_handlers();
        let gutter = match model
            .editing
            .as_ref()
            .map(|session| (session, session.gutter_marks()))
        {
            Some((session, marks)) if clickable || !marks.is_empty() => {
                let gutter = editor
                    .gutter
                    .get_or_insert_with(|| gutter::SourceGutter::new(&editor.input, cx));
                let menus = self
                    .platform
                    .contributions()
                    .menu_contexts()
                    .into_iter()
                    .filter_map(|context| match context {
                        retrowork_platform::MenuContext::Gutter(kind) => Some(kind.clone()),
                        _ => None,
                    })
                    .collect();
                gutter.show(marks, session.revision(), menus, &editor.input, cx);
                Some(gutter.controls(id, &editor.input, &self.frame, cx.weak_entity(), clickable))
            }
            _ => {
                if let Some(gutter) = editor.gutter.take() {
                    gutter.remove(cx);
                }
                None
            }
        };
        let matched = editor.show_brackets(cx);
        let state = editor.input.read(cx);
        let cursor = state.cursor();
        if let Some(caret) = state.range_to_bounds(&(cursor..cursor)) {
            let caret = gpui::Bounds::new(caret.origin, gpui::size(px(2.), caret.size.height));
            Probe::new("doc.caret", Role::Text, "Caret").record(
                &self.frame,
                caret,
                state.input_bounds(),
            );
        }
        let bar = editor.bar.view(id, state);
        let position = text_point_at(state.text(), cursor);
        // A reveal or text replacement can move the editor before the
        // observation reports its new position.
        report_selection(&mut self.platform, id, state, position);
        let selected = state.selected_text().chars().take(4096).collect::<String>();
        let current = state
            .text()
            .slice_line(position.line - 1)
            .chars()
            .take(4096)
            .collect::<String>();
        // One line per underlined diagnostic: severity, start and message.
        let diagnostics = (state
            .diagnostics()
            .into_iter()
            .flat_map(|shown| shown.iter()))
        .map(|entry| {
            let start = entry.diagnostic.range.start;
            format!(
                "{:?} {}:{} {}",
                entry.diagnostic.severity,
                start.line + 1,
                start.character + 1,
                entry.diagnostic.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
        let save = model.editing.as_ref().map(|session| session.status());
        let save_label = save.as_ref().map_or("Read-only".to_owned(), |status| {
            if protected {
                "File update in progress".to_owned()
            } else if status.saving {
                "Saving…".to_owned()
            } else if let Some(change) = &status.external {
                change.to_string()
            } else if status.dirty {
                "Modified".to_owned()
            } else {
                "Saved".to_owned()
            }
        });
        let language = state.language_name();
        let save_error = save.as_ref().and_then(|status| status.error.as_deref());
        // The state stays first and may be cut short; the place after it
        // never is. The full text of a long state is in the tooltip.
        let shown_state = if !model.message.is_empty() {
            render::compact_paths(&model.message).into_owned()
        } else if save_error.is_some() {
            "Save failed".to_owned()
        } else {
            render::compact_paths(&save_label).into_owned()
        };
        let severity = if save_error.is_some() {
            Some(Severity::Error)
        } else if save
            .as_ref()
            .is_some_and(|status| status.external.is_some())
        {
            Some(Severity::Warning)
        } else {
            None
        };
        let indentation = model.style.indentation;
        let mut place = format!(" · Ln {}, Col {}", position.line, position.column);
        if !language.is_empty() {
            place.push_str(&format!(" · {language}"));
        }
        let kind = if indentation.tabs { "Tabs" } else { "Spaces" };
        place.push_str(&format!(" · {kind}: {}", indentation.width));
        let reduced = matches!(semantic, Some(SemanticHighlighting::Reduced));
        if reduced {
            place.push_str(" · Syntax only");
        }
        let status = format!("{shown_state}{place}");
        let indentation = indentation.to_string();
        let hint = definition_hint.then(|| definition::hint(cx));
        let details = [
            (!model.message.is_empty()).then(|| model.message.clone()),
            save_error.map(str::to_owned),
            save.as_ref()
                .and_then(|status| status.external.as_ref())
                .map(ToString::to_string),
            Some(format!("Indentation: {indentation}")),
            reduced.then(|| "Syntax only: the file exceeds the semantic highlighting limit".into()),
            hint.map(str::to_owned),
        ];
        let details = details.into_iter().flatten().collect::<Vec<_>>().join("\n");
        // What the editor laid out, not what was asked for.
        let font = format!(
            "{} {}px, rows {}px",
            if model.style.font_family.is_empty() {
                cx.theme().mono_font_family.to_string()
            } else {
                model.style.font_family.clone()
            },
            model.style.font_size,
            state.line_height().map_or(0., f32::from)
        );
        let bar = bar.map(|view| Self::render_bar(&self.frame, view, window, cx));
        let gesture = definition_hint.then(|| definition::affordance(&editor.input, &self.frame));
        div()
            .flex()
            .flex_col()
            .size_full()
            .on_action(cx.listener(Self::on_escape(id)))
            .children(bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .when_some(definition, |div, definition| {
                        div.capture_any_mouse_down(cx.listener(move |this, event, window, cx| {
                            this.follow_definition(id, &definition.0, event, window, cx);
                        }))
                        .on_modifiers_changed(|_, window, _| window.refresh())
                    })
                    .child(
                        Editor::new(&editor.input)
                            .when(!model.style.font_family.is_empty(), |editor| {
                                editor.font_family(model.style.font_family.clone())
                            })
                            // The editor moves its cursor on a right-click and
                            // then asks for a menu. The workbench shows the
                            // contributed one; the empty one returned here
                            // keeps the component's own menu hidden.
                            .context_menu({
                                let owner = cx.weak_entity();
                                move |empty, window, cx| {
                                    let _ = owner.update(cx, |this, cx| {
                                        this.editor_right_clicked(window, cx)
                                    });
                                    empty
                                }
                            })
                            .text_size(px(model.style.font_size as f32))
                            .readonly(!editable)
                            .appearance(false)
                            .bordered(false)
                            .h(gpui::relative(1.)),
                    )
                    .children(gutter)
                    .children(gesture)
                    .child(
                        Probe::new("doc.source", Role::TextField, "Source")
                            .value(current)
                            .focused(state.focus_handle(cx).is_focused(window))
                            .element(&self.frame),
                    ),
            )
            .child(
                div()
                    .id("doc.footer")
                    .relative()
                    .flex()
                    .items_center()
                    .text_color(text_muted())
                    .tooltip(render::probed_tooltip(
                        details,
                        "doc.position.tooltip",
                        &self.frame,
                    ))
                    .children(severity.and_then(|severity| {
                        render::severity_mark(
                            severity,
                            "doc.save-state.severity".into(),
                            &self.frame,
                        )
                        .map(|mark| mark.mr_1())
                    }))
                    .child(div().min_w_0().truncate().child(shown_state))
                    .child(div().flex_none().whitespace_nowrap().child(place))
                    .when_some(hint, |div, hint| {
                        div.child(
                            Probe::new("doc.definition-gesture", Role::Text, hint)
                                .element(&self.frame),
                        )
                    })
                    .child(Probe::new("doc.position", Role::Text, status).element(&self.frame))
                    .child(
                        Probe::new("doc.language", Role::Text, "Language")
                            .value(language.to_string())
                            .element(&self.frame),
                    )
                    .child(
                        Probe::new(
                            "doc.save-state",
                            Role::Text,
                            if model.message.is_empty() {
                                save_error.unwrap_or(&save_label)
                            } else {
                                &model.message
                            },
                        )
                        .element(&self.frame),
                    )
                    .child(
                        Probe::new("doc.indentation", Role::Text, "Indentation")
                            .value(indentation)
                            .element(&self.frame),
                    )
                    .child(
                        Probe::new("doc.font", Role::Text, "Font")
                            .value(font)
                            .element(&self.frame),
                    )
                    .child(
                        Probe::new("doc.selection", Role::Text, "Selected text")
                            .value(selected)
                            .element(&self.frame),
                    )
                    .child(
                        Probe::new("doc.diagnostics", Role::Text, "Diagnostics")
                            .value(diagnostics)
                            .element(&self.frame),
                    )
                    .child(
                        Probe::new("doc.brackets", Role::Text, "Matching brackets")
                            .value(matched)
                            .element(&self.frame),
                    ),
            )
            .into_any_element()
    }
}

impl SourceEditor {
    /// Shows text that a tool put in the session as one undoable edit, with
    /// the cursor where the tool asked for it, or else kept where it was. The editor reports the edit back; the
    /// session recognises its own text and does not count it again.
    fn show_replacement(
        &mut self,
        session: &DocumentSession,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) {
        let count = session.replacements();
        if count == self.replacements {
            return;
        }
        self.replacements = count;
        self.brackets.cursor = None;
        let text = session.text().to_string();
        let cursor = session.replacement_cursor();
        self.input.update(cx, |input, cx| {
            let kept = input.cursor_position();
            input.replace_all(text, window, cx);
            let cursor = cursor.map_or(kept, editor_position);
            input.set_cursor_position(cursor, window, cx);
        });
    }

    /// Marks the bracket at the cursor and its partner when enabled, and
    /// returns their `line:column` places, or an empty string when the cursor
    /// is not at a matched bracket. The pair is looked for again only after the
    /// cursor or the text moved.
    fn show_brackets(&mut self, cx: &mut Context<Workbench>) -> String {
        let state = self.input.read(cx);
        let cursor = state.cursor();
        if self.brackets.cursor != Some(cursor) {
            self.brackets.cursor = Some(cursor);
            let pair = match state.text() {
                // Nothing is copied unless a bracket is next to the cursor.
                text if self.match_brackets
                    && text.len() <= MAX_SCANNED_BYTES
                    && next_to_bracket(text, cursor) =>
                {
                    matching_bracket(&text.to_string(), cursor)
                }
                _ => None,
            };
            if pair != self.brackets.pair {
                self.brackets.pair = pair;
                self.mark_brackets(pair, cx);
            }
        }
        let Some((open, close)) = self.brackets.pair else {
            return String::new();
        };
        let text = self.input.read(cx).text();
        let place = |offset| {
            let position = text.offset_to_position(offset);
            format!("{}:{}", position.line + 1, position.character + 1)
        };
        format!("{} {}", place(open), place(close))
    }

    /// Fills the background of the two brackets of `pair`, or clears the marks.
    fn mark_brackets(&mut self, pair: Option<(usize, usize)>, cx: &mut Context<Workbench>) {
        let marks = self.brackets.marks.get_or_insert_with(|| {
            self.input.update(cx, |input, cx| {
                input.create_range_decorations_collection(Vec::new(), cx)
            })
        });
        let color = cx.theme().primary.opacity(0.35);
        let decorations = pair
            .into_iter()
            .flat_map(|(open, close)| [open, close])
            .map(|at| {
                RangeDecoration::new(at..at + 1)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        marks.set(decorations, cx);
    }

    /// Clears tracked ranges before the next frame of the changed buffer.
    pub(super) fn clear_semantic(&mut self, cx: &mut Context<Workbench>) {
        if self.semantic_colors.take().is_some()
            && let Some(collection) = &self.semantic
        {
            collection.clear(cx);
        }
    }

    /// Projects current semantic ranges over the editor's syntax foregrounds.
    fn show_semantic(
        &mut self,
        highlighting: Option<&SemanticHighlighting>,
        cx: &mut Context<Workbench>,
    ) {
        let Some(SemanticHighlighting::Colors(colors)) = highlighting else {
            self.clear_semantic(cx);
            return;
        };
        let mode = cx.theme().mode;
        if self
            .semantic_colors
            .as_ref()
            .is_some_and(|(shown, theme)| Rc::ptr_eq(shown, colors) && *theme == mode)
        {
            return;
        }
        let decorations = colors
            .iter()
            .map(|color| {
                TextDecoration::new(
                    color.range.clone(),
                    gpui::HighlightStyle {
                        color: Some(semantic_color(color.kind, mode)),
                        ..Default::default()
                    },
                )
            })
            .collect();
        if let Some(collection) = &self.semantic {
            collection.set(decorations, cx);
        } else {
            self.semantic = Some(self.input.update(cx, |input, cx| {
                input.create_decorations_collection(decorations, cx)
            }));
        }
        self.semantic_colors = Some((Rc::clone(colors), mode));
    }

    /// Places the session's diagnostics in the editor when they or the text
    /// changed since they were placed. Lines past the end of the text are
    /// moved to its last line; the editor clamps columns itself.
    fn show_diagnostics(&mut self, session: &DocumentSession, cx: &mut Context<Workbench>) {
        let current = (session.diagnostics(), session.revision());
        if (self.diagnostics.as_ref()).is_some_and(|(shown, revision)| {
            Rc::ptr_eq(shown, &current.0) && *revision == current.1
        }) {
            return;
        }
        self.input.update(cx, |input, cx| {
            let text = input.text().clone();
            let last = text.lines_len().saturating_sub(1);
            let place = |point: TextPoint| {
                let position = editor_position(point);
                Position::new(position.line.min(last as u32), position.character)
            };
            if let Some(shown) = input.diagnostics_mut() {
                shown.reset(&text);
                shown.extend(current.0.iter().map(|diagnostic| {
                    EditorDiagnostic::new(
                        place(diagnostic.start)..place(diagnostic.end),
                        diagnostic.message.clone(),
                    )
                    .with_severity(match diagnostic.severity {
                        Severity::Error => DiagnosticSeverity::Error,
                        Severity::Warning => DiagnosticSeverity::Warning,
                        Severity::Note => DiagnosticSeverity::Info,
                    })
                    .with_source(diagnostic.source.clone())
                }));
            }
            cx.notify();
        });
        self.diagnostics = Some(current);
    }
}

/// Applies contributed pairs through the editor component's language settings.
fn configure_language(language: &SourceLanguage, cx: &mut App) {
    let pairs = language.closing_pairs.iter().map(|pair| {
        let closing = AutoClosingPair::new(pair.open, pair.close);
        if pair.code_only {
            closing.not_in([SyntaxContext::String, SyntaxContext::Comment])
        } else {
            closing
        }
    });
    set_language_config(
        language.name,
        LanguageConfig::default().auto_closing_pairs(pairs),
        cx,
    );
}

/// Finds a one-based character position without scanning the line prefix.
pub(super) fn text_point_at(text: &Rope, offset: usize) -> TextPoint {
    let point = text.offset_to_point(offset);
    let column = text.slice_line(point.row).byte_to_char_idx(point.column);
    TextPoint::new(point.row + 1, column + 1)
}

/// The editor's zero-based position of a one-based point.
pub(super) fn editor_position(point: TextPoint) -> Position {
    Position::new(
        point.line.saturating_sub(1) as u32,
        point.column.saturating_sub(1) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use retrowork_platform::{
        ActivationContext, ActivationError, CommandContext, CommandError, DocumentFactory,
        DocumentKind, Module, ModuleManifest, OpenedDocument, Shell, ViewProvider,
    };

    /// A read-only Rust document whose text keeps its identity between frames.
    #[derive(Clone)]
    struct RustSource(Arc<str>);
    impl ViewProvider for RustSource {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(SourceModel {
                text: self.0.clone(),
                editing: None,
                reveal: None,
                message: String::new(),
                language: Some("rust"),
                style: Default::default(),
            })
        }
    }
    impl DocumentFactory for RustSource {
        fn open(
            &self,
            _: &str,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "main.rs".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    impl Module for RustSource {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.rust", "Rust", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(DocumentKind::literal("test.rust"), Rc::new(self.clone()))
        }
    }

    fn draw(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    /// Text above the size the editor parses synchronously, so each change
    /// leaves a background parse pending.
    fn large_source() -> Arc<str> {
        Arc::from("fn item() -> &'static str { \"é\" }\n".repeat(10_000))
    }

    /// Only a bracket right before or after the cursor counts, also next to
    /// multi-byte characters and at either end of the text.
    #[test]
    fn a_bracket_is_looked_for_only_next_to_the_cursor() {
        let text = Rope::from_str("é(x)é");
        let found: Vec<_> = [0, 2, 3, 4, 5, 7]
            .into_iter()
            .map(|cursor| next_to_bracket(&text, cursor))
            .collect();
        assert_eq!(found, [false, true, true, true, true, false]);
        assert!(!next_to_bracket(&Rope::from_str(""), 0));
    }

    /// The editor's highlighter keeps colouring the rest of a file around a
    /// syntax error, and its style runs never split a multi-byte character.
    #[test]
    fn rust_highlighting_survives_incomplete_code_and_unicode() {
        use gpui::{
            base::input::HighlightStyleResolver as _,
            component::{
                Rope,
                highlighter::{HighlightTheme, SyntaxHighlighter},
            },
        };
        let text = "fn main() {\n    let s = \"héllo 日本\";\n    // ünïcode 🚀\n    if s.is_empty( {\n        return\n";
        let mut highlighter = SyntaxHighlighter::new("rust");
        assert!(highlighter.update(None, &Rope::from_str(text), None));
        let theme = HighlightTheme::default_light();
        let styles = highlighter.styles(&(0..text.len()), &*theme);
        assert_eq!(styles.first().unwrap().0.start, 0);
        assert_eq!(styles.last().unwrap().0.end, text.len());
        for (range, _) in &styles {
            assert!(
                text.is_char_boundary(range.start) && text.is_char_boundary(range.end),
                "{range:?} splits a character"
            );
        }
        let colour = |part: &str| {
            let start = text.find(part).unwrap();
            styles
                .iter()
                .find(|(range, _)| range.contains(&start))
                .and_then(|(_, style)| style.color)
        };
        let expected = |capture: &str| theme.style(capture).and_then(|style| style.color);
        assert_eq!(colour("fn"), expected("keyword"));
        assert_eq!(colour("héllo"), expected("string"));
        assert_eq!(colour("ünïcode"), expected("comment"));
        assert_eq!(colour("if"), expected("keyword"));
        assert_eq!(colour("return"), expected("keyword"));
        assert!(expected("keyword").is_some() && expected("keyword") != expected("string"));
    }

    /// A source document whose editing session the test holds.
    #[derive(Clone)]
    struct EditableSource(DocumentSession, Arc<str>);
    impl ViewProvider for EditableSource {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(SourceModel {
                text: self.1.clone(),
                editing: Some(self.0.clone()),
                reveal: None,
                message: String::new(),
                language: None,
                style: Default::default(),
            })
        }
        fn session(&self) -> Option<DocumentSession> {
            Some(self.0.clone())
        }
        fn handle(
            &self,
            event: retrowork_platform::ViewEvent,
            _: &mut CommandContext<'_>,
        ) -> Result<(), CommandError> {
            if let retrowork_platform::ViewEvent::Native(event) = event
                && let Some(retrowork_platform::document_session::SourceEvent::Edited(text)) =
                    event.get()
            {
                self.0.edit(text.clone());
            }
            Ok(())
        }
    }
    impl DocumentFactory for EditableSource {
        fn open(
            &self,
            _: &str,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "edit.txt".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    impl Module for EditableSource {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled("test.editable", "Editable", semver::Version::new(0, 1, 0))
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            cx.document_factory(
                DocumentKind::literal("test.editable"),
                Rc::new(self.clone()),
            )
        }
    }

    fn open_editable_source(
        cx: &mut TestAppContext,
        name: &str,
        source: &str,
    ) -> (AnyWindowHandle, Entity<Workbench>, DocumentSession) {
        let path =
            std::env::temp_dir().join(format!("retrowork-{name}-{}.txt", std::process::id()));
        std::fs::write(&path, source).unwrap();
        let session = DocumentSession::new(
            retrowork_platform::document_file::DocumentFile::open(&path, source.len() as u64)
                .unwrap(),
        );
        std::fs::remove_file(&path).unwrap();
        let platform = Platform::builder()
            .module(EditableSource(session.clone(), Arc::from(source)))
            .build();
        let (window, workbench) = cx.update(|cx| {
            crate::init(cx);
            crate::open_workbench(platform, WindowOptions::default(), cx).unwrap()
        });
        cx.update_window(window, |_, window, cx| {
            workbench.update(cx, |workbench, cx| {
                workbench
                    .platform
                    .shell_mut()
                    .open_document(DocumentKind::literal("test.editable"), "edit.txt");
                workbench.platform.flush_requests().unwrap();
                workbench.after_change(window, cx);
            })
        })
        .unwrap();
        draw(cx, window);
        (window, workbench, session)
    }

    #[gpui::test]
    fn semantic_colors_wait_for_the_displayed_text_during_preedit(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler as _;

        let (window, workbench, session) = open_editable_source(cx, "semantic-preedit", "Thing");
        let revision = session.revision();
        let publish = |range| {
            session.set_semantic_highlighting(
                revision,
                Some(SemanticHighlighting::Colors(
                    vec![SemanticColor {
                        range,
                        kind: SemanticKind::Type,
                    }]
                    .into(),
                )),
            );
        };
        let ranges = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |workbench, cx| {
                let editor = workbench.source_editors.values().next().unwrap();
                editor
                    .semantic
                    .as_ref()
                    .map_or_else(Vec::new, |layer| layer.get_ranges(cx))
            })
        };
        let preedit = |cx: &mut TestAppContext, text: &str, finish| {
            cx.update_window(window, |_, window, cx| {
                let input = workbench
                    .read(cx)
                    .source_editors
                    .values()
                    .next()
                    .unwrap()
                    .input
                    .clone();
                input.update(cx, |state, cx| {
                    state.replace_and_mark_text_in_range(Some(1..2), text, Some(0..0), window, cx);
                    if finish {
                        state.unmark_text(window, cx);
                    }
                });
            })
            .unwrap();
        };
        publish(0..5);
        draw(cx, window);
        assert_eq!(ranges(cx).as_slice(), std::slice::from_ref(&(0..5)));

        preedit(cx, "x", false);
        assert_eq!(session.revision(), revision);
        assert!(
            ranges(cx).is_empty(),
            "the existing layer must clear on preedit notification"
        );

        publish(1..4);
        draw(cx, window);
        assert!(
            ranges(cx).is_empty(),
            "a late reply must not decorate preedit"
        );

        preedit(cx, "h", true);
        draw(cx, window);
        assert_eq!(session.revision(), revision);
        assert_eq!(
            ranges(cx).as_slice(),
            std::slice::from_ref(&(1..4)),
            "restoring the analyzed text can restore its colors"
        );

        preedit(cx, "x", true);
        draw(cx, window);
        assert_ne!(session.revision(), revision);
        assert!(
            ranges(cx).is_empty(),
            "committed text needs a fresh analysis"
        );
    }

    /// Text that a tool puts in the session reaches the editor with the
    /// cursor where the tool asked for it, or else where it was, and the
    /// editor's report of it is not counted as an edit.
    #[gpui::test]
    fn replaced_text_moves_the_cursor_only_when_asked(cx: &mut TestAppContext) {
        let (window, workbench, session) = open_editable_source(cx, "replace", "start");
        let cursor = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |workbench, cx| {
                let (_, editor) = workbench.source_editors.iter().next().unwrap();
                let state = editor.input.read(cx);
                (state.text().to_string(), state.cursor_position())
            })
        };
        assert_eq!(cursor(cx), ("start".into(), Position::new(0, 0)));

        let revision = session.revision();
        session
            .replace(revision, "hello world".into(), Some(TextPoint::new(1, 6)))
            .unwrap();
        let replaced = session.revision();
        draw(cx, window);
        assert_eq!(cursor(cx), ("hello world".into(), Position::new(0, 5)));
        assert_eq!(session.revision(), replaced, "the echo is not an edit");

        session
            .replace(replaced, "hello there world".into(), None)
            .unwrap();
        draw(cx, window);
        assert_eq!(
            cursor(cx),
            ("hello there world".into(), Position::new(0, 5))
        );
    }

    #[gpui::test]
    fn reversed_multiline_selection_reports_ordered_bytes(cx: &mut TestAppContext) {
        let prefix = "header\nshort\n";
        let repetitions = 16_384;
        let source = format!("{prefix}{}\nfooter", "é🦀".repeat(repetitions));
        let range = "header\n".len()..source.len() - "\nfooter".len();
        let (window, workbench, session) = open_editable_source(cx, "selection", &source);
        cx.update(|cx| {
            workbench.update(cx, |workbench, cx| {
                let editor = workbench.source_editors.values().next().unwrap();
                editor.input.update(cx, |state, cx| {
                    state.set_selected_range_with_direction(range.clone(), true, cx);
                });
            });
        });
        draw(cx, window);

        let start = TextPoint::new(2, 1);
        assert_eq!(session.cursor(), start);
        assert_eq!(session.selection(), Some(range.clone()));
        workbench.read_with(cx, |workbench, cx| {
            let state = workbench
                .source_editors
                .values()
                .next()
                .unwrap()
                .input
                .read(cx);
            assert_eq!(
                text_point_at(state.text(), range.end),
                TextPoint::new(3, repetitions * 2 + 1),
            );
        });
    }

    /// A read-only source whose language the test changes, as Save As does
    /// when it gives a file another extension.
    #[derive(Clone)]
    struct Switchable(Arc<str>, Rc<std::cell::Cell<Option<&'static str>>>);
    impl ViewProvider for Switchable {
        fn content(&self, _: &Shell) -> ViewContent {
            ViewContent::Source(SourceModel {
                text: self.0.clone(),
                editing: None,
                reveal: None,
                message: String::new(),
                language: self.1.get(),
                style: Default::default(),
            })
        }
    }
    impl DocumentFactory for Switchable {
        fn open(
            &self,
            _: &str,
            _: &mut CommandContext<'_>,
        ) -> Result<OpenedDocument, CommandError> {
            Ok(OpenedDocument {
                title: "any".into(),
                provider: Rc::new(self.clone()),
            })
        }
    }
    impl Module for Switchable {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::bundled(
                "test.switchable",
                "Switchable",
                semver::Version::new(0, 1, 0),
            )
        }
        fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
            let languages = Rc::new(SourceLanguages::new(cx.module().clone()));
            languages.register(
                cx,
                SourceLanguage {
                    name: "rust",
                    extensions: &["rs"],
                    line_comment: None,
                    closing_pairs: &[],
                    match_brackets: true,
                },
            )?;
            cx.provide(languages)?;
            cx.document_factory(
                DocumentKind::literal("test.switchable"),
                Rc::new(self.clone()),
            )
        }
    }

    /// A change of language with the cursor and the text unchanged marks the
    /// brackets in Rust and clears them in anything else.
    #[gpui::test]
    fn brackets_follow_a_change_of_language_under_a_still_cursor(cx: &mut TestAppContext) {
        let language = Rc::new(std::cell::Cell::new(None));
        let platform = Platform::builder()
            .module(Switchable(Arc::from("(a)"), language.clone()))
            .build();
        let (window, workbench) = cx.update(|cx| {
            crate::init(cx);
            crate::open_workbench(platform, WindowOptions::default(), cx).unwrap()
        });
        let run = |cx: &mut TestAppContext, change: &dyn Fn(&mut Workbench)| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| {
                    change(workbench);
                    workbench.after_change(window, cx);
                })
            })
            .unwrap();
            draw(cx, window);
        };
        let pair = |cx: &mut TestAppContext| {
            workbench.read_with(cx, |workbench, _| {
                let (_, editor) = workbench.source_editors.iter().next().unwrap();
                editor.brackets.pair
            })
        };
        run(cx, &|workbench| {
            workbench
                .platform
                .shell_mut()
                .open_document(DocumentKind::literal("test.switchable"), "any");
            workbench.platform.flush_requests().unwrap();
        });
        assert_eq!(pair(cx), None, "plain text has no brackets to match");
        language.set(Some("rust"));
        run(cx, &|_| {});
        assert_eq!(pair(cx), Some((0, 2)));
        language.set(None);
        run(cx, &|_| {});
        assert_eq!(pair(cx), None);
    }

    #[gpui::test]
    fn closing_a_document_releases_its_editor_and_pending_parse(cx: &mut TestAppContext) {
        let platform = Platform::builder()
            .module(RustSource(large_source()))
            .build();
        let (window, workbench) = cx.update(|cx| {
            crate::init(cx);
            crate::open_workbench(platform, WindowOptions::default(), cx).unwrap()
        });
        let run = |cx: &mut TestAppContext, change: &dyn Fn(&mut Workbench)| {
            cx.update_window(window, |_, window, cx| {
                workbench.update(cx, |workbench, cx| {
                    change(workbench);
                    workbench.after_change(window, cx);
                })
            })
            .unwrap();
            draw(cx, window);
        };
        run(cx, &|workbench| {
            workbench
                .platform
                .shell_mut()
                .open_document(DocumentKind::literal("test.rust"), "main.rs");
            workbench.platform.flush_requests().unwrap();
        });
        let (id, editor) = workbench.read_with(cx, |workbench, cx| {
            let (id, editor) = workbench.source_editors.iter().next().unwrap();
            assert_eq!(editor.input.read(cx).language_name(), "rust");
            (*id, editor.input.downgrade())
        });

        run(cx, &|workbench| workbench.platform.close_document(id));
        assert!(
            editor.upgrade().is_none(),
            "a closed document keeps its editor, parser and tree alive"
        );
        // The cancelled parse must not wake up and apply its result later.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        draw(cx, window);
        assert!(workbench.read_with(cx, |workbench, _| workbench.source_editors.is_empty()));
    }
}
