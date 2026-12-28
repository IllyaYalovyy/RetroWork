//! Finds the modules of a crate in its sources, by the rules of the compiler.

use std::{
    collections::{BTreeSet, HashMap},
    io,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

use cargo_platform::{Cfg, CfgExpr};
use ra_ap_syntax::{
    AstNode, Edition, SourceFile,
    ast::{self, HasAttrs, HasModuleItem, HasName},
};
use retrowork_host::{
    RawPath,
    files::{Files, Moment},
    work::Cancellation,
};
use retrowork_platform::{DocumentId, TextPoint, document_file::identity};
use ropey::Rope;
use serde::{Deserialize, Serialize};

/// The most modules that are listed for one crate.
const MAX_MODULES: usize = 10_000;
/// A longer source is not read.
const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;

/// The text of each source that an editor has not saved yet, and its revision.
pub(super) type UnsavedTexts = HashMap<PathBuf, (Revision, Rope)>;
pub(super) type Revision = (DocumentId, u64);

/// A module as its crate declares it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Module {
    pub(super) name: String,
    /// The file and the place where its declaration names it.
    pub(super) declared: (RawPath, TextPoint),
    pub(super) body: Body,
    /// What its `cfg` attributes ask for, as written.
    pub(super) conditions: Vec<String>,
    /// Whether the build is known to leave it out.
    pub(super) inactive: bool,
    pub(super) modules: Vec<Module>,
}

/// Where the items of a module are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Body {
    /// In braces after its name.
    Braces,
    File(RawPath),
    /// In a file that does not exist.
    Missing,
}

/// What is known about the build that the modules are read for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Build {
    /// Features that are on.
    pub(super) features: BTreeSet<String>,
    /// Whether the other features are off. They may be on as well if not.
    pub(super) only_these: bool,
    /// Whether it is built for the kind of machine that has the sources.
    pub(super) native: bool,
}

/// Reads sources and remembers what each one declares until it changes.
pub(super) struct Reader {
    files: Files,
    /// Ends the reading. What was found until then is not needed.
    over: Cancellation,
    sources: HashMap<PathBuf, (Version, Arc<Declarations>)>,
}

/// Tells one text of a source from another.
#[derive(PartialEq)]
enum Version {
    Unsaved(Revision),
    Saved(Moment, u64),
}

/// What a source declares, whichever crate it is read for.
struct Declarations {
    /// The conditions at its top.
    conditions: Vec<String>,
    modules: Vec<Declaration>,
}

struct Declaration {
    name: String,
    point: TextPoint,
    conditions: Vec<String>,
    /// The paths that attributes name, each with the condition of `cfg_attr`.
    paths: Vec<(Option<String>, String)>,
    /// The modules between its braces.
    braces: Option<Vec<Declaration>>,
}

impl Module {
    pub(super) fn is_for_tests(&self) -> bool {
        (self.conditions.iter()).any(|condition| asks_for_tests(condition))
    }
}

impl Reader {
    pub(super) fn new(files: &Files, over: Cancellation) -> Self {
        Self {
            files: Arc::clone(files),
            over,
            sources: HashMap::new(),
        }
    }

    /// The modules of the crate with the root `source`. An error tells why
    /// that file cannot be read.
    pub(super) fn modules(
        &mut self,
        source: &Path,
        build: &Build,
        unsaved: &UnsavedTexts,
    ) -> Result<Vec<Module>, String> {
        let root = self.read(source, unsaved)?;
        let mut walk = Walk {
            reader: self,
            unsaved,
            build,
            left: MAX_MODULES,
            through: vec![source.to_owned()],
        };
        Ok(walk.modules(&root.modules, source, &Folder::of(source)))
    }

