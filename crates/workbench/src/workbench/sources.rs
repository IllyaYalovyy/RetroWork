//! Source documents backed by the native editor's buffer, selection and undo history.
//!
//! The editor reports its cursor to the document's editing session, for
//! commands that act on it, and underlines the diagnostics that the session
//! carries. Diagnostics are placed again after every edit, so their offsets
//! always fall inside the current text.
//!
//! The editor highlights a document with the Tree-sitter grammar named by its
//! model. It reparses only the edited region, within a short budget on the UI
//! thread and otherwise in the background, and discards a background result
//! whose text has since changed. Closing the document drops the editor and
//! with it the parser, its tree and any pending parse.

use super::{find::SearchBar, *};
use gpui::component::{
    ActiveTheme as _,
    highlighter::{Diagnostic as EditorDiagnostic, DiagnosticSeverity},
    input::{Editor, EditorState, InputEditsEvent, Position, RopeExt, TabSize},
};
use retrowork_platform::{
    Indentation, Reveal, Severity, SourceModel, TextPoint,
    document_session::{Diagnostic, DocumentSession},
};
use std::sync::Arc;

/// Editor state retained only while its document remains open.
pub(super) struct SourceEditor {
    pub(super) input: Entity<EditorState>,
    /// Find, Replace and Go to Line.
    pub(super) bar: SearchBar,
    text: Arc<str>,
    language: Option<&'static str>,
    reveal: Option<Reveal>,
    /// The indentation the editor was last given.
    indentation: Option<Indentation>,
    /// How many session replacements the editor has shown.
    replacements: u64,
    /// The diagnostics in the editor and the session revision they were
    /// placed for.
    diagnostics: Option<(Rc<[Diagnostic]>, u64)>,
    _observation: Subscription,
    _edits: Subscription,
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
                    if let Some((_, text)) = event.edits().last() {
                        this.refresh_search(id, false, cx);
                        this.view_event(
                            &ViewTarget::Document(id),
                            retrowork_platform::document_session::SourceEvent::Edited(text.clone())
                                .into(),
                            window,
                            cx,
                        );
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
                if previous.as_ref() != Some(&current) {
                    previous = Some(current);
                    let cursor = state.cursor_position();
                    if let Some(session) = (this.platform.shell().document(id))
                        .and_then(|document| document.provider.session())
                    {
                        session.set_cursor(TextPoint::new(
                            cursor.line as usize + 1,
                            cursor.character as usize + 1,
                        ));
                    }
                    cx.notify();
                }
            });
            SourceEditor {
                input,
                bar: SearchBar::new(id, window, cx),
                text: Arc::from(""),
                language: None,
                reveal: None,
                indentation: None,
                replacements: 0,
                diagnostics: None,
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
            editor.input.update(cx, |input, cx| {
                input.set_highlighter(model.language.unwrap_or_default(), cx)
            });
            editor.language = model.language;
        }
        if !Arc::ptr_eq(&editor.text, &model.text) {
            editor.input.update(cx, |input, cx| {
                let text = model.editing.as_ref().map_or_else(
                    || model.text.to_string(),
                    |session| session.text().to_string(),
                );
                input.set_value(text, window, cx);
                input.set_readonly(model.editing.is_none(), cx);
            });
            editor.text = model.text.clone();
            editor.reveal = None;
            editor.replacements = model.editing.as_ref().map_or(0, |s| s.replacements());
        }
        if editor.reveal != model.reveal {
            if let Some(Reveal { point, .. }) = model.reveal {
                editor.input.update(cx, |input, cx| {
                    input.set_cursor_position(editor_position(point), window, cx)
                });
            }
            editor.reveal = model.reveal;
        }
        editor.bar.set_editable(model.editing.is_some());
        if let Some(session) = &model.editing {
            editor.show_replacement(session, window, cx);
            editor.show_diagnostics(session, cx);
        }
        let state = editor.input.read(cx);
        let bar = editor.bar.view(id, state);
        let position = state.cursor_position();
        // Commands act on the session's cursor; it must be the one shown, also
        // when a reveal moved the editor before the session existed or
        // without a change the observation above saw.
        if let Some(session) = &model.editing {
            session.set_cursor(TextPoint::new(
                position.line as usize + 1,
                position.character as usize + 1,
            ));
        }
        let selected = state.selected_text().chars().take(4096).collect::<String>();
        let current = state
            .text()
            .slice_line(position.line as usize)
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
            if status.saving {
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
        let mut status = format!(
            "{save_label} · Ln {}, Col {}",
            position.line + 1,
            position.character + 1
        );
        if !language.is_empty() {
            status = format!("{status} · {language}");
        }
        let indentation = model.style.indentation.to_string();
        status = format!("{status} · {indentation}");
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
                    .child(
                        Editor::new(&editor.input)
                            .when(!model.style.font_family.is_empty(), |editor| {
                                editor.font_family(model.style.font_family.clone())
                            })
                            .text_size(px(model.style.font_size as f32))
                            .readonly(model.editing.is_none())
                            .appearance(false)
                            .bordered(false)
                            .h(gpui::relative(1.)),
                    )
                    .child(
                        Probe::new("doc.source", Role::TextField, "Source")
                            .value(current)
                            .focused(state.focus_handle(cx).is_focused(window))
                            .element(&self.frame),
                    ),
            )
            .child(
                div()
                    .relative()
                    .child(if !model.message.is_empty() {
                        model.message.clone()
                    } else if let Some(error) =
                        save.as_ref().and_then(|status| status.error.as_ref())
                    {
                        error.clone()
                    } else {
                        status.clone()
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
                                save.as_ref()
                                    .and_then(|status| status.error.as_deref())
                                    .unwrap_or(&save_label)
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
        let text = session.text().to_string();
        let cursor = session.replacement_cursor();
        self.input.update(cx, |input, cx| {
            let kept = input.cursor_position();
            input.replace_all(text, window, cx);
            let cursor = cursor.map_or(kept, editor_position);
            input.set_cursor_position(cursor, window, cx);
        });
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
        core::COMMAND_CLEAR_OUTPUT,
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

    /// Text that a tool puts in the session reaches the editor with the
    /// cursor where the tool asked for it, or else where it was, and the
    /// editor's report of it is not counted as an edit.
    #[gpui::test]
    fn replaced_text_moves_the_cursor_only_when_asked(cx: &mut TestAppContext) {
        let path =
            std::env::temp_dir().join(format!("retrowork-replace-{}.txt", std::process::id()));
        std::fs::write(&path, "start").unwrap();
        let session = DocumentSession::new(
            retrowork_platform::document_file::DocumentFile::open(&path, 1024).unwrap(),
        );
        std::fs::remove_file(&path).unwrap();
        let platform = Platform::builder()
            .module(EditableSource(session.clone(), Arc::from("start")))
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
                .open_document(DocumentKind::literal("test.editable"), "edit.txt");
            workbench
                .platform
                .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
                .unwrap();
        });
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
        run(cx, &|_| {});
        assert_eq!(cursor(cx), ("hello world".into(), Position::new(0, 5)));
        assert_eq!(session.revision(), replaced, "the echo is not an edit");

        session
            .replace(replaced, "hello there world".into(), None)
            .unwrap();
        run(cx, &|_| {});
        assert_eq!(
            cursor(cx),
            ("hello there world".into(), Position::new(0, 5))
        );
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
            workbench
                .platform
                .execute(&CommandId::literal(COMMAND_CLEAR_OUTPUT), None)
                .unwrap();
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
