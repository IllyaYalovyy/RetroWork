//! What only a window needs.

mod creation;
mod dependencies;

use std::{rc::Rc, sync::Arc};

use retrowork_host::work::Works;
use retrowork_platform::{
    ActivationContext, ActivationError, CommandId, Dependency, MenuId, Module, ModuleManifest,
};
use retrowork_projects::{MENU_CARGO, ProjectRegistry};
use semver::Version;

use crate::{CargoProvider, MODULE_ID, works::FindCaches};

/// Registers [`CargoProvider`] with the Projects module.
#[derive(Default)]
pub struct CargoModule;

impl Module for CargoModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(MODULE_ID, "Cargo", Version::new(0, 1, 0))
            .depends_on(Dependency::literal(retrowork_projects::MODULE_ID, "^0.1"))
    }

    fn works(&self, works: &mut Works) {
        crate::works(works);
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let registry: Rc<ProjectRegistry> = cx.require_service()?;
        registry.register(cx, Arc::new(CargoProvider))?;
        cx.menu_item(
            MenuId::literal(MENU_CARGO),
            "check",
            "Check Now",
            CommandId::literal("projects.action.cargo.check"),
            None,
            0,
        )?;
        creation::contribute(cx)?;
        dependencies::contribute(cx)?;
        (cx.host())
            .ask(FindCaches, |caches, cx| {
                cx.shell.protect_source_roots(caches);
            })
            .detach();
        Ok(())
    }
}
