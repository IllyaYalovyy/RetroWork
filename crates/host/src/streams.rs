//! Streams between programs.

use std::io::{self, ErrorKind, Read, Write};

/// Passes on what arrives, at once and until the end.
///
/// [`io::copy`] may let the system move bytes from a socket into a pipe, which keeps the
/// pipe locked until the socket has more. The reader of the pipe could not get what it has
/// already, and could not even be killed meanwhile.
pub fn pass_on(from: &mut impl Read, to: &mut impl Write) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                to.write_all(&buffer[..count])?;
                to.flush()?;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}
