use std::{path::Path, thread, time::Duration};

#[test]
fn measures_library() {
    let package = Path::new(env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("RETROWORK_COVERAGE_FIXTURE").is_some() {
        assert!(cfg!(feature = "extended"));
        assert_eq!(std::env::current_dir().unwrap(), package.parent().unwrap().join("run-here"));
    }
    if package.join("hold").exists() {
        println!("coverage fixture waiting");
        while package.join("hold").exists() {
            thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(!package.join("fail").exists());
    assert_eq!(metrics::measured(), 42);
}
