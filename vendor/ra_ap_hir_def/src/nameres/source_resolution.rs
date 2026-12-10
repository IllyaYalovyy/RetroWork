//! Queries external module files in the collector's directory context.

use base_db::{Crate, SourceDatabase};
use hir_expand::{EditionedFileId, HirFileId, InFile, name::AsName};
use intern::sym;
use syntax::{
    AstNode, TextRange,
    ast::{self, HasName},
};

use crate::{
    ModuleId, file_item_tree,
    item_tree::AttrsOrCfg,
    nameres::{DefMap, mod_resolution::ModDir},
};

/// A resolved implementation and directory context for its direct declarations.
pub struct ExternalModuleSource {
    /// The source file selected by the module resolver.
    pub file: EditionedFileId,
    krate: Crate,
    dir: ModDir,
}

impl DefMap {
    /// Resolves a written external declaration in its owning module.
    /// Uses the selected crate's path attributes even when cfg gates the item
    /// or its implementation. Pass a direct syntax item from the owner.
    pub fn external_module_source(
        &self,
        db: &dyn SourceDatabase,
        owner: ModuleId,
        item: &ast::Module,
    ) -> Option<ExternalModuleSource> {
        let owner = &self[owner];
        let dir = owner.source_dir.as_ref()?;
        let file = owner.definition_source_file_id();
        item.semicolon_token()?;
        let name = item.name()?.as_name();
        let path = AttrsOrCfg::source_path(db, item, self.krate.cfg_options(db), file.span_map(db));
        let (file, _, dir) = dir.resolve_declaration(db, file, &name, path.as_deref()).ok()?;
        Some(ExternalModuleSource { file, krate: self.krate, dir })
    }
}

impl ExternalModuleSource {
    /// Resolves a direct written child that is enabled by its own attributes.
    /// The caller supplies the inactivity inherited from the enclosing module.
    pub fn child_definition(
        &self,
        db: &dyn SourceDatabase,
        item: &ast::Module,
    ) -> Option<InFile<TextRange>> {
        let file = HirFileId::from(self.file);
        let name = item.name()?;
        let attrs = AttrsOrCfg::lower(db, item, &|| self.krate.cfg_options(db), file.span_map(db));
        let AttrsOrCfg::Enabled { attrs } = attrs else { return None };
        if item.item_list().is_some() {
            return Some(InFile::new(file, name.syntax().text_range()));
        }
        item.semicolon_token()?;
        let path = attrs.as_ref().by_key(sym::path).string_value_unescape();
        let (definition, _, _) =
            self.dir.resolve_declaration(db, file, &name.as_name(), path.as_deref()).ok()?;
        let definition = definition.into();
        let tree = file_item_tree(db, definition, self.krate);
        if matches!(tree.top_level_attrs(), Some(AttrsOrCfg::CfgDisabled(_))) {
            return None;
        }
        Some(InFile::new(definition, TextRange::empty(0.into())))
    }
}
