//! What code may need: the fields of a struct that other code uses already,
//! what the language server misses, and what a language model proposes.

use retrowork_assistant::{Answer, Model, Topic};
use retrowork_platform::{Shell, TextPoint, document_session::DocumentSession, markdown_text};
use serde::Deserialize;
use serde_json::json;

use crate::window::{
    code::{Code, Kind, Part, is_expression},
    facts::Missing,
};

const FIELDS: &str = "\
You help a programmer who writes Rust by hand. They are defining the struct that the question \
names. Propose the fields that it most likely needs besides those it has, the most certain first. \
Rely on its name, its documentation and the code around it, and prefer types that this code \
already has. Give at most 7 fields, and fewer when you are not sure. `doc` is one short sentence \
in the style of the file, without slashes. `value` is a typical value as a Rust expression.";

const VALUES: &str = "\
You help a programmer who writes Rust by hand. They are writing a value of the struct that the \
question names, which still lacks some fields. Give each of these the expression that the \
programmer most likely wants there. Rely on the documentation of the field and on the code around \
the value, and use the variables, constants and functions that this code has. Where nothing \
fits, give a typical value.";

/// Something that code may need, with what is known about it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Suggestion {
    pub(crate) part: Part,
    /// Where code uses the field although the struct has none of the name.
    used: Option<String>,
}

/// A field that code uses although its struct has none of the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Used {
    name: String,
    /// The file and the line of the first use.
    place: String,
}

/// The fields in the answer of a model.
#[derive(Deserialize)]
struct Proposed {
    fields: Vec<ProposedField>,
}

#[derive(Deserialize)]
struct ProposedField {
    name: String,
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    doc: String,
    value: String,
}

/// Who proposes: a quick model, because the user goes on writing meanwhile.
pub(crate) const MODEL: Model = Model::Quick;

/// What a model is asked to do: to propose fields for the definition of a
/// struct, or else values for them.
pub(crate) fn topic(kind: &Kind) -> Topic {
    let (purpose, instructions, asked): (_, _, &[&str]) = match kind {
        Kind::Definition { .. } => (
            "Fields for a struct",
            FIELDS,
            &["name", "type", "doc", "value"],
        ),
        _ => ("Values for a struct", VALUES, &["name", "value"]),
    };
    let text = |name: &&str| ((*name).to_owned(), json!({ "type": "string" }));
    let field = json!({
        "type": "object",
        "additionalProperties": false,
        "required": asked,
        "properties": asked.iter().map(text).collect::<serde_json::Map<_, _>>(),
    });
    Topic {
        purpose: purpose.into(),
        model: MODEL,
        instructions: instructions.into(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["fields"],
            "properties": { "fields": { "type": "array", "items": field } },
        }),
        folder: None,
    }
}

/// Asks what the struct `subject` in these `lines` needs, of which code uses the
/// fields `used`, or which values the `missing` fields get.
pub(crate) fn question(subject: &Code, lines: &str, used: &[Used], missing: &[Missing]) -> String {
    let name = &subject.name;
    let mut question = format!("The struct is `{name}` in this code:\n```rust\n{lines}\n```\n");
    if !used.is_empty() {
        let names: Vec<_> = used.iter().map(|used| format!("`{}`", used.name)).collect();
        let names = names.join(", ");
        question.push_str(&format!("Other code uses these fields already: {names}."));
    }
    let lacked: String = (missing.iter())
        .filter(|missing| !subject.has(&missing.part.name))
        .map(|Missing { part, .. }| {
            let docs = part.docs.lines().map(|line| format!("/// {line}\n"));
            let docs: String = docs.collect();
            let ty = if part.ty.is_empty() { "_" } else { &part.ty };
            format!("{docs}{}: {ty},\n", part.name)
        })
        .collect();
    if !lacked.is_empty() {
        question.push_str(&format!("It lacks these fields:\n```rust\n{lacked}```\n"));
    }
    question
}

