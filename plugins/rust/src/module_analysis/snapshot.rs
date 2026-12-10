//! Resolves declarations and definitions with the owning Cargo crate.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use lsp_types::{Location, Position, Range};
use ra_ap_hir::{Crate, Module, ModuleId, ModuleSource};
use ra_ap_hir_def::nameres::diagnostics::DefDiagnosticKind;
use ra_ap_ide_db::{FileId, RootDatabase, base_db, line_index, line_index::WideEncoding};
use ra_ap_load_cargo::{LoadCargoConfig, ProcMacroServerChoice, load_workspace};
use ra_ap_project_model::{
    CargoConfig, CargoFeatures, CargoWorkspace, ManifestPath, ProjectManifest, ProjectWorkspace,
    ProjectWorkspaceKind,
};
use ra_ap_syntax::{
    AstNode, SyntaxKind, TextRange,
    ast::{self, HasModuleItem, HasName},
};
use ra_ap_vfs::{AbsPathBuf, Vfs};
use retrowork_cargo::{CargoSettings, LOCKED_METADATA_ARGS};
use retrowork_language_server::file_uri;
use retrowork_projects::SourceTreeTarget;

use super::{InactiveModuleSource, ModuleDeclaration, Query};

/// The Cargo-loaded HIR and file identities owned by the worker.
pub(super) struct Snapshot {
    db: RootDatabase,
    vfs: Vfs,
    targets: BTreeMap<SourceTreeTarget, Crate>,
}

impl Snapshot {
    pub(super) fn load(settings: CargoSettings) -> Result<Self, String> {
        let root = std::env::current_dir().map_err(|error| error.to_string())?;
        let path = root.join("Cargo.toml");
        let path = path
            .to_str()
            .ok_or_else(|| format!("Cargo manifest path is not UTF-8: {}", path.display()))?;
        let path = AbsPathBuf::try_from(path)
            .map_err(|path| format!("Invalid Cargo manifest path {path}"))?;
        let manifest = ManifestPath::try_from(path)
            .map_err(|path| format!("Invalid Cargo manifest path {path}"))?;
        let config = cargo_config(settings);
        let workspace =
            ProjectWorkspace::load(ProjectManifest::CargoToml(manifest), &config, &|_| {})
                .map_err(|error| format!("{error:#}"))?;
        let ProjectWorkspaceKind::Cargo { cargo, error, .. } = &workspace.kind else {
            return Err("Expected a Cargo workspace".into());
        };
        if let Some(error) = error {
            return Err(format!("{error:#}"));
        }
        let members = member_manifests(cargo);
        let (db, vfs, _) = load_workspace(
            workspace,
            &config.extra_env,
            &LoadCargoConfig {
                load_out_dirs_from_check: false,
                with_proc_macro_server: ProcMacroServerChoice::None,
                prefill_caches: false,
                num_worker_threads: 1,
                proc_macro_processes: 0,
            },
        )
        .map_err(|error| format!("{error:#}"))?;
        let mut targets = BTreeMap::new();
        for krate in Crate::all(&db) {
            if let Some(target) = cargo_target(&db, &vfs, &members, krate)
                && targets.insert(target.clone(), krate).is_some()
            {
                return Err(format!(
                    "Ambiguous Cargo target {} {}",
                    target.unit, target.target
                ));
            }
        }
        Ok(Self { db, vfs, targets })
    }

    pub(super) fn children(&self, query: Query) -> Result<Vec<ModuleDeclaration>, String> {
        self.declarations(self.module(&query)?)
    }

