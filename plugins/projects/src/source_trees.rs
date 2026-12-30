//! Names the target whose modules a language shows.

use std::path::PathBuf;

/// Cargo or another provider's target identity and canonical crate source.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct SourceTreeTarget {
    /// Stable identity of the owning package within the project.
    pub unit: String,
    /// Opaque Cargo metadata package identity, when supplied by the provider.
    pub package_id: Option<String>,
    /// Stable identity of the target within its package.
    pub target: String,
    /// Canonical path of the target's source.
    pub source: PathBuf,
}
