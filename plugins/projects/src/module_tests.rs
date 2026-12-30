//! Lists the tests of a module.

use std::collections::BTreeSet;

use retrowork_host::task::{OutputLine, Stream};

use crate::ProjectProvider;

/// Collects only test paths directly descended from the selected module.
/// Listing text from Cargo and unrelated test names do not enter the selection.
pub(crate) struct Listing {
    prefix: String,
    names: BTreeSet<String>,
    bytes: usize,
    overflow: bool,
}

impl Listing {
    pub(crate) fn new(module: &str) -> Self {
        let path = module
            .split("::")
            .map(|part| part.strip_prefix("r#").unwrap_or(part))
            .collect::<Vec<_>>()
            .join("::");
        Self {
            prefix: format!("{path}::"),
            names: BTreeSet::new(),
            bytes: 0,
            overflow: false,
        }
    }

    /// Returns whether to forward the line to the provider as ordinary output.
    pub(crate) fn keep_line(&mut self, provider: &dyn ProjectProvider, line: &OutputLine) -> bool {
        if line.stream == Stream::Stdout && line.truncated && !line.text.starts_with('{') {
            self.overflow = true;
            return false;
        }
        let Some(name) = provider.listed_test(line) else {
            return true;
        };
        if !self.overflow && name.starts_with(&self.prefix) && !self.names.contains(name) {
            self.bytes += name.len();
            if self.names.len() >= MAX_TESTS || self.bytes > 2 * 1024 * 1024 {
                self.overflow = true;
            } else {
                self.names.insert(name.to_owned());
            }
        }
        false
    }

    pub(crate) fn names(self) -> Result<Vec<String>, String> {
        if self.overflow {
            return Err("the module's test listing exceeded the supported size".into());
        }
        if self.names.is_empty() {
            return Err("the selected target lists no tests in this module".into());
        }
        Ok(self.names.into_iter().collect())
    }
}

/// Tests kept per run; later results are counted, not listed.
pub(crate) const MAX_TESTS: usize = 20_000;
