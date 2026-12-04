#[test]
fn generated_greeting() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_app"))
        .output()
        .expect("run the built app");
    assert!(output.status.success(), "app exited with {}", output.status);
    let greeting = String::from_utf8(output.stdout).expect("the app prints UTF-8");
    assert_eq!(greeting.trim_end(), env!("FIXTURE_GREETING"));
    assert_eq!(
        greeting,
        format!("Hello, {}!\n", greeting_macros::test_name!())
    );
}
