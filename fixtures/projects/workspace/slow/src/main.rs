use std::{env, thread, time::Duration};

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if !arguments.is_empty() {
        println!("arguments: {}", arguments.join(" | "));
    }
    for tick in 1..=1200 {
        println!("tick {tick}");
        thread::sleep(Duration::from_millis(100));
    }
}