    fn read(&mut self, file: &Path, unsaved: &UnsavedTexts) -> Result<Arc<Declarations>, String> {
        let version = match unsaved.get(file) {
            Some((revision, _)) => Version::Unsaved(*revision),
            None => {
                let found = self
                    .files
                    .metadata(file)
                    .map_err(|error| error.to_string())?;
                Version::Saved(found.modified, found.size)
            }
        };
        if let Some((known, declarations)) = self.sources.get(file)
            && *known == version
        {
            return Ok(declarations.clone());
        }
        let text = match unsaved.get(file) {
            Some((_, text)) => text.to_string(),
            None => {
                let bytes = self.files.read_up_to(file, MAX_SOURCE_BYTES);
                let bytes = bytes.map_err(|error| match error.kind() {
                    io::ErrorKind::FileTooLarge => "the file is too large".into(),
                    _ => error.to_string(),
                })?;
                String::from_utf8_lossy(&bytes).into_owned()
            }
        };
        let declarations = Arc::new(Declarations::parse(&text));
        self.sources
            .insert(file.to_owned(), (version, declarations.clone()));
        Ok(declarations)
    }
}

/// Follows the declarations of one crate from file to file.
struct Walk<'a> {
    reader: &'a mut Reader,
    unsaved: &'a UnsavedTexts,
    build: &'a Build,
    /// How many more modules are listed.
    left: usize,
    /// The files that lead to the current one, which cannot be its modules.
    through: Vec<PathBuf>,
}

impl Walk<'_> {
    fn modules(&mut self, declared: &[Declaration], file: &Path, folder: &Folder) -> Vec<Module> {
        let mut modules = Vec::new();
        for declaration in declared {
            if self.left == 0 || self.reader.over.is_cancelled() {
                break;
            }
            self.left -= 1;
            modules.push(self.module(declaration, file, folder));
        }
        modules
    }

    fn module(&mut self, declaration: &Declaration, file: &Path, folder: &Folder) -> Module {
        let mut conditions = declaration.conditions.clone();
        let mut modules = Vec::new();
        let body = if let Some(inner) = &declaration.braces {
            modules = self.modules(inner, file, &folder.in_braces(declaration, self.build));
            Body::Braces
        } else if let Some((path, folder)) = self.find(declaration, folder) {
            if !self.through.contains(&path)
                && let Ok(found) = self.reader.read(&path, self.unsaved)
            {
                conditions.extend(found.conditions.iter().cloned());
                self.through.push(path.clone());
                modules = self.modules(&found.modules, &path, &folder);
                self.through.pop();
            }
            Body::File(path.into())
        } else {
            Body::Missing
        };
        let inactive = (conditions.iter()).any(|given| self.build.meets(given) == Some(false));
        Module {
            name: declaration.name.clone(),
            declared: (file.into(), declaration.point),
            body,
            conditions,
            inactive,
            modules,
        }
    }

    /// The file of a module without braces, and the folder of its modules.
    fn find(&self, module: &Declaration, folder: &Folder) -> Option<(PathBuf, Folder)> {
        let files = &self.reader.files;
        let exists = |path: &Path| {
            let file = identity(files, path);
            (self.unsaved.contains_key(&file) || files.is_file(&file)).then_some(file)
        };
        for (condition, path) in &module.paths {
            let met = (condition.as_ref()).map_or(Some(true), |given| self.build.meets(given));
            if met != Some(false) {
                let path = folder.path.join(path);
                let found = exists(&path).map(|file| (file, Folder::of(&path)));
                if found.is_some() || met == Some(true) {
                    return found;
                }
            }
        }
        let (folder, name) = (folder.with_own(), &module.name);
        let beside = folder.join(format!("{name}.rs"));
        let inside = folder.join(name).join("mod.rs");
        exists(&beside)
            .map(|file| (file, Folder::below(&beside)))
            .or_else(|| exists(&inside).map(|file| (file, Folder::of(&inside))))
    }
}

/// Where the files of a source's modules are.
struct Folder {
    path: PathBuf,
    /// The folder below it that a source such as `shapes.rs` has for its own
    /// modules. A path in an attribute does not start there.
    own: Option<PathBuf>,
}

