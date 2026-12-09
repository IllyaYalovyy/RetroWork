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
    read_body(input)?
        .map(|body| {
            serde_json::from_slice(&body)
                .map_err(|error| invalid(format!("malformed message: {error}")))
        })
        .transpose()
}

/// Reads the bounded body of a framed message for a protocol-specific decoder.
pub fn read_body(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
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
    if length > MAX_MESSAGE_BYTES {
        return Err(invalid(format!(
            "a message of {length} bytes exceeds the limit of {MAX_MESSAGE_BYTES} bytes"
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
    let body = serde_json::to_vec(message)?;
    write!(output, "Content-Length: {}\r\n\r\n", body.len())?;
    output.write_all(&body)?;
    output.flush()
}
