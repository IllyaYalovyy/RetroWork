//! The text of an editor in a message.

use std::ops::Deref;

use ropey::Rope;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The text of an editor at one moment, for a message to a [work](retrowork_host::work).
/// A copy is cheap. It travels as plain text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorText(pub Rope);

impl Deref for EditorText {
    type Target = Rope;

    fn deref(&self) -> &Rope {
        &self.0
    }
}

impl From<Rope> for EditorText {
    fn from(text: Rope) -> Self {
        Self(text)
    }
}

impl Serialize for EditorText {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EditorText {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        Ok(Self(Rope::from_str(&String::deserialize(from)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_arrives_as_it_was_sent() {
        for text in [
            "",
            "one\r\ntwo\n",
            &"a line that is not short\n".repeat(1_000),
        ] {
            let sent = EditorText(Rope::from_str(text));
            let message = serde_json::to_string(&sent).unwrap();
            let received: EditorText = serde_json::from_str(&message).unwrap();
            assert_eq!(received, sent);
        }
    }
}