impl Folder {
    /// For the root of a crate, a `mod.rs` and a file that an attribute names.
    fn of(source: &Path) -> Self {
        Self {
            path: source.parent().unwrap_or(source).to_owned(),
            own: None,
        }
    }

    /// For a file that is found by the name of its module.
    fn below(source: &Path) -> Self {
        Self {
            own: source.file_stem().map(PathBuf::from),
            ..Self::of(source)
        }
    }

    fn with_own(&self) -> PathBuf {
        match &self.own {
            Some(own) => self.path.join(own),
            None => self.path.clone(),
        }
    }

    /// For the modules between the braces of `module`.
    fn in_braces(&self, module: &Declaration, build: &Build) -> Self {
        let named = module.paths.iter().find(|(condition, _)| {
            (condition.as_ref()).is_none_or(|given| build.meets(given) == Some(true))
        });
        Self {
            path: match named {
                Some((_, path)) => self.path.join(path),
                None => self.with_own().join(&module.name),
            },
            own: None,
        }
    }
}

impl Declarations {
    fn parse(text: &str) -> Self {
        let source = SourceFile::parse(text, Edition::CURRENT).tree();
        let mut conditions = Vec::new();
        for attribute in source.attrs() {
            if let Some(ast::Meta::CfgMeta(cfg)) = attribute.meta() {
                conditions.extend(condition(cfg.cfg_predicate()));
            }
        }
        Self {
            conditions,
            modules: declared(source.items(), text),
        }
    }
}

fn declared(items: impl Iterator<Item = ast::Item>, text: &str) -> Vec<Declaration> {
    items
        .filter_map(|item| match item {
            ast::Item::Module(module) => Declaration::of(&module, text),
            _ => None,
        })
        .collect()
}

impl Declaration {
    fn of(module: &ast::Module, text: &str) -> Option<Self> {
        let name = module.name()?;
        let mut declaration = Self {
            point: point(text, name.syntax().text_range().start().into()),
            name: name.text().trim_start_matches("r#").to_owned(),
            conditions: Vec::new(),
            paths: Vec::new(),
            braces: (module.item_list()).map(|list| declared(list.items(), text)),
        };
        for attribute in module.attrs().filter_map(|attribute| attribute.meta()) {
            declaration.apply(&attribute, None);
        }
        Some(declaration)
    }

    /// Takes up an attribute that applies if `given` holds.
    fn apply(&mut self, attribute: &ast::Meta, given: Option<&str>) {
        match attribute {
            ast::Meta::CfgMeta(cfg) if given.is_none() => {
                self.conditions.extend(condition(cfg.cfg_predicate()));
            }
            ast::Meta::CfgAttrMeta(attributes) => {
                let Some(inner) = condition(attributes.cfg_predicate()) else {
                    return;
                };
                let both = given.map_or(inner.clone(), |given| format!("all({given}, {inner})"));
                for attribute in attributes.metas() {
                    self.apply(&attribute, Some(&both));
                }
            }
            ast::Meta::KeyValueMeta(pair)
                if (pair.path()).is_some_and(|name| name.syntax().text() == "path") =>
            {
                if let Some(ast::Expr::Literal(value)) = pair.expr()
                    && let ast::LiteralKind::String(path) = value.kind()
                    && let Ok(path) = path.value()
                {
                    let given = given.map(str::to_owned);
                    self.paths.push((given, path.into_owned()));
                }
            }
            _ => {}
        }
    }
}

