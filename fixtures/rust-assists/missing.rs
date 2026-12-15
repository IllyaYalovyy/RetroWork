use greeter::Convert;

struct Counter;

impl Convert<u32> for Counter {
    fn keep(&self) -> u32 {
        42
    }
}

enum Mode {
    Read,
    Write,
    Append,
}

fn main() {
    match Mode::Read {
        Mode::Read => println!("keep this arm"),
    }
}