    pub(super) fn inactive_source(&self, mut query: Query) -> Result<InactiveModuleSource, String> {
        let location = query
            .declarations
            .pop()
            .ok_or("Expected an external module declaration")?;
        let owner = self.module(&query)?;
        let mut declaration = self
            .declarations(owner)?
            .into_iter()
            .find(|item| item.inactive && item.declaration == location)
            .ok_or("Expected an inactive declaration in the owning module")?;
        let source = owner.definition_source(&self.db);
        let file = source
            .file_id
            .file_id()
            .ok_or("Module has no source file")?;
        let file = file.file_id(&self.db);
        let item = module_items(source.value)
            .find(|item| {
                item.name()
                    .and_then(|name| self.location(file, name.syntax().text_range()))
                    .as_ref()
                    == Some(&location)
            })
            .filter(|item| item.semicolon_token().is_some())
            .ok_or("Expected an external module declaration")?;

        let id = ModuleId::from(owner);
        let Some(source) = id
            .def_map(&self.db)
            .external_module_source(&self.db, id, &item)
        else {
            return Ok(InactiveModuleSource {
                declaration,
                children: Vec::new(),
            });
        };
        let file = source.file.file_id(&self.db);
        declaration.definition = self.location(file, TextRange::empty(0.into()));
        let children = module_items(ModuleSource::SourceFile(source.file.parse(&self.db).tree()))
            .filter_map(|item| {
                let name = item.name()?;
                let declaration = self.location(file, name.syntax().text_range())?;
                let definition = source
                    .child_definition(&self.db, &item)
                    .and_then(|definition| {
                        let file = definition.file_id.file_id()?.file_id(&self.db);
                        self.location(file, definition.value)
                    });
                Some(ModuleDeclaration {
                    name: name.syntax().text().to_string(),
                    declaration,
                    inactive: true,
                    definition,
                })
            })
            .collect();
        Ok(InactiveModuleSource {
            declaration,
            children,
        })
    }

    fn module(&self, query: &Query) -> Result<Module, String> {
        let target = SourceTreeTarget {
            unit: query.unit.clone(),
            target: query.target.clone(),
            source: query.source.clone(),
        };
        if !target.target.starts_with("lib:") && !target.target.starts_with("bin:") {
            return Err(format!("Unsupported Cargo target {}", target.target));
        }
        let krate = self
            .targets
            .get(&target)
            .ok_or_else(|| format!("Unknown Cargo target {} {}", target.unit, target.target))?;
        let mut module = krate.root_module(&self.db);
        for declaration in &query.declarations {
            module = module
                .children(&self.db)
                .find(|&child| self.declaration(child).as_ref() == Some(declaration))
                .filter(|&child| self.definition(child).is_some())
                .ok_or("Module declaration has no resolved child in this Cargo target")?;
        }
        Ok(module)
    }

    fn declarations(&self, module: Module) -> Result<Vec<ModuleDeclaration>, String> {
        let source = module.definition_source(&self.db);
        let file = source
            .file_id
            .file_id()
            .ok_or("Module has no source file")?;
        let file = file.file_id(&self.db);
        let id = ModuleId::from(module);
        let mut inactive = BTreeSet::new();
        let mut file_inactive = false;
        for diagnostic in id.def_map(&self.db).diagnostics() {
            if diagnostic.in_module == id
                && let DefDiagnosticKind::UnconfiguredCode { ast_id, .. } = diagnostic.kind
                && ast_id.file_id == source.file_id
            {
                let node = ast_id.file_id.ast_id_map(&self.db).get_erased(ast_id.value);
                if node.kind() == SyntaxKind::SOURCE_FILE {
                    file_inactive = true;
                } else if node.kind() == SyntaxKind::MODULE {
                    inactive.insert(node.text_range().start());
                }
            }
        }
        let children: BTreeMap<_, _> = module
            .children(&self.db)
            .filter_map(|child| {
                let source = child.declaration_source(&self.db)?;
                (source.file_id.file_id()?.file_id(&self.db) == file)
                    .then_some((source.value.syntax().text_range().start(), child))
            })
            .collect();
        Ok(module_items(source.value)
            .filter_map(|item| {
                let name = item.name()?;
                let declaration = self.location(file, name.syntax().text_range())?;
                let start = item.syntax().text_range().start();
                let inactive = file_inactive || inactive.contains(&start);
                let definition = children
                    .get(&start)
                    .and_then(|&child| self.definition(child));
                Some(ModuleDeclaration {
                    name: name.syntax().text().to_string(),
                    declaration,
                    inactive,
                    definition,
                })
            })
            .collect())
    }

