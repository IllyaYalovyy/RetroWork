#[inline(never)]
fn work(input: u32) -> u32 {
    let mut result = std::hint::black_box(input);
    result += 2;
    std::hint::black_box(result)
}

fn main() {
    let marker = "original";
    let argument = std::env::args().nth(1).unwrap_or_default();
    let value = std::env::var("RETROWORK_DEBUG_FIXTURE").unwrap_or_default();
    let sample = prepare(marker, argument, value);
    let mut total = work(10);
    total += 1;
    std::hint::black_box(&sample);
    loop {
        total = std::hint::black_box(total);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[allow(dead_code)]
struct Sample {
    text: String,
    state: State,
    items: Vec<u32>,
    counts: std::collections::HashMap<String, u32>,
}

#[allow(dead_code)]
enum State {
    Ready(u32),
}

fn prepare(marker: &str, argument: String, value: String) -> Sample {
    std::fs::write("debug-result", format!("{marker}:{argument}:{value}")).unwrap();
    println!("debug fixture output");
    for (name, depth) in [("fixture-worker", 0), ("fixture-deep", 300)] {
        let (ready, started) = std::sync::mpsc::sync_channel(0);
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || park_worker(depth, ready))
            .unwrap();
        started.recv().unwrap();
    }
    Sample {
        text: argument,
        state: State::Ready(7),
        items: vec![11, 22, 33],
        counts: [(value, 3)].into(),
    }
}

#[inline(never)]
fn park_worker(depth: usize, ready: std::sync::mpsc::SyncSender<()>) {
    if depth == 0 {
        ready.send(()).unwrap();
        loop {
            std::thread::park();
        }
    }
    park_worker(depth - 1, ready);
    std::hint::black_box(depth);
}
