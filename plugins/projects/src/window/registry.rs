//! Build-tool registrations and their project commands.

use super::{guarded::GuardedProvider, *};
use crate::{ActionId, ProjectProvider, STANDARD_ACTIONS};

/// Service: providers registered by build-tool plugins.
pub struct ProjectRegistry {
    providers: retrowork_platform::Registry<Arc<dyn ProjectProvider>>,
}
impl Default for ProjectRegistry {
    fn default() -> Self {
        Self {
            providers: retrowork_platform::Registry::new(ModuleId::literal(MODULE_ID)),
        }
    }
}

impl ProjectRegistry {
    /// Stages a provider for a dependent module. Rejected activations leave
    /// the registry unchanged; duplicate provider ids reject the contributor.
    pub fn register(
        self: &Rc<Self>,
        cx: &mut ActivationContext<'_>,
        provider: Arc<dyn ProjectProvider>,
    ) -> Result<(), ActivationError> {
        if provider.id() == works::FILES_ONLY {
            return Err(ActivationError::new(format!(
                "{} is reserved for projects without a build tool",
                works::FILES_ONLY
            )));
        }
        CommandId::new(provider.id()).map_err(|error| ActivationError::new(error.to_string()))?;
        let mut ids = BTreeSet::new();
        for definition in provider.actions() {
            let action = ActionId::new(definition.id)
                .map_err(|error| ActivationError::new(error.to_string()))?;
            if !ids.insert(action.clone()) || definition.title.is_empty() {
                return Err(ActivationError::new(
                    "duplicate action or empty action title",
                ));
            }
            let is_shared = action == ActionId::DEBUG_TEST
                || STANDARD_ACTIONS
                    .iter()
                    .any(|standard| standard.id == definition.id);
            if !is_shared {
                if !definition.id.starts_with(&format!("{}.", provider.id())) {
                    return Err(ActivationError::new(
                        "custom action ID must belong to its provider",
                    ));
                }
                // The debugger owns the command that consumes this build's executable.
                if action.is_debug() {
                    continue;
                }
                let workspace = cx.require_service::<ProjectWorkspace>()?;
                let available = action.clone();
                let in_project_context = provider.action_in_project_context(&action);
                let shortcut = provider.action_shortcut(&action);
                let command = CommandId::new(&format!("projects.action.{}", definition.id))
                    .map_err(|error| ActivationError::new(error.to_string()))?;
                let owner = provider.id();
                let (title, described) = (definition.title, action.clone());
                cx.register_command(
                    CommandDefinition::new(command.clone(), definition.title, move |cx| {
                        if action == ActionId::COVERAGE {
                            workspace.test_with_coverage(cx)
                        } else {
                            workspace.start(&action, cx)
                        }
                    })
                    .available_when(move |_, services, _| {
                        let workspace = services
                            .get::<ProjectWorkspace>()
                            .ok_or("project service unavailable")?;
                        if available == ActionId::COVERAGE {
                            workspace.test_available(&available, false)
                        } else {
                            workspace.action_available(&available)
                        }
                    })
                    .described_by(move |_, services| {
                        let workspace = services.get::<ProjectWorkspace>();
                        workspace
                            .filter(|_| described == ActionId::COVERAGE)
                            .map_or_else(
                                || title.to_owned(),
                                |workspace| workspace.describe_test(title),
                            )
                    })
                    .relevant_when(move |_, services| {
                        (services.get::<ProjectWorkspace>())
                            .and_then(|workspace| workspace.project())
                            .is_some_and(|project| project.provider == owner)
                    }),
                )?;
                cx.menu_item(
                    MenuId::literal(MENU_RUN),
                    definition.id,
                    definition.title,
                    command.clone(),
                    None,
                    500,
                )?;
                if in_project_context {
                    cx.context_menu_item(
                        MenuContext::TreeNode(ViewId::literal(VIEW_TREE)),
                        definition.id,
                        definition.title,
                        command.clone(),
                        None,
                        435,
                    )?;
                }
                if let Some(key) = shortcut {
                    cx.key_binding(key, command, None)?;
                }
            }
        }
        let (id, provider) = (provider.id(), GuardedProvider::new(cx, provider));
        self.providers.register(cx, id, Arc::new(provider))
    }

    pub(super) fn providers(&self) -> Vec<Arc<dyn ProjectProvider>> {
        let providers = self.providers.values().into_iter();
        providers.map(Contributed::into_data).collect()
    }
}
