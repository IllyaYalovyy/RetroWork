//! Records the compiler and Cargo build configuration in the executable.

use std::{env, process::Command};

include!("../helper/sources.rs");

fn main() {
    record_sources();
    println!("cargo::rerun-if-changed=build.rs");
    let compiler = Command::new(env::var_os("RUSTC").expect("Cargo supplies RUSTC"))
        .arg("--version")
        .output()
        .expect("run the Rust compiler");
    assert!(compiler.status.success(), "query the Rust compiler version");
    let version = String::from_utf8(compiler.stdout).expect("Rust version is UTF-8");
    println!("cargo::rustc-env=RETROWORK_COMPILER={}", version.trim());
    for key in ["PROFILE", "TARGET"] {
        println!(
            "cargo::rustc-env=RETROWORK_{key}={}",
            env::var(key).expect("Cargo supplies build configuration")
        );
    }
}