/// The fields in `answer`. Those that are not Rust are left out.
pub(crate) fn proposed(kind: &Kind, answer: Answer) -> Result<Vec<Part>, String> {
    let proposed: Proposed = serde_json::from_value(answer.value)
        .map_err(|error| format!("The answer is not understood: {error}"))?;
    let field = |proposed: ProposedField| Part {
        name: proposed.name,
        ty: proposed.r#type,
        docs: proposed.doc.trim_start_matches('/').trim().to_owned(),
        value: proposed.value.trim().to_owned(),
    };
    let is_rust = |field: &Part| match kind {
        Kind::Definition { .. } => field.is_field(),
        _ => is_expression(&field.value),
    };
    Ok(proposed
        .fields
        .into_iter()
        .map(field)
        .filter(is_rust)
        .collect())
}

/// What the definition `subject` may need: fields in use first, then the
/// `proposed` ones, without those that it has.
pub(crate) fn needed(subject: &Code, used: &[Used], proposed: &[Part]) -> Vec<Suggestion> {
    let named = |name: &str| proposed.iter().find(|part| part.name == name).cloned();
    let in_use = used.iter().map(|Used { name, place }| Suggestion {
        part: named(name).unwrap_or_else(|| Part {
            name: name.clone(),
            ..Part::default()
        }),
        used: Some(place.clone()),
    });
    let is_used = |part: &&Part| used.iter().any(|used| used.name == part.name);
    let others = proposed.iter().filter(|part| !is_used(part));
    let others = others.map(|part| Suggestion {
        part: part.clone(),
        used: None,
    });
    (in_use.chain(others))
        .filter(|suggestion| !subject.has(&suggestion.part.name))
        .collect()
}

/// What of `missing` the code `subject` still lacks. It gets what is `proposed`
/// for it, if anything.
pub(crate) fn lacked(subject: &Code, missing: &[Missing], proposed: &[Part]) -> Vec<Suggestion> {
    let lacked = missing
        .iter()
        .filter(|missing| !subject.has(&missing.part.name));
    let suggestion = |missing: &Missing| {
        let mut part = missing.part.clone();
        if let Some(better) = proposed.iter().find(|proposed| proposed.name == part.name) {
            part.value.clone_from(&better.value);
        }
        Suggestion { part, used: None }
    };
    lacked.map(suggestion).collect()
}

/// About as many characters fit into a row of the list.
const ROW: usize = 40;

impl Suggestion {
    /// What to say about it, as Markdown: what gets into the code of `subject`,
    /// and why.
    pub(crate) fn text(&self, subject: &Code) -> String {
        let code = |code: &str| format!("```rust\n{code}\n```\n");
        let added = code(&subject.code_of(&self.part).0);
        let Part { docs, value, .. } = &self.part;
        match (&subject.kind, &self.used) {
            (Kind::Value { .. }, _) => {
                let title = Some(subject.title(&self.part));
                let cut = title.filter(|text| text.chars().count() > ROW);
                let whole = cut.map_or_else(String::new, |text| code(&text));
                format!("{whole}\n{docs}\n\n{added}")
            }
            (Kind::Match { .. } | Kind::Impl { .. }, _) => format!("{added}\n{docs}\n"),
            (Kind::Definition { .. }, Some(place)) => {
                format!("{added}\nUsed in {} already.\n", markdown_text(place))
            }
            (Kind::Definition { .. }, None) if value.is_empty() => added,
            (Kind::Definition { .. }, None) => format!("{added}\nFor example:\n{}", code(value)),
        }
    }
}

/// The fields of the struct `name` that it lacks for the code in open files,
/// as their compilers report it.
pub(crate) fn used(shell: &Shell, name: &str) -> Vec<Used> {
    let mut fields: Vec<Used> = Vec::new();
    let sessions = (shell.documents().iter()).filter_map(|document| document.provider.session());
    for session in sessions {
        for diagnostic in &*session.diagnostics() {
            if let Some(field) = missing_field(&diagnostic.message, name)
                && !fields.iter().any(|known| known.name == field)
            {
                fields.push(Used {
                    name: field.to_owned(),
                    place: written(&session, diagnostic.start),
                });
            }
        }
    }
    fields
}