/// The files of the test modules in the crate with the root `main`, as they are
/// on disk.
pub(crate) fn test_files(files: &Files, main: &Path) -> BTreeSet<PathBuf> {
    fn collect(modules: Vec<Module>, is_inside: bool, files: &mut BTreeSet<PathBuf>) {
        for module in modules {
            let is_for_tests = is_inside || module.is_for_tests();
            collect(module.modules, is_for_tests, files);
            if let Body::File(file) = module.body
                && is_for_tests
            {
                files.insert(file.into());
            }
        }
    }
    let mut reader = Reader::new(files, Cancellation::default());
    let modules = reader.modules(main, &Build::default(), &UnsavedTexts::default());
    let mut found = BTreeSet::new();
    collect(modules.unwrap_or_default(), false, &mut found);
    found
}

/// The file of `module`, which the source `file` with this `text` declares
/// without braces. Whether `file` is the root of a crate is not known here. So
/// it is looked for in the folder that other files have for their modules, and
/// then beside `file`.
pub fn module_file(
    files: &Files,
    file: &Path,
    text: &str,
    module: &ast::Module,
) -> Option<PathBuf> {
    let declaration = Declaration::of(module, text).filter(|found| found.braces.is_none())?;
    let walk = Walk {
        reader: &mut Reader::new(files, Cancellation::default()),
        unsaved: &UnsavedTexts::default(),
        build: &Build::default(),
        left: 0,
        through: Vec::new(),
    };
    let mut folders = [Folder::below(file), Folder::of(file)].into_iter();
    folders.find_map(|folder| Some(walk.find(&declaration, &folder)?.0))
}

/// Whether only builds for tests have `module`, by its own attributes.
pub fn is_test_code(module: &ast::Module) -> bool {
    module.attrs().any(|attribute| match attribute.meta() {
        Some(ast::Meta::CfgMeta(cfg)) => {
            condition(cfg.cfg_predicate()).is_some_and(|given| asks_for_tests(&given))
        }
        _ => false,
    })
}

fn asks_for_tests(condition: &str) -> bool {
    fn asks(condition: &CfgExpr) -> bool {
        match condition {
            CfgExpr::Value(Cfg::Name(name)) => name.as_str() == "test",
            CfgExpr::All(parts) => parts.iter().any(asks),
            _ => false,
        }
    }
    CfgExpr::from_str(condition).is_ok_and(|condition| asks(&condition))
}

