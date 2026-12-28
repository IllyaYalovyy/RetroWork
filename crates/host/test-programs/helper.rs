//! A helper for tests that can only run programs. Like every helper, it also does errands.

use std::process::ExitCode;

use retrowork_host::{Run, session, work::Works};

fn main() -> ExitCode {
    session::main("for tests", || {
        let mut works = Works::default();
        works.add::<Run>();
        works
    })
}
