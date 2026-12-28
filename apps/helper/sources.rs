/// Lets the program know which sources it is made of. RetroWork and its helper exchange
/// messages, so both have to be made of the same ones.
fn record_sources() {
    use std::{
        env, fs,
        hash::{DefaultHasher, Hash as _, Hasher as _},
        path::{Path, PathBuf},
    };

    fn collect(path: PathBuf, found: &mut Vec<PathBuf>) {
        match fs::read_dir(&path) {
            Ok(entries) => {
                let entries = entries.map(|entry| entry.expect("list the sources").path());
                entries.for_each(|path| collect(path, found));
            }
            Err(_) => found.push(path),
        }
    }

    let here = env::var_os("CARGO_MANIFEST_DIR").expect("Cargo tells the folder");
    let root = Path::new(&here).join("../..");
    let plugins = fs::read_dir(root.join("plugins")).expect("list the plugins");
    let plugins = plugins.map(|plugin| plugin.expect("list the plugins").path().join("src"));
    let shared = ["Cargo.lock", "crates/host/src", "crates/platform/src"];
    let mut files = Vec::new();
    for source in shared
        .map(|path| root.join(path))
        .into_iter()
        .chain(plugins)
    {
        println!("cargo::rerun-if-changed={}", source.display());
        collect(source, &mut files);
    }
    files.sort();
    let mut sources = DefaultHasher::new();
    for file in files {
        let name = file.strip_prefix(&root).expect("a source of this project");
        (name, fs::read(&file).unwrap_or_default()).hash(&mut sources);
    }
    println!(
        "cargo::rustc-env=RETROWORK_SOURCES={:016x}",
        sources.finish()
    );
}
