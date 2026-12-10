//! Bounded Content-Length framing shared by local protocol clients.

use std::io::{self, BufRead, Read, Write};

use serde::{Serialize, de::DeserializeOwned};

/// Largest message accepted from a server. A larger one is a protocol error.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Longest header line accepted from a server.
const MAX_HEADER_BYTES: u64 = 1024;

/// Reads one framed message: headers, an empty line and a JSON body of
/// `Content-Length` bytes. Returns `None` when the stream ends between
/// messages. Lines longer than a header can be, bodies over
/// [`MAX_MESSAGE_BYTES`] and malformed messages are errors.
pub fn read<T: DeserializeOwned>(input: &mut impl BufRead) -> io::Result<Option<T>> {
    read_with_limit(input, MAX_MESSAGE_BYTES)
}

/// Reads a JSON frame with a caller-supplied maximum body size in bytes.
pub fn read_with_limit<T: DeserializeOwned>(
    input: &mut impl BufRead,
    limit: usize,
) -> io::Result<Option<T>> {
    read_body_with_limit(input, limit)?
        .map(|body| {
            serde_json::from_slice(&body)
                .map_err(|error| invalid(format!("malformed message: {error}")))
        })
        .transpose()
}

/// Reads the bounded body of a framed message for a protocol-specific decoder.
pub fn read_body(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    read_body_with_limit(input, MAX_MESSAGE_BYTES)
}

/// Reads a frame body with a caller-supplied maximum size in bytes.
pub fn read_body_with_limit(input: &mut impl BufRead, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let mut length = None;
    let mut line = String::new();
    let mut first = true;
    loop {
        line.clear();
        if input.by_ref().take(MAX_HEADER_BYTES).read_line(&mut line)? == 0 {
            return if first {
                Ok(None)
            } else {
                Err(invalid("the output ended inside a message header".into()))
            };
        }
        first = false;
        let header = line
            .strip_suffix("\r\n")
            .ok_or_else(|| invalid(format!("malformed header {line:?}")))?;
        if header.is_empty() {
            break;
        }
        let (name, value) = header
            .split_once(": ")
            .ok_or_else(|| invalid(format!("malformed header {header:?}")))?;
        if name.eq_ignore_ascii_case("Content-Length") {
            let value = value
                .parse::<usize>()
                .map_err(|_| invalid(format!("malformed header {header:?}")))?;
            length = Some(value);
        }
    }
    let length = length.ok_or_else(|| invalid("a message has no Content-Length".into()))?;
    if length > limit {
        return Err(invalid(format!(
            "a message of {length} bytes exceeds the limit of {limit} bytes"
        )));
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Writes a JSON message and flushes the pipe before returning.
pub fn write(output: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    write_body(output, &serde_json::to_vec(message)?)
}

/// Writes a JSON frame with a caller-supplied maximum body size in bytes.
/// A body over the limit returns `FileTooLarge` before any bytes reach the pipe.
pub fn write_with_limit(
    output: &mut impl Write,
    message: &impl Serialize,
    limit: usize,
) -> io::Result<()> {
    let mut body = BoundedBody {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut body, message)?;
    write_body(output, &body.bytes)
}

fn write_body(output: &mut impl Write, body: &[u8]) -> io::Result<()> {
    write!(output, "Content-Length: {}\r\n\r\n", body.len())?;
    output.write_all(body)?;
    output.flush()
}

struct BoundedBody {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for BoundedBody {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("JSON frame exceeds the limit of {} bytes", self.limit),
            ));
        }
        let required = self.bytes.len() + bytes.len();
        let capacity = self.bytes.capacity();
        if required > capacity {
            let next = capacity.saturating_mul(2).max(required).min(self.limit);
            self.bytes.reserve_exact(next - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_over_the_limit_leaves_room_for_the_next_frame() {
        let mut pipe = Vec::new();
        write_with_limit(&mut pipe, &"one", 5).unwrap();
        let before = pipe.len();
        let error = write_with_limit(&mut pipe, &"too long", 5).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(pipe.len(), before);
        write_with_limit(&mut pipe, &"two", 5).unwrap();
        let mut input = pipe.as_slice();
        assert_eq!(
            read_with_limit::<String>(&mut input, 5).unwrap().as_deref(),
            Some("one")
        );
        assert_eq!(
            read_with_limit::<String>(&mut input, 5).unwrap().as_deref(),
            Some("two")
        );
        assert!(read_with_limit::<String>(&mut input, 5).unwrap().is_none());
        assert!(read_with_limit::<String>(&mut pipe.as_slice(), 4).is_err());
    }
}
