//! Paths that travel as the disk has them.
//!
//! A `PathBuf` field with `#[serde(with = "retrowork_host::raw_path")]` does so, too.

use std::{
    borrow::Borrow,
    ffi::OsString,
    fmt,
    ops::Deref,
    os::unix::ffi::OsStringExt as _,
    path::{Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error, Visitor},
};

/// The path of something that was found on a disk, where names need not be text.
///
/// A `PathBuf` can only be a part of a message when it is UTF-8. This path always can:
/// it travels as its bytes. In JSON it is text if it is UTF-8.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RawPath(PathBuf);

impl Deref for RawPath {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for RawPath {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Borrow<Path> for RawPath {
    fn borrow(&self) -> &Path {
        &self.0
    }
}

impl From<PathBuf> for RawPath {
    fn from(path: PathBuf) -> Self {
        Self(path)
    }
}

impl From<&Path> for RawPath {
    fn from(path: &Path) -> Self {
        Self(path.to_owned())
    }
}

impl From<OsString> for RawPath {
    fn from(name: OsString) -> Self {
        Self(name.into())
    }
}

impl From<RawPath> for PathBuf {
    fn from(path: RawPath) -> Self {
        path.0
    }
}

impl fmt::Debug for RawPath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl Serialize for RawPath {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        serialize(self, to)
    }
}

/// Writes a path as a [`RawPath`] is written.
pub fn serialize<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
    match path.to_str() {
        Some(text) if to.is_human_readable() => to.serialize_str(text),
        _ => to.serialize_bytes(path.as_os_str().as_encoded_bytes()),
    }
}

/// Reads a path that was written as a [`RawPath`].
pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<PathBuf, D::Error> {
    RawPath::deserialize(from).map(PathBuf::from)
}

impl<'de> Deserialize<'de> for RawPath {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Read;

        impl Visitor<'_> for Read {
            type Value = RawPath;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a path as text or bytes")
            }

            fn visit_str<E: Error>(self, text: &str) -> Result<RawPath, E> {
                Ok(Path::new(text).into())
            }

            fn visit_bytes<E: Error>(self, bytes: &[u8]) -> Result<RawPath, E> {
                Ok(OsString::from_vec(bytes.to_vec()).into())
            }
        }

        if from.is_human_readable() {
            from.deserialize_any(Read)
        } else {
            from.deserialize_bytes(Read)
        }
    }
}
