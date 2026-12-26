//! The program in its second role: it serves the files of a project to the
//! program of a model, and opens no window for that.

use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};

use serde_json::{Value, json};

#[test]
fn a_model_reads_the_files_of_a_project_except_hidden_ones() {
    let project = tempfile::Builder::new().prefix("shop").tempdir().unwrap();
    fs::write(project.path().join("price.rs"), "fn price() {}\n").unwrap();
    fs::write(project.path().join(".env"), "KEY=secret\n").unwrap();
    let mut program = Command::new(env!("CARGO_BIN_EXE_retrowork"))
        .arg("--serve-project-files")
        .arg(project.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = program.stdin.take().unwrap();
    for path in ["price.rs", ".env"] {
        let call = json!({ "name": "read_file", "arguments": { "path": path } });
        let message = json!({ "id": path, "method": "tools/call", "params": call });
        writeln!(input, "{message}").unwrap();
    }
    drop(input);
    let output = program.wait_with_output().unwrap();
    assert!(output.status.success());
    let answers: Vec<Value> = (output.stdout.split(|byte| *byte == b'\n'))
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    let [price, hidden] = &answers[..] else {
        panic!("{answers:?}");
    };
    assert_eq!(price["result"]["isError"], false);
    assert!(price.to_string().contains("fn price() {}"));
    assert_eq!(hidden["result"]["isError"], true);
    assert!(!hidden.to_string().contains("secret"));
}
