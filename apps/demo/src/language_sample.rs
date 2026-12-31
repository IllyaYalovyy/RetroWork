//! A sample language that uses only the public editor and module APIs.

use retrowork_editor::{ClosingPair, LineComment, SourceLanguage, SourceLanguages};
use retrowork_platform::{ActivationContext, ActivationError, Dependency, Module, ModuleManifest};

pub(super) struct LanguageSample;

impl Module for LanguageSample {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            "sample.script",
            "Sample Script",
            semver::Version::new(0, 1, 0),
        )
        .depends_on(Dependency::literal(retrowork_editor::MODULE_ID, "^0.1"))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<SourceLanguages>()?.register(
            cx,
            SourceLanguage {
                name: "sample-script",
                extensions: &["rws"],
                line_comment: Some(LineComment::new("#")),
                closing_pairs: &[ClosingPair {
                    open: "<",
                    close: ">",
                    code_only: false,
                }],
                ..SourceLanguage::default()
            },
        )
    }
}