    fn declaration(&self, module: Module) -> Option<Location> {
        let source = module.declaration_source(&self.db)?;
        let file = source.file_id.file_id()?.file_id(&self.db);
        self.location(file, source.value.name()?.syntax().text_range())
    }

    fn definition(&self, module: Module) -> Option<Location> {
        let source = module.definition_source(&self.db);
        let file = source.file_id.file_id()?.file_id(&self.db);
        let range = match source.value {
            ModuleSource::SourceFile(_) => TextRange::empty(0.into()),
            ModuleSource::Module(module) => {
                // HIR also uses this source for an unresolved `mod name;`.
                module.item_list()?;
                module.name()?.syntax().text_range()
            }
            ModuleSource::BlockExpr(_) => return None,
        };
        self.location(file, range)
    }

    fn location(&self, file: FileId, range: TextRange) -> Option<Location> {
        let uri = file_uri(self.vfs.file_path(file).as_path()?.as_ref())?;
        let index = line_index(&self.db, file);
        let position = |offset| {
            let wide = index.to_wide(WideEncoding::Utf16, index.try_line_col(offset)?)?;
            Some(Position::new(wide.line, wide.col))
        };
        Some(Location::new(
            uri,
            Range::new(position(range.start())?, position(range.end())?),
        ))
    }
}

fn module_items(source: ModuleSource) -> impl Iterator<Item = ast::Module> {
    let items = match source {
        ModuleSource::SourceFile(file) => Some(file.items()),
        ModuleSource::Module(module) => module.item_list().map(|list| list.items()),
        ModuleSource::BlockExpr(_) => None,
    };
    items.into_iter().flatten().filter_map(|item| match item {
        ast::Item::Module(module) => Some(module),
        _ => None,
    })
}

fn cargo_config(settings: CargoSettings) -> CargoConfig {
    CargoConfig {
        features: if settings.all_features {
            CargoFeatures::All
        } else {
            CargoFeatures::Selected {
                features: settings.features,
                no_default_features: settings.no_default_features,
            }
        },
        metadata_extra_args: LOCKED_METADATA_ARGS.map(str::to_owned).into(),
        target: settings.target,
        set_test: true,
        ..CargoConfig::default()
    }
}

fn member_manifests(cargo: &CargoWorkspace) -> BTreeMap<String, String> {
    cargo
        .packages()
        .map(|package| &cargo[package])
        .filter(|package| package.is_member)
        .map(|package| (package.name.clone(), package.manifest.to_string()))
        .collect()
}

fn cargo_target(
    db: &RootDatabase,
    vfs: &Vfs,
    members: &BTreeMap<String, String>,
    krate: Crate,
) -> Option<SourceTreeTarget> {
    let base_db::CrateOrigin::Local {
        name: Some(package),
        ..
    } = krate.origin(db)
    else {
        return None;
    };
    let manifest = base_db::Crate::from(krate)
        .env(db)
        .get("CARGO_MANIFEST_PATH")?;
    if members.get(package.as_str())? != &manifest {
        return None;
    }
    let kind = match krate.target_kind(db) {
        base_db::TargetKind::Lib { .. } => "lib",
        base_db::TargetKind::Bin => "bin",
        _ => return None,
    };
    let name = krate.display_name(db)?;
    let path: &Path = vfs.file_path(krate.root_file(db)).as_path()?.as_ref();
    Some(SourceTreeTarget {
        unit: package.to_string(),
        target: format!("{kind}:{}", name.canonical_name()),
        source: path.canonicalize().ok()?,
    })
}
