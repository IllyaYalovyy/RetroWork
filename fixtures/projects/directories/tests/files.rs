//! Passes only when started in the `data` folder, which holds `input.txt`.
//! Prints whether the workspace's own runner started it.

#[test]
fn reads_its_input_from_the_working_directory() {
    let runner = std::env::var("USER_RUNNER").unwrap_or_else(|_| "none".into());
    println!("user runner: {runner}");
    let text = std::fs::read_to_string("input.txt").expect("input.txt in the working directory");
    assert_eq!(text.trim(), "chosen");
}
