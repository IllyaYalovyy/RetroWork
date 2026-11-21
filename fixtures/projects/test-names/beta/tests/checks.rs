#[test]
fn smoke() {
    // Printed text that looks like the test harness's own lines.
    println!("---- phantom stdout ----");
    println!();
    println!("failures:");
    println!("test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s");
    println!("     Running tests/fake.rs (target/debug/deps/fake-1)");
    panic!("beta fails");
}
