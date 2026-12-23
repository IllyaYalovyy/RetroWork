mod notes;

fn main() {
    let count = area(2.5);
    println!("{count} {}", notes::LINES);
}

fn area(radius: u32) -> u32 {
    3 * radius * radius
}
