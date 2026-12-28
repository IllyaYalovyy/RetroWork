//! Helpers for the tests of modules.

#![expect(clippy::disallowed_types, reason = "tests are on this computer")]

use std::{
    io::Write as _,
    path::Path,
    process::{Command, Stdio},
};

/// Writes the shell script `body` to `path`, ready to be run in the place of
/// a program.
///
/// Another process writes the file, never this one. A test program runs its
/// tests on several threads: a program that another test starts meanwhile
/// would inherit the open file, and running the script would then fail with
/// "Text file busy".
///
/// # Panics
///
/// Panics if the script cannot be written.
pub fn write_script(path: &Path, body: &str) {
    let mut writer = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$0" && chmod 755 "$0""#])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("a shell writes the script");
    let mut input = writer.stdin.take().expect("the shell reads the script");
    write!(input, "#!/bin/sh\n{body}").expect("the shell takes the script");
    drop(input);
    assert!(writer.wait().is_ok_and(|status| status.success()));
}
