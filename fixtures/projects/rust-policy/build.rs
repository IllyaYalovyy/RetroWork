use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(
        out.join("generated.rs"),
        "pub fn from_script() -> u32 { 1 }",
    )
    .unwrap();
}