fn written(session: &DocumentSession, point: TextPoint) -> String {
    let path = session.path();
    let file = path.file_name().unwrap_or(path.as_os_str());
    format!("{}:{}", file.to_string_lossy(), point.line)
}

/// The field that the struct `name` lacks according to a compiler's message.
fn missing_field<'a>(message: &'a str, name: &str) -> Option<&'a str> {
    let mut quoted = message.split('`').skip(1).step_by(2);
    let (first, second) = (quoted.next()?, quoted.next()?);
    let is_struct = |ty: &str| {
        let ty = ty.trim_start_matches(['&', '*']).trim_start_matches("mut ");
        ty.split('<').next().and_then(|ty| ty.rsplit("::").next()) == Some(name)
    };
    if message.starts_with("no field ") && is_struct(second) {
        Some(first)
    } else if message.contains(" has no field named ") && is_struct(first) {
        Some(second)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compilers_tell_which_fields_are_missing() {
        for message in [
            "no field `size` on type `Crate`",
            "no field `size` on type `&mut model::Crate<T>`",
            "struct `Crate` has no field named `size`",
        ] {
            assert_eq!(missing_field(message, "Crate"), Some("size"), "{message}");
            assert_eq!(missing_field(message, "Box"), None, "{message}");
        }
        assert_eq!(missing_field("cannot find type `Crate`", "Crate"), None);
        assert_eq!(
            missing_field("unused variable: `a` in `Crate`", "Crate"),
            None
        );
    }

    #[test]
    fn what_is_in_use_comes_first_and_what_exists_is_left_out() {
        let subject = &Code::around("struct Crate {\n    weight: f32,\n}", 20)[0];
        let used = ["size", "color"].map(|name| Used {
            name: name.into(),
            place: "main.rs:7".into(),
        });
        let answer = |fields| Answer {
            value: json!({ "fields": fields }),
            price: None,
        };
        let field = |name: &str, ty: &str, value: &str| json!({ "name": name, "type": ty, "doc": "/// About it.", "value": value });
        let proposed = |answer| proposed(&subject.kind, answer);
        let known = proposed(answer(json!([
            field("weight", "f32", "1.0"),
            field("label", "String", "String::new()"),
            field("two words", "u8", "0"),
            field("size", "u32", ""),
        ])));
        let shown: Vec<_> = (needed(subject, &used, &known.unwrap()).iter())
            .map(|suggestion| (suggestion.part.name.clone(), suggestion.text(subject)))
            .collect();
        let is_used = format!("Used in {} already.\n", markdown_text("main.rs:7"));
        let expected = [
            (
                "size",
                format!("```rust\n/// About it.\nsize: u32,\n```\n\n{is_used}"),
            ),
            ("color", format!("```rust\ncolor: ,\n```\n\n{is_used}")),
            (
                "label",
                "```rust\n/// About it.\nlabel: String,\n```\n\nFor example:\n\
                 ```rust\nString::new()\n```\n"
                    .to_owned(),
            ),
        ];
        assert_eq!(shown, expected.map(|(name, text)| (name.to_owned(), text)));
        assert!(proposed(answer(json!("none"))).is_err());
        assert!(question(subject, "", &used, &[]).contains("already: `size`, `color`."));
        // What the list cuts off is in the text.
        let value = &Code::around("fn f() { Crate {} }", 16)[0];
        let whole = |ty: &str| {
            let part = Part {
                name: "label".into(),
                ty: ty.into(),
                ..Part::default()
            };
            Suggestion { part, used: None }
                .text(value)
                .contains(&format!("label: {ty}"))
        };
        assert!(!whole("String") && whole("BTreeMap<String, Vec<Option<String>>>"));
        assert!(!question(subject, "", &[], &[]).contains("already"));
    }
}
