//! Resolves declarations and definitions with the owning Cargo crate.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
};

use lsp_types::{Location, Position, Range};
use ra_ap_hir::{Crate, Module, ModuleId, ModuleSource, Semantics};
use ra_ap_hir_def::nameres::{WrittenModuleSource, diagnostics::DefDiagnosticKind};
use ra_ap_ide_db::{
    FileId, RootDatabase, base_db, base_db::SourceDatabase, line_index, line_index::WideEncoding,
};
use ra_ap_load_cargo::{LoadCargoConfig, ProcMacroServerChoice, load_workspace};
use ra_ap_project_model::{
    CargoConfig, CargoFeatures, CargoWorkspace, ManifestPath, ProjectManifest, ProjectWorkspace,
    ProjectWorkspaceKind,
};
use ra_ap_syntax::{
    AstNode, SyntaxKind, TextRange,
    ast::{self, HasModuleItem, HasName},
};
use ra_ap_vfs::{AbsPathBuf, LineEndings, Vfs, VfsPath};
use retrowork_cargo::{CargoSettings, LOCKED_METADATA_ARGS};
use retrowork_language_server::{file_uri, path_of};
use retrowork_projects::SourceTreeTarget;

use super::{Declaration, InactiveModuleSource, ModuleDeclaration, Owners, Query};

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

    pub(super) fn overlays(&mut self, text: BTreeMap<PathBuf, String>) {
        for (path, text) in text {
            // Open files outside the loaded Cargo graph do not participate.
            if let Some(file) = self.file(&path) {
                self.db.set_file_text(file, &LineEndings::normalize(text).0);
            }
        }
    }

    pub(super) fn digests(&self, files: Vec<PathBuf>) -> BTreeMap<PathBuf, String> {
        files
            .into_iter()
            .filter_map(|path| {
                let file = self.file(&path)?;
                let text = self.db.file_text(file).text(&self.db);
                let digest = retrowork_platform::document_file::digest(&text.as_ref().into());
                Some((path, digest))
            })
            .collect()
    }

    /// The targets that compile each of `files`. A file that none compiles
    /// belongs to those that write it as a module and turn it off.
    pub(super) fn owners(&self, files: Vec<PathBuf>) -> Owners {
        let semantics = Semantics::new(&self.db);
        let mut compiled = HashMap::<_, Vec<_>>::new();
        let mut inactive = Vec::new();
        for path in files {
            if let Some(file) = self.file(&path) {
                let crates: HashSet<_> = semantics
                    .file_to_module_defs(file)
                    .map(|module| module.krate(&self.db))
                    .collect();
                for krate in &crates {
                    compiled.entry(*krate).or_default().push(path.clone());
                }
                if crates.is_empty() {
                    inactive.push((file, path));
                }
            }
        }
        self.targets
            .iter()
            .filter_map(|(target, krate)| {
                let mut paths = compiled.remove(krate).unwrap_or_default();
                if !inactive.is_empty() {
                    let written = self.inactive_files(*krate);
                    let owned = inactive.iter().filter(|(file, _)| written.contains(file));
                    paths.extend(owned.map(|(_, path)| path.clone()));
                }
                (!paths.is_empty()).then(|| (target.clone(), paths))
            })
            .collect()
    }

    /// The files of the modules that `krate` writes and turns off.
    fn inactive_files(&self, krate: Crate) -> HashSet<FileId> {
        let map = ModuleId::from(krate.root_module(&self.db)).def_map(&self.db);
        let owners: HashSet<_> = map
            .diagnostics()
            .iter()
            .filter(|diagnostic| {
                matches!(diagnostic.kind, DefDiagnosticKind::UnconfiguredCode { .. })
            })
            .map(|diagnostic| diagnostic.in_module)
            .collect();
        let mut sources = Vec::new();
        for owner in owners {
            let items = self.inactive_items(Module::from(owner));
            sources.extend(
                (items.iter()).filter_map(|item| map.written_module_source(&self.db, owner, item)),
            );
        }
        let mut files = HashSet::new();
        while let Some(source) = sources.pop() {
            // A path attribute can lead back to a file that was visited.
            if source.inline.is_none() && !files.insert(source.file.file_id(&self.db)) {
                continue;
            }
            sources.extend(
                module_items(self.written_syntax(&source))
                    .filter_map(|item| source.child_source(&self.db, &item)),
            );
        }
        files
    }

    fn file(&self, path: &Path) -> Option<FileId> {
        let path = AbsPathBuf::try_from(path.to_str()?).ok()?;
        self.vfs.file_id(&VfsPath::from(path)).map(|(file, _)| file)
    }

    pub(super) fn inactive_source(&self, query: Query) -> Result<InactiveModuleSource, String> {
        let mut owner = self.root(&query)?;
        let mut written = None;
        for (index, element) in query.declarations.iter().enumerate() {
            let location = self.utf16(element)?;
            let next = if let Some(source) = written.as_ref() {
                let item = self.written_item(source, &location)?;
                let declaration = self
                    .written_declaration(source, &item)
                    .ok_or("Expected a declaration in the inactive module")?;
                let next = source.child_source(&self.db, &item);
                (declaration, next)
            } else {
                let declaration = self
                    .declarations(owner)?
                    .into_iter()
                    .find(|row| row.declaration == location)
                    .ok_or("Expected a declaration in the owning module")?;
                if !declaration.inactive {
                    owner = self.active_child(owner, &location)?;
                    continue;
                }
                let source = owner.definition_source(&self.db);
                let file = source
                    .file_id
                    .file_id()
                    .ok_or("Module has no source file")?;
                let item = self.find_item(file.file_id(&self.db), source.value, &location)?;
                let id = ModuleId::from(owner);
                let next = id
                    .def_map(&self.db)
                    .written_module_source(&self.db, id, &item);
                (declaration, next)
            };
            let (mut declaration, source) = next;
            declaration.definition = source.as_ref().and_then(|source| {
                if source.inline.is_some() {
                    Some(location)
                } else {
                    self.location(source.file.file_id(&self.db), TextRange::empty(0.into()))
                }
            });
            if index + 1 == query.declarations.len() {
                let children = source
                    .as_ref()
                    .map_or_else(Vec::new, |source| self.written_declarations(source));
                return Ok(InactiveModuleSource {
                    declaration,
                    children,
                });
            }
            written = Some(source.ok_or("Inactive module has no resolved source")?);
        }
        Err("Expected an inactive declaration in the owning module".into())
    }

    fn written_syntax(&self, source: &WrittenModuleSource) -> ModuleSource {
        source.inline.clone().map_or_else(
            || ModuleSource::SourceFile(source.file.parse(&self.db).tree()),
            ModuleSource::Module,
        )
    }

    fn written_item(
        &self,
        source: &WrittenModuleSource,
        location: &Location,
    ) -> Result<ast::Module, String> {
        self.find_item(
            source.file.file_id(&self.db),
            self.written_syntax(source),
            location,
        )
    }

    fn find_item(
        &self,
        file: FileId,
        source: ModuleSource,
        location: &Location,
    ) -> Result<ast::Module, String> {
        module_items(source)
            .find(|item| {
                item.name()
                    .and_then(|name| self.location(file, name.syntax().text_range()))
                    .as_ref()
                    == Some(location)
            })
            .ok_or_else(|| "Expected a source module declaration".into())
    }

    fn written_declarations(&self, source: &WrittenModuleSource) -> Vec<ModuleDeclaration> {
        module_items(self.written_syntax(source))
            .filter_map(|item| self.written_declaration(source, &item))
            .collect()
    }

    fn written_declaration(
        &self,
        source: &WrittenModuleSource,
        item: &ast::Module,
    ) -> Option<ModuleDeclaration> {
        let name = item.name()?;
        let file = source.file.file_id(&self.db);
        let declaration = self.location(file, name.syntax().text_range())?;
        let definition = source
            .child_definition(&self.db, item)
            .and_then(|definition| {
                let file = definition.file_id.file_id()?.file_id(&self.db);
                self.location(file, definition.value)
            });
        Some(ModuleDeclaration {
            name: name.syntax().text().to_string(),
            declaration,
            inactive: true,
            may_have_children: may_have_children(item),
            definition,
        })
    }

    fn root(&self, query: &Query) -> Result<Module, String> {
        let target = SourceTreeTarget {
            unit: query.unit.clone(),
            package_id: query.package_id.clone(),
            target: query.target.clone(),
            source: retrowork_platform::document_file::identity(&query.source),
        };
        let krate = if target.package_id.is_some() {
            self.targets.get(&target)
        } else {
            self.targets.iter().find_map(|(candidate, krate)| {
                (candidate.unit == target.unit
                    && candidate.target == target.target
                    && candidate.source == target.source)
                    .then_some(krate)
            })
        };
        krate
            .map(|krate| krate.root_module(&self.db))
            .ok_or_else(|| {
                format!(
                    "Unknown or inactive Cargo target {} {}",
                    target.unit, target.target
                )
            })
    }

    fn active_child(&self, parent: Module, declaration: &Location) -> Result<Module, String> {
        parent
            .children(&self.db)
            .find(|&child| self.declaration(child).as_ref() == Some(declaration))
            .filter(|&child| self.definition(child).is_some())
            .ok_or_else(|| "Module declaration has no resolved child in this Cargo target".into())
    }

    fn module(&self, query: &Query) -> Result<Module, String> {
        let mut module = self.root(query)?;
        for declaration in &query.declarations {
            module = self.active_child(module, &self.utf16(declaration)?)?;
        }
        Ok(module)
    }

    fn utf16(&self, declaration: &Declaration) -> Result<Location, String> {
        let location = &declaration.location;
        if !declaration.utf32 {
            return Ok(location.clone());
        }
        let convert = || {
            let file = self.file(&path_of(&location.uri)?)?;
            let index = line_index(&self.db, file);
            let position = |pos: Position| {
                let wide = line_index::WideLineCol {
                    line: pos.line,
                    col: pos.character,
                };
                let col = index.to_utf8(WideEncoding::Utf32, wide)?;
                let wide = index.to_wide(WideEncoding::Utf16, col)?;
                Some(Position::new(wide.line, wide.col))
            };
            Some(Location::new(
                location.uri.clone(),
                Range::new(
                    position(location.range.start)?,
                    position(location.range.end)?,
                ),
            ))
        };
        convert().ok_or_else(|| "Module declaration has invalid source coordinates".into())
    }

    fn declarations(&self, module: Module) -> Result<Vec<ModuleDeclaration>, String> {
        let source = module.definition_source(&self.db);
        let file = source
            .file_id
            .file_id()
            .ok_or("Module has no source file")?;
        let file = file.file_id(&self.db);
        let inactive: BTreeSet<_> = self
            .inactive_items(module)
            .iter()
            .map(|item| item.syntax().text_range().start())
            .collect();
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
                let inactive = inactive.contains(&start);
                let definition = children
                    .get(&start)
                    .and_then(|&child| self.definition(child));
                Some(ModuleDeclaration {
                    name: name.syntax().text().to_string(),
                    declaration,
                    inactive,
                    may_have_children: may_have_children(&item),
                    definition,
                })
            })
            .collect())
    }

    /// The declarations written in `module` that its configuration turns off.
    fn inactive_items(&self, module: Module) -> Vec<ast::Module> {
        let source = module.definition_source(&self.db);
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
        module_items(source.value)
            .filter(|item| file_inactive || inactive.contains(&item.syntax().text_range().start()))
            .collect()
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

fn may_have_children(item: &ast::Module) -> bool {
    item.semicolon_token().is_some()
        || module_items(ModuleSource::Module(item.clone()))
            .next()
            .is_some()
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

fn member_manifests(cargo: &CargoWorkspace) -> BTreeMap<String, (String, String)> {
    cargo
        .packages()
        .map(|package| &cargo[package])
        .filter(|package| package.is_member)
        .map(|package| {
            (
                package.name.clone(),
                (package.manifest.to_string(), package.id.repr.clone()),
            )
        })
        .collect()
}

fn cargo_target(
    db: &RootDatabase,
    vfs: &Vfs,
    members: &BTreeMap<String, (String, String)>,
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
    let (member_manifest, package_id) = members.get(package.as_str())?;
    if member_manifest != &manifest {
        return None;
    }
    let kind = match krate.target_kind(db) {
        base_db::TargetKind::Lib { .. } => "lib",
        base_db::TargetKind::Bin => "bin",
        base_db::TargetKind::Example => "example",
        base_db::TargetKind::Test => "test",
        base_db::TargetKind::Bench => "bench",
        base_db::TargetKind::BuildScript => "build script",
        base_db::TargetKind::Other => return None,
    };
    let name = krate.display_name(db)?;
    let path: &Path = vfs.file_path(krate.root_file(db)).as_path()?.as_ref();
    Some(SourceTreeTarget {
        unit: package.to_string(),
        package_id: Some(package_id.clone()),
        target: format!("{kind}:{}", name.canonical_name()),
        source: path.canonicalize().ok()?,
    })
}