/// A condition on one line.
fn condition(predicate: Option<ast::CfgPredicate>) -> Option<String> {
    let text = predicate?.syntax().text().to_string();
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// The place of a byte offset.
pub(crate) fn point(text: &str, offset: usize) -> TextPoint {
    let before = &text[..offset];
    let line = before.rfind('\n').map_or(0, |end| end + 1);
    TextPoint::new(
        before.matches('\n').count() + 1,
        before[line..].chars().count() + 1,
    )
}

impl Build {
    /// Whether `condition` holds. `None` if that is not known, as for a
    /// condition that a build script sets. Code for tests is not left out.
    fn meets(&self, condition: &str) -> Option<bool> {
        self.check(&CfgExpr::from_str(condition).ok()?)
    }

    fn check(&self, condition: &CfgExpr) -> Option<bool> {
        match condition {
            CfgExpr::True => Some(true),
            CfgExpr::False => Some(false),
            CfgExpr::Not(inner) => self.check(inner).map(|met| !met),
            CfgExpr::All(parts) => self.decide(parts, false),
            CfgExpr::Any(parts) => self.decide(parts, true),
            CfgExpr::Value(Cfg::KeyPair(key, value)) if key.as_str() == "feature" => {
                let on = self.features.contains(value);
                (on || self.only_these).then_some(on)
            }
            CfgExpr::Value(_) if !self.native => None,
            CfgExpr::Value(Cfg::Name(name)) => match name.as_str() {
                "unix" => Some(cfg!(unix)),
                "windows" => Some(cfg!(windows)),
                _ => None,
            },
            CfgExpr::Value(Cfg::KeyPair(key, value)) => {
                let own = match key.as_str() {
                    "target_os" => std::env::consts::OS,
                    "target_family" => std::env::consts::FAMILY,
                    "target_arch" => std::env::consts::ARCH,
                    _ => return None,
                };
                Some(value == own)
            }
        }
    }

    /// `decisive` if one of `parts` is, and its opposite if all of them are
    /// that.
    fn decide(&self, parts: &[CfgExpr], decisive: bool) -> Option<bool> {
        let parts: Vec<_> = parts.iter().map(|part| self.check(part)).collect();
        if parts.contains(&Some(decisive)) {
            Some(decisive)
        } else {
            (!parts.contains(&None)).then_some(!decisive)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use retrowork_platform::here;

    use super::*;

    /// Writes a crate and lists its modules, each with what leads to it.
    fn list(files: &[(&str, &str)], build: &Build) -> Vec<String> {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let modules = (Reader::new(here().files(), Cancellation::default()))
            .modules(&root.join(files[0].0), build, &UnsavedTexts::new())
            .unwrap();
        let mut lines = Vec::new();
        describe(&modules, &root, "", &mut lines);
        lines
    }

    fn describe(modules: &[Module], root: &Path, above: &str, lines: &mut Vec<String>) {
        for module in modules {
            let body = match &module.body {
                Body::Braces => "{}".to_owned(),
                Body::File(path) => path.strip_prefix(root).unwrap().display().to_string(),
                Body::Missing => "missing".to_owned(),
            };
            let name = format!("{above}{}", module.name);
            let off = if module.inactive { " off" } else { "" };
            lines.push(format!("{name} {body}{off}"));
            describe(&module.modules, root, &format!("{name}::"), lines);
        }
    }

    #[test]
    fn files_are_found_where_the_compiler_looks_for_them() {
        let modules = list(
            &[
                (
                    "src/lib.rs",
                    "mod shapes; pub(crate) mod util; mod r#type; mod gone;\n\
                     #[path = \"odd/place.rs\"] mod renamed;\n\
                     mod outer { mod inner; #[path = \"x.rs\"] mod named; }\n\
                     #[path = \"else\"] mod moved { mod deep; }",
                ),
                (
                    "src/shapes.rs",
                    "mod circle; #[path = \"square.rs\"] mod square; mod more { mod star; }",
                ),
                ("src/shapes/circle.rs", ""),
                ("src/square.rs", "mod side;"),
                ("src/side.rs", ""),
                ("src/shapes/more/star.rs", ""),
                ("src/util/mod.rs", "mod text;"),
                ("src/util/text.rs", "mod lines { }"),
                ("src/type.rs", ""),
                ("src/odd/place.rs", "mod neighbour;"),
                ("src/odd/neighbour.rs", ""),
                ("src/outer/inner.rs", ""),
                ("src/outer/x.rs", ""),
                ("src/else/deep.rs", ""),
            ],
            &Build::default(),
        );
        assert_eq!(
            modules,
            [
                "shapes src/shapes.rs",
                "shapes::circle src/shapes/circle.rs",
                "shapes::square src/square.rs",
                "shapes::square::side src/side.rs",
                "shapes::more {}",
                "shapes::more::star src/shapes/more/star.rs",
                "util src/util/mod.rs",
                "util::text src/util/text.rs",
                "util::text::lines {}",
                "type src/type.rs",
                "gone missing",
                "renamed src/odd/place.rs",
                "renamed::neighbour src/odd/neighbour.rs",
                "outer {}",
                "outer::inner src/outer/inner.rs",
                "outer::named src/outer/x.rs",
                "moved {}",
                "moved::deep src/else/deep.rs",
            ]
        );
    }

    #[test]
    fn conditions_choose_files_and_tell_what_the_build_leaves_out() {
        let build = Build {
            features: BTreeSet::from(["fast".to_owned()]),
            only_these: true,
            native: true,
        };
        let files = [
            (
                "lib.rs",
                "#[cfg(test)] mod tests {}\n\
                 #[cfg(not(test))] mod real {}\n\
                 #[cfg(feature = \"fast\")] mod fast {}\n\
                 #[cfg(all(unix, feature = \"slow\"))] mod slow {}\n\
                 #[cfg(any(custom, not(unix)))] mod unknown {}\n\
                 #[cfg_attr(windows, path = \"win.rs\")] #[cfg_attr(unix, path = \"nix.rs\")] mod os;\n\
                 mod old;",
            ),
            ("win.rs", ""),
            ("nix.rs", ""),
            ("old.rs", "#![cfg(windows)]\nmod below {}"),
        ];
        let modules = list(&files, &build);
        assert_eq!(
            modules,
            [
                "tests {}",
                "real {}",
                "fast {}",
                "slow {} off",
                "unknown {}",
                "os nix.rs",
                "old old.rs off",
                "old::below {}",
            ]
        );
        let elsewhere = list(&files, &Build::default());
        assert!(!elsewhere.iter().any(|line| line.ends_with("off")));
    }

    #[test]
    fn a_file_that_leads_back_to_itself_ends_there() {
        let files = [
            ("lib.rs", "mod a;"),
            ("a.rs", "#[path = \"lib.rs\"] mod b;"),
        ];
        assert_eq!(list(&files, &Build::default()), ["a a.rs", "a::b lib.rs"]);
    }

    #[test]
    fn unsaved_text_and_later_saves_change_the_modules() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap().join("lib.rs");
        fs::write(&root, "mod saved {}").unwrap();
        let mut reader = Reader::new(here().files(), Cancellation::default());
        let mut names = |unsaved: &UnsavedTexts| {
            let modules = reader.modules(&root, &Build::default(), unsaved).unwrap();
            let module = &modules[0];
            (module.name.clone(), module.declared.1)
        };
        assert_eq!(
            names(&UnsavedTexts::new()),
            ("saved".into(), TextPoint::new(1, 5))
        );
        let text = Rope::from_str("// ü\n/* ü */ mod typed {");
        let document = serde_json::from_str("1").unwrap();
        let unsaved = HashMap::from([(root.clone(), ((document, 1), text))]);
        assert_eq!(names(&unsaved), ("typed".into(), TextPoint::new(2, 13)));
        fs::write(&root, "mod longer_name {}").unwrap();
        assert_eq!(
            names(&UnsavedTexts::new()),
            ("longer_name".into(), TextPoint::new(1, 5))
        );
    }

    #[test]
    fn files_of_test_modules_are_known_by_their_declaration() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("checks")).unwrap();
        for (name, text) in [
            ("lib.rs", "mod code;\n#[cfg(test)]\nmod checks;\n"),
            ("code.rs", "fn half() {}\n"),
            ("checks.rs", "mod help;\n"),
            ("checks/help.rs", "fn two() {}\n"),
        ] {
            fs::write(root.join(name), text).unwrap();
        }
        let files = ["checks.rs", "checks/help.rs"].map(|name| root.join(name));
        let found = |main: &str| test_files(here().files(), &root.join(main));
        assert_eq!(found("lib.rs"), files.into());
        assert_eq!(found("gone.rs"), BTreeSet::new());

        let found = |file: &str, text: &str| {
            let tree = SourceFile::parse(text, Edition::CURRENT).tree();
            let Some(ast::Item::Module(module)) = tree.items().next() else {
                panic!("no module in {text}");
            };
            let found = module_file(here().files(), &root.join(file), text, &module)?;
            Some(found.strip_prefix(&root).unwrap().display().to_string())
        };
        assert_eq!(found("lib.rs", "mod checks;").unwrap(), "checks.rs");
        assert_eq!(found("checks.rs", "mod help;").unwrap(), "checks/help.rs");
        assert_eq!(found("lib.rs", "mod checks {}"), None);
        assert_eq!(found("lib.rs", "mod gone;"), None);
    }
}
