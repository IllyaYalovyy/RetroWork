#[cfg(feature = "extra")]
fn extra() {}

fn main() {
    let count = area(2.5);
    let name: String = "circle";
    println!("{name} {count}");
}

fn area(radius: u32) -> u32 {
    3 * radius * radius
}
