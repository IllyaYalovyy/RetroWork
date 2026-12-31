//! What only rust-analyzer does or means.

use retrowork_language_server::{AnalysisHealth, AnalysisStatus, DocumentedItem, Unformatted};
use serde_json::{Value, json};

/// The command of the offer to go to a type that an item mentions.
pub(super) const GO_TO: &str = "rust-analyzer.gotoLocation";
/// The notification about the state of the analysis.
pub(super) const STATUS: &str = "experimental/serverStatus";

/// The extensions of the protocol that rust-analyzer is told the client knows.
pub(super) fn experimental_capabilities() -> Value {
    json!({
        "serverStatusNotification": true,
        // It names the types that an item mentions, and says what to fill in after a
        // code action.
        "hoverActions": true,
        "snippetTextEdit": true,
        "commands": { "commands": [GO_TO] },
    })
}

/// Reads the parameters of [`STATUS`].
pub(super) fn status(params: Value) -> Option<AnalysisStatus> {
    let health = match params["health"].as_str()? {
        "ok" => AnalysisHealth::Ok,
        "warning" => AnalysisHealth::Warning,
        "error" => AnalysisHealth::Error,
        _ => return None,
    };
    Some(AnalysisStatus {
        health,
        is_at_rest: params["quiescent"].as_bool()?,
        message: params["message"].as_str().map(str::to_owned),
    })
}

/// Says why code was not formatted. rust-analyzer answers `null` when rustfmt failed, too,
/// and gives the reason only in its log.
pub(super) fn formatting_hint(answer: Unformatted<'_>) -> Option<String> {
    match answer {
        Unformatted::Failed(reason) => {
            let lower = reason.to_ascii_lowercase();
            let is_missing = lower.contains("rustfmt")
                && [
                    "not installed",
                    "not available",
                    "failed to spawn",
                    "not found",
                    "no such file",
                ]
                .iter()
                .any(|phrase| lower.contains(phrase));
            is_missing.then(|| format!("{reason}. Run `rustup component add rustfmt`."))
        }
        Unformatted::Null {
            selection,
            problems,
        } => {
            // Rustfmt formats only what it can parse.
            let error = (problems.iter())
                .find(|problem| problem.details.code.as_deref() == Some("syntax-error"));
            if let Some(error) = error {
                let message = error.message.trim_start_matches("Syntax Error: ");
                return Some(format!(
                    "Syntax error in line {}: {message}",
                    error.start.line
                ));
            }
            let prerequisite = if selection {
                " Selection formatting requires nightly rustfmt."
            } else {
                ""
            };
            Some(format!(
                "No edits returned. Formatting could not be confirmed.{prerequisite} If rustfmt is missing, run `rustup component add rustfmt`. See Language Server in Output for details."
            ))
        }
    }
}

/// The item that a page of generated documentation describes, for example
/// `https://docs.rs/app/1.0.0/app/shapes/struct.Circle.html#method.area`.
pub(super) fn documented_item(address: &url::Url) -> Option<DocumentedItem> {
    let mut segments: Vec<_> = address.path_segments()?.collect();
    // The crate and its version, or the channel of the standard library.
    let skipped = match address.host_str()? {
        "docs.rs" => 2,
        "doc.rust-lang.org" => 1,
        _ => return None,
    };
    let page = segments.pop()?;
    let mut path: Vec<_> = segments.into_iter().skip(skipped).collect();
    if page != "index.html" && !path.is_empty() {
        let (_kind, name) = page.strip_suffix(".html")?.split_once('.')?;
        path.push(name);
    }
    let item = (*path.last()?).to_owned();
    let member = (address.fragment())
        .and_then(|fragment| fragment.split_once('.'))
        .filter(|(kind, _)| {
            matches!(
                *kind,
                "method" | "tymethod" | "variant" | "structfield" | "associatedconstant"
            )
        })
        .map(|(_, name)| name.to_owned());
    // A member is found by its own name, everything else by its path.
    let (query, name, container) = match member {
        Some(member) => (member.clone(), member, Some(item)),
        None => (format!("::{}", path.join("::")), item, None),
    };
    Some(DocumentedItem {
        search: json!({
            "query": query,
            "searchScope": "workspaceAndDependencies",
            "searchKind": "allSymbols",
        }),
        name,
        container,
    })
}

#[cfg(test)]
mod tests {
    use retrowork_platform::{
        DiagnosticDetails, Severity, TextPoint, document_session::Diagnostic,
    };

    use super::*;

    #[test]
    fn pages_of_generated_documentation_name_their_item() {
        let item = |address: &str| {
            let item = documented_item(&address.parse().unwrap())?;
            let query = item.search["query"].as_str().unwrap().to_owned();
            Some((query, item.name, item.container))
        };
        let found = |query: &str, name: &str, container: Option<&str>| {
            Some((query.into(), name.into(), container.map(Into::into)))
        };
        assert_eq!(
            item("https://docs.rs/app/0.1.0/app/shapes/struct.Circle.html"),
            found("::app::shapes::Circle", "Circle", None)
        );
        assert_eq!(
            item("https://doc.rust-lang.org/stable/core/option/enum.Option.html#variant.None"),
            found("None", "None", Some("Option"))
        );
        assert_eq!(
            item("https://docs.rs/app/0.1.0/app/shapes/index.html#examples"),
            found("::app::shapes", "shapes", None)
        );
        for elsewhere in [
            "https://crates.io/keywords/hasher",
            "https://docs.rs/app",
            "https://doc.rust-lang.org/book/ch01-00-getting-started.html",
        ] {
            assert_eq!(item(elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn an_answer_without_edits_is_explained() {
        let null = |selection, problems: &[Diagnostic]| {
            formatting_hint(Unformatted::Null {
                selection,
                problems,
            })
            .unwrap()
        };
        assert!(null(false, &[]).contains("rustup component add rustfmt"));
        assert!(!null(false, &[]).contains("nightly"));
        assert!(null(true, &[]).contains("requires nightly rustfmt"));
        // A syntax error that is known is the likely reason.
        let error = Diagnostic {
            start: TextPoint::new(1, 7),
            end: TextPoint::new(1, 7),
            severity: Severity::Error,
            message: "Syntax Error: expected SEMICOLON".into(),
            source: "rust-analyzer".into(),
            details: DiagnosticDetails {
                code: Some("syntax-error".into()),
                ..Default::default()
            }
            .into(),
        };
        assert_eq!(
            null(true, &[error]),
            "Syntax error in line 1: expected SEMICOLON"
        );
        let failed = |reason| formatting_hint(Unformatted::Failed(reason));
        assert_eq!(
            failed("Failed to spawn rustfmt").as_deref(),
            Some("Failed to spawn rustfmt. Run `rustup component add rustfmt`.")
        );
        assert_eq!(failed("cancelled"), None);
    }

    #[test]
    fn the_status_is_read() {
        let read = |health: &str| {
            status(json!({ "health": health, "quiescent": true, "message": "a reason" }))
        };
        assert_eq!(
            read("warning"),
            Some(AnalysisStatus {
                health: AnalysisHealth::Warning,
                is_at_rest: true,
                message: Some("a reason".into()),
            })
        );
        assert_eq!(read("unknown"), None);
    }
}
