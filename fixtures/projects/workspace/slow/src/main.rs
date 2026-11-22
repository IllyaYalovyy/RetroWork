use std::{env, thread, time::Duration};

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if !arguments.is_empty() {
        println!("arguments: {}", arguments.join(" | "));
    }
    if let Ok(greeting) = env::var("SLOW_GREETING") {
        println!("greeting: {greeting}");
    }
    if let Some(folder) = env::current_dir().ok().and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned())) {
        println!("directory: {folder}");
    }
    for tick in 1..=1200 {
        println!("tick {tick}");
        thread::sleep(Duration::from_millis(100));
    }
}
