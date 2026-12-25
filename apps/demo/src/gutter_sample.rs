//! A source gutter sample using only the platform's plugin API.

use retrowork_platform::{
    ActivationContext, ActivationError, GutterMark, GutterShape, Module, ModuleManifest,
};

/// Lets users toggle bookmarks in the source gutter with the sample plugins enabled.
pub struct GutterSample;

impl Module for GutterSample {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "sample.gutter",
            "Gutter Sample",
            semver::Version::new(0, 1, 0),
        )
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let owner = cx.module().clone();
        cx.on_gutter_click(move |click, cx| {
            let marked = cx
                .shell
                .document(click.document)
                .and_then(|document| document.provider.session())
                .is_some_and(|session| {
                    session.gutter_marks().iter().any(|item| {
                        item.owner == owner
                            && item.mark.line == click.line
                            && item.mark.kind == "bookmark"
                    })
                });
            if marked {
                cx.remove_gutter_mark(click.document, click.revision, click.line, "bookmark")
            } else {
                cx.set_gutter_mark(
                    click.document,
                    click.revision,
                    GutterMark {
                        line: click.line,
                        kind: "bookmark".into(),
                        description: "Bookmark".into(),
                        shape: GutterShape::Disc,
                    },
                )
            }
        })
    }
}
