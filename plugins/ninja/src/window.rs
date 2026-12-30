//! What only a window needs.

use std::sync::Arc;

use retrowork_host::work::Works;
use retrowork_platform::{ActivationContext, ActivationError, Dependency, Module, ModuleManifest};
use retrowork_projects::ProjectRegistry;

use crate::NinjaProvider;

/// Registers Ninja and its custom Clean action with the project platform.
pub struct NinjaModule;
impl Module for NinjaModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled("retrowork.ninja", "Ninja", semver::Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }
    fn works(&self, works: &mut Works) {
        crate::works(works);
    }
    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        cx.require_service::<ProjectRegistry>()?
            .register(cx, Arc::new(NinjaProvider))
    }
}
