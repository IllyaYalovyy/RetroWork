//! JSON values that travel as JSON text.
//!
//! A field whose type has a [`serde_json::Value`] somewhere says
//! `#[serde(with = "retrowork_host::json")]`. Without that, each `null` in the value would
//! arrive as an empty list.

use serde::{Deserialize as _, Deserializer, Serialize, Serializer, de::DeserializeOwned};

/// Writes a value as JSON text.
pub fn serialize<S: Serializer>(value: &impl Serialize, to: S) -> Result<S::Ok, S::Error> {
    let text = serde_json::to_string(value).map_err(serde::ser::Error::custom)?;
    to.serialize_str(&text)
}

/// Reads a value from its JSON text.
pub fn deserialize<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<T, D::Error> {
    let text = String::deserialize(from)?;
    let mut json = serde_json::Deserializer::from_str(&text);
    // The sender had the value in memory, so it is not too deep. A limit here would end
    // the work instead of refusing the value where it comes from.
    json.disable_recursion_limit();
    T::deserialize(&mut json).map_err(serde::de::Error::custom)
}
