//! How messages look between a window and a helper.
//!
//! Both are always the same version of RetroWork, so nothing here has to be
//! understood by an older or a newer one.

use std::{convert::Infallible, io};

use cbor4ii::{core::enc, serde::Serializer};
use futures_lite::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, future::yield_now,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::work::Lost;

/// The largest message, in bytes.
const MAX_MESSAGE_BYTES: u32 = 256 * 1024 * 1024;

/// The bytes before a message that tell its length.
const LENGTH_BYTES: usize = 4;

/// What a message is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// From the window: the name of a work, the work, and then its requests.
    Asked,
    /// An event of the work.
    Event,
    /// Its answer, after which nothing comes.
    Answer,
    /// Why it gives no answer, after which nothing comes.
    Lost,
}

/// A message that arrived.
pub(crate) struct Arrived {
    pub kind: Kind,
    value: Vec<u8>,
}

impl Arrived {
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, Lost> {
        decode(&self.value)
    }
}

/// A message that is being written. The buffer of the library asks for memory in a way
/// that makes long lists slower.
struct Message(Vec<u8>);

impl enc::Write for Message {
    type Error = Infallible;

    fn push(&mut self, bytes: &[u8]) -> Result<(), Infallible> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

/// Makes a message: its length, its kind, and the value as CBOR. The value has the
/// names of its fields, as some types leave out fields or can only be read by looking
/// at the names.
pub(crate) fn encode<T: Serialize>(kind: Kind, value: &T) -> Result<Vec<u8>, Lost> {
    let mut message = vec![0; LENGTH_BYTES];
    message.push(kind as u8);
    let mut serializer = Serializer::new(Message(message));
    (value.serialize(&mut serializer)).map_err(|error| Lost::Unreadable(error.to_string()))?;
    let Message(mut message) = serializer.into_inner();
    let length = u32::try_from(message.len() - LENGTH_BYTES)
        .ok()
        .filter(|length| *length <= MAX_MESSAGE_BYTES)
        .ok_or_else(|| Lost::Unreadable("there is too much of it".into()))?;
    message[..LENGTH_BYTES].copy_from_slice(&length.to_le_bytes());
    Ok(message)
}

fn decode<T: DeserializeOwned>(value: &[u8]) -> Result<T, Lost> {
    cbor4ii::serde::from_slice(value).map_err(|error| Lost::Unreadable(error.to_string()))
}

/// Gives the value that arrives when this one is sent.
pub(crate) fn copy<T: Serialize + DeserializeOwned>(value: &T) -> Result<T, Lost> {
    decode(&encode(Kind::Asked, value)?[LENGTH_BYTES + 1..])
}

/// Sends messages.
pub(crate) async fn write(
    output: &mut (impl AsyncWrite + Unpin),
    messages: &[u8],
) -> io::Result<()> {
    output.write_all(messages).await?;
    output.flush().await
}

/// Waits for the next message. `None` when the other side has no more. Others get
/// their turn first, as messages can arrive faster than they are taken.
pub(crate) async fn read(input: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<Arrived>> {
    yield_now().await;
    let mut length = [0; LENGTH_BYTES];
    if let Err(error) = input.read_exact(&mut length).await {
        return match error.kind() {
            io::ErrorKind::UnexpectedEof => Ok(None),
            _ => Err(error),
        };
    }
    let length = u32::from_le_bytes(length);
    if length > MAX_MESSAGE_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut kind = [0];
    input.read_exact(&mut kind).await?;
    let kind = match kind {
        [0] => Kind::Asked,
        [1] => Kind::Event,
        [2] => Kind::Answer,
        [3] => Kind::Lost,
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    let length = u64::from(length).saturating_sub(1);
    // Grows with what arrives, not with what the length promises.
    let mut value = Vec::new();
    input.take(length).read_to_end(&mut value).await?;
    if (value.len() as u64) < length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Arrived { kind, value }))
}

#[cfg(test)]
mod tests {
    use futures_lite::{
        future::{block_on, or},
        io::Cursor,
    };
    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sent {
        #[serde(with = "serde_bytes")]
        bytes: Vec<u8>,
        #[serde(with = "crate::json")]
        json: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        missing: Option<String>,
        text: String,
    }

    #[test]
    fn messages_arrive_as_they_were_sent_and_bytes_take_a_byte_each() {
        let sent = |text: &str| Sent {
            bytes: vec![255; 10_000],
            json: json!({"none": null, "list": [null, -1, 0.5, [], {}]}),
            missing: None,
            text: text.to_owned(),
        };
        let mut stream = encode(Kind::Event, &sent("first")).unwrap();
        assert!(stream.len() < 10_100, "{} bytes", stream.len());
        stream.extend(encode(Kind::Answer, &sent("second")).unwrap());
        let whole = stream.len();
        let mut input = Cursor::new(&stream);
        for (kind, text) in [(Kind::Event, "first"), (Kind::Answer, "second")] {
            let arrived = block_on(read(&mut input)).unwrap().unwrap();
            assert_eq!(arrived.kind, kind);
            assert_eq!(arrived.decode::<Sent>().unwrap(), sent(text));
        }
        assert!(block_on(read(&mut input)).unwrap().is_none());
        // Whatever is cut off, the rest is not taken for a message.
        for end in [whole - 1, whole - 9_000, whole / 2 + 5, whole / 2 + 6] {
            let mut input = Cursor::new(&stream[..end]);
            assert!(block_on(read(&mut input)).unwrap().is_some());
            let cut = block_on(read(&mut input)).map(|arrived| arrived.map(|it| it.kind));
            assert_eq!(cut.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn others_get_their_turn_while_messages_keep_arriving() {
        let stream = encode(Kind::Event, &"news").unwrap().repeat(100);
        let mut input = Cursor::new(stream);
        let read_all = async {
            while read(&mut input).await.unwrap().is_some() {}
            "all messages"
        };
        assert_eq!(block_on(or(read_all, async { "the other" })), "the other");
    }

    #[test]
    fn a_stream_that_is_none_of_ours_is_refused() {
        for (bytes, reason) in [
            (&b"Last login: Sunday"[..], io::ErrorKind::FileTooLarge),
            (&[1, 0, 0, 0, 9], io::ErrorKind::InvalidData),
        ] {
            let refused = block_on(read(&mut Cursor::new(bytes))).map(|arrived| arrived.is_some());
            assert_eq!(refused.unwrap_err().kind(), reason);
        }
    }
}
