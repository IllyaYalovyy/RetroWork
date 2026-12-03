#[inline(never)]
fn work() -> u32 {
    let mut result = std::hint::black_box(10);
    result += 2;
    std::hint::black_box(result)
}

fn main() {
    let marker = "original";
    let argument = std::env::args().nth(1).unwrap_or_default();
    let value = std::env::var("RETROWORK_DEBUG_FIXTURE").unwrap_or_default();
    std::fs::write("debug-result", format!("{marker}:{argument}:{value}")).unwrap();
    let mut total = work();
    total += 1;
    loop {
        total = std::hint::black_box(total);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
