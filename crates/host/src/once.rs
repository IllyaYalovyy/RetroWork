//! Texts that a message has once, however often its value has them.
//!
//! The fields that take part say `#[serde(with = "retrowork_host::once")]`.

use std::{
    cell::RefCell,
    collections::{HashMap, hash_map::Entry},
    sync::Arc,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// A value whose equal texts travel once, and are one text again where it arrives.
///
/// None of its types may be read out of order, as untagged and flattened ones are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnceEach<T>(pub T);

thread_local! {
    /// The texts of the value that this thread writes, with their position among them.
    static WRITTEN: RefCell<Option<HashMap<Arc<str>, usize>>> = const { RefCell::new(None) };
    /// The texts of the value that this thread reads.
    static READ: RefCell<Option<Vec<Arc<str>>>> = const { RefCell::new(None) };
}

/// How a text travels.
#[derive(Serialize, Deserialize)]
enum Sent<T> {
    Nothing,
    New(T),
    /// The one at this position, which came before.
    Again(usize),
}

impl<T: Serialize> Serialize for OnceEach<T> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let outer = WRITTEN.replace(Some(HashMap::new()));
        let result = self.0.serialize(to);
        WRITTEN.set(outer);
        result
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OnceEach<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let outer = READ.replace(Some(Vec::new()));
        let result = T::deserialize(from);
        READ.set(outer);
        result.map(Self)
    }
}

/// Writes a text of a [`OnceEach`]. Outside of one it is written as it is.
pub fn serialize<S: Serializer>(text: &Option<Arc<str>>, to: S) -> Result<S::Ok, S::Error> {
    let before = text.as_ref().and_then(|text| {
        WRITTEN.with_borrow_mut(|written| {
            let written = written.as_mut()?;
            let next = written.len();
            match written.entry(Arc::clone(text)) {
                Entry::Occupied(before) => Some(*before.get()),
                Entry::Vacant(new) => {
                    new.insert(next);
                    None
                }
            }
        })
    });
    let sent = match (text, before) {
        (_, Some(position)) => Sent::Again(position),
        (Some(text), None) => Sent::New(&**text),
        (None, None) => Sent::Nothing,
    };
    sent.serialize(to)
}

/// Reads a text of a [`OnceEach`].
pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Arc<str>>, D::Error> {
    match Sent::<Arc<str>>::deserialize(from)? {
        Sent::Nothing => Ok(None),
        Sent::New(text) => {
            READ.with_borrow_mut(|read| {
                if let Some(read) = read {
                    read.push(Arc::clone(&text));
                }
            });
            Ok(Some(text))
        }
        Sent::Again(position) => READ
            .with_borrow(|read| read.as_ref()?.get(position).cloned())
            .map(Some)
            .ok_or_else(|| D::Error::custom("a text did not come before it is named")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Kind, copy, encode};

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct Texts {
        #[serde(with = "crate::once")]
        old: Option<Arc<str>>,
        #[serde(with = "crate::once")]
        new: Option<Arc<str>>,
    }

    #[test]
    fn equal_texts_travel_once_and_are_one_text_again() {
        let long = "a line of a source\n".repeat(1_000);
        let text = |text: &str| Some(Arc::<str>::from(text));
        let sent = OnceEach(vec![
            Texts {
                old: text(&long),
                new: None,
            },
            Texts {
                old: text("short"),
                new: text(&long),
            },
            Texts {
                old: text(&long),
                new: text("short"),
            },
        ]);
        let length = encode(Kind::Event, &sent).unwrap().len();
        assert!(length < long.len() + 200, "{length}");

        let arrived = copy(&sent).unwrap();
        assert_eq!(arrived, sent);
        let [first, second, third] = &arrived.0[..] else {
            panic!("three came");
        };
        let is_same = |a: &Option<Arc<str>>, b: &Option<Arc<str>>| {
            Arc::ptr_eq(a.as_ref().unwrap(), b.as_ref().unwrap())
        };
        assert!(is_same(&first.old, &second.new) && is_same(&first.old, &third.old));
        assert!(is_same(&second.old, &third.new));

        // Alone each has its text, and the next value starts anew.
        assert_eq!(copy(&sent.0[2]).unwrap(), sent.0[2]);
        assert_eq!(copy(&sent).unwrap(), sent);
    }
}
