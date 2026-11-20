//! Rust: a bundled module that runs rust-analyzer for the Rust sources of
//! Cargo projects, through the Language Servers module.
//!
//! A `.rs` file is analysed with the nearest folder above it that has a
//! `Cargo.toml`; rust-analyzer finds the workspace of that package itself.
//! Files of one package share a server; each package of a workspace gets its
//! own.
//!
//! Cargo build scripts and procedural macros run code from the project. This
//! module turns both off in rust-analyzer, as well as checking on save, so
//! opening a project never builds or runs its code. Analysis of code generated
//! by them is therefore incomplete.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use retrowork_language_server::{LanguageServers, ServerSpec};
use retrowork_platform::{ActivationContext, ActivationError, Dependency, Module, ModuleManifest};
use semver::Version;
use serde_json::json;

/// Module id of the Rust module.
pub const MODULE_ID: &str = "retrowork.rust";

/// How rust-analyzer is started and configured.
pub fn rust_analyzer() -> ServerSpec {
    ServerSpec {
        name: "rust-analyzer".into(),
        language_id: "rust".into(),
        extensions: vec!["rs".into()],
        program: "rust-analyzer".into(),
        args: Vec::new(),
        initialization_options: json!({
            "cargo": { "buildScripts": { "enable": false } },
            "procMacro": { "enable": false },
            "checkOnSave": false,
            "cachePriming": { "enable": false },
        }),
        root: cargo_root,
        start_timeout: Duration::from_secs(30),
        install_hint: "Install it with `rustup component add rust-analyzer`, \
                       then use Tools > Restart Language Servers."
            .into(),
    }
}

/// The nearest folder above `file` that has a `Cargo.toml`. Looks at file
/// metadata only.
pub fn cargo_root(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|folder| folder.join("Cargo.toml").is_file())
        .map(Path::to_path_buf)
}

/// The Rust module. It needs the Language Servers module.
#[derive(Default)]
pub struct RustModule;

impl Module for RustModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::bundled(
            MODULE_ID,
            "Rust",
            Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version is semver"),
        )
        .depends_on(Dependency::literal(
            retrowork_language_server::MODULE_ID,
            "^0.1",
        ))
    }

    fn activate(&self, cx: &mut ActivationContext<'_>) -> Result<(), ActivationError> {
        let servers: Rc<LanguageServers> = cx.require_service()?;
        servers.register(cx, rust_analyzer())
    }
}
