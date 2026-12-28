//! The program in its second role: it passes the messages between a model and the tools
//! for the files of a project on, and opens no window for that.

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

/// Starts the program, and returns it with its connection to the tools.
fn start() -> (Child, BufReader<UnixStream>) {
    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("files");
    let listener = UnixListener::bind(&socket).unwrap();
    let program = Command::new(env!("CARGO_BIN_EXE_retrowork"))
        .arg("--serve-project-files")
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (send, connected) = mpsc::channel();
    thread::spawn(move || send.send(listener.accept().unwrap().0));
    let tools = connected.recv_timeout(Duration::from_secs(20)).unwrap();
    (program, BufReader::new(tools))
}

/// The next line, or an empty text at the end.
fn line(from: &mut impl BufRead) -> String {
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    line
}

#[test]
fn a_model_talks_to_the_tools_until_it_has_no_more_questions() {
    let (mut program, mut tools) = start();
    let mut input = program.stdin.take().unwrap();
    let mut output = BufReader::new(program.stdout.take().unwrap());
    for (question, answer) in [("one?", "one"), ("two?", "two")] {
        writeln!(input, "{question}").unwrap();
        assert_eq!(line(&mut tools), format!("{question}\n"));
        writeln!(tools.get_ref(), "{answer}").unwrap();
        assert_eq!(line(&mut output), format!("{answer}\n"));
    }
    writeln!(input, "three?").unwrap();
    drop(input);
    assert_eq!([line(&mut tools), line(&mut tools)], ["three?\n", ""]);
    // An answer after the last question arrives as well.
    writeln!(tools.get_ref(), "three").unwrap();
    drop(tools);
    assert_eq!([line(&mut output), line(&mut output)], ["three\n", ""]);
    assert!(program.wait().unwrap().success());
}

#[test]
fn the_program_ends_with_the_tools() {
    let (mut program, tools) = start();
    let _input = program.stdin.take().unwrap();
    drop(tools);
    assert!(program.wait().unwrap().success());
}
