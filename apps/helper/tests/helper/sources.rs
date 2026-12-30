//! Which sources name the version of the helper.

include!("../../sources.rs");

#[test]
fn the_version_of_a_helper_leaves_out_what_only_a_window_needs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sources = shared_sources(&root);
    let counts = |file: &str| {
        let file = root.join(file);
        assert!(file.is_file(), "{} is missing", file.display());
        sources.contains(&file)
    };
    for file in [
        "crates/host/src/work.rs",
        "crates/platform/src/lib.rs",
        "crates/platform/src/recovery.rs",
        "plugins/projects/src/lib.rs",
        "plugins/projects/src/works.rs",
        "plugins/projects/src/git/history.rs",
    ] {
        assert!(counts(file), "{file} does not count");
    }
    for file in [
        "crates/platform/src/shell.rs",
        "crates/platform/src/recovery/session.rs",
        "plugins/projects/src/window.rs",
        "plugins/projects/src/window/git/order.rs",
    ] {
        assert!(!counts(file), "{file} counts");
    }
}
