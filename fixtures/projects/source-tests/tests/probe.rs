#[test]
fn same_case() {
    assert!(cfg!(feature = "checks"));
    assert_eq!(std::env::var("RETROWORK_TEST_MODE").as_deref(), Ok("configured"));
    std::fs::write("integration-ran", "selected").unwrap();
}

#[test]
fn same_case_extra() {
    std::fs::write("sibling-ran", "wrong").unwrap();
    panic!("wrong integration test");
}

#[test]
fn returns_error() -> Result<(), &'static str> {
    Err("reported by the test")
}
