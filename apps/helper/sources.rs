use std::{
    env, fs,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
};

/// Comes before each module that is only there with a window.
const NEEDS_WINDOW: &str = "#[cfg(feature = \"window\")]";

/// Lets the program know which sources it is made of. RetroWork and its helper exchange
/// messages, so both have to be made of the same ones. What only a window needs does not
/// count: the helper is made without it.
fn record_sources() {
    let here = env::var_os("CARGO_MANIFEST_DIR").expect("Cargo tells the folder");
    let root = Path::new(&here).join("../..");
    let mut sources = DefaultHasher::new();
    for file in shared_sources(&root) {
        println!("cargo::rerun-if-changed={}", file.display());
        let name = file.strip_prefix(&root).expect("a source of this project");
        (name, fs::read(&file).unwrap_or_default()).hash(&mut sources);
    }
    let lock = root.join("Cargo.lock");
    println!("cargo::rerun-if-changed={}", lock.display());
    libraries(&fs::read_to_string(lock).expect("read the lock file")).hash(&mut sources);
    println!(
        "cargo::rustc-env=RETROWORK_SOURCES={:016x}",
        sources.finish()
    );
}

/// The sources of the works in the project at `root`, in order.
fn shared_sources(root: &Path) -> Vec<PathBuf> {
    let plugins = fs::read_dir(root.join("plugins")).expect("list the plugins");
    let plugins = plugins.map(|plugin| plugin.expect("list the plugins").path().join("src"));
    let shared = ["crates/host/src", "crates/platform/src"].map(|path| root.join(path));
    let mut files = Vec::new();
    for folder in shared.into_iter().chain(plugins) {
        collect(folder, &mut files);
    }
    let of_window: Vec<_> = files.iter().flat_map(|file| window_modules(file)).collect();
    files.retain(|file| !of_window.iter().any(|module| file.starts_with(module)));
    files.sort();
    files
}

fn collect(path: PathBuf, found: &mut Vec<PathBuf>) {
    match fs::read_dir(&path) {
        Ok(entries) => {
            let entries = entries.map(|entry| entry.expect("list the sources").path());
            entries.for_each(|path| collect(path, found));
        }
        Err(_) => found.push(path),
    }
}

/// The file and the folder of each module that the source `file` only has with a window.
fn window_modules(file: &Path) -> Vec<PathBuf> {
    let text = match file.extension() {
        Some(extension) if extension == "rs" => fs::read_to_string(file).unwrap_or_default(),
        _ => return Vec::new(),
    };
    let folder = match file.file_stem() {
        Some(name) if name != "lib" => file.with_extension(""),
        _ => file.with_file_name(""),
    };
    (text.lines().zip(text.lines().skip(1)))
        .filter(|(condition, _)| *condition == NEEDS_WINDOW)
        .filter_map(|(_, item)| item.strip_suffix(';')?.split_once("mod "))
        .flat_map(|(_, name)| [folder.join(name), folder.join(format!("{name}.rs"))])
        .collect()
}

/// What the lock file says of the libraries of others. The versions of the packages here
/// say nothing about their sources.
fn libraries(lock: &str) -> Vec<&str> {
    let packages = lock.split("\n\n");
    packages.filter(|package| package.contains("\nsource = ")).collect()
}
