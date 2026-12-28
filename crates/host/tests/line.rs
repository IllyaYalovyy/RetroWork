//! A stream goes on when the connections that carry it break.

use std::{
    io::{self, Read},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use fastrand::Rng;
use futures_lite::{AsyncReadExt as _, AsyncWriteExt as _, future::block_on};
use retrowork_host::line::{Break, Line};

const LIMIT: Duration = Duration::from_secs(30);

/// Ends the connection after so many bytes.
struct Breaks {
    input: UnixStream,
    left: usize,
}

impl Read for Breaks {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = buffer.len().min(self.left);
        let count = self.input.read(&mut buffer[..count])?;
        self.left -= count;
        if self.left == 0 {
            let _ = self.input.shutdown(Shutdown::Both);
        }
        Ok(count)
    }
}

/// Connects two ends until `after` bytes have come to the first of them. Returns why each
/// of them ended.
fn connect(ends: [&Line; 2], after: usize) -> [Result<(), Break>; 2] {
    let (one, two) = UnixStream::pair().unwrap();
    let input = Breaks {
        input: one.try_clone().unwrap(),
        left: after,
    };
    thread::scope(|scope| {
        let first = scope.spawn(move || ends[0].carry(input, one));
        let second = ends[1].carry(two.try_clone().unwrap(), &two);
        let _ = two.shutdown(Shutdown::Both);
        [first.join().unwrap(), second]
    })
}

/// Bytes that are the same for the same number.
fn bytes(number: u64, count: usize) -> Vec<u8> {
    let mut bytes = vec![0; count];
    Rng::with_seed(number).fill(&mut bytes);
    bytes
}

/// Writes bytes in pieces of all sizes and ends the stream.
fn write(mut line: Line, bytes: Vec<u8>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut random = Rng::with_seed(bytes.len() as u64);
        let mut rest = &bytes[..];
        while !rest.is_empty() {
            let (piece, others) = rest.split_at(random.usize(1..200_000).min(rest.len()));
            block_on(line.write_all(piece)).unwrap();
            rest = others;
        }
        block_on(line.close()).unwrap();
    })
}

fn read(mut line: Line) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut all = Vec::new();
        block_on(line.read_to_end(&mut all)).unwrap();
        all
    })
}

#[test]
fn nothing_is_lost_or_doubled_when_connections_break() {
    let (one, two) = (Line::default(), Line::default());
    let sent = [bytes(1, 5_000_000), bytes(2, 2_000_000)];
    let writers = [
        write(one.clone(), sent[0].clone()),
        write(two.clone(), sent[1].clone()),
    ];
    let readers = [read(two.clone()), read(one.clone())];

    let mut random = Rng::with_seed(3);
    let mut breaks = 0;
    let begin = Instant::now();
    while !readers.iter().all(thread::JoinHandle::is_finished) {
        assert!(begin.elapsed() < LIMIT);
        // Some break before anything was said, others within a part or after many.
        let after = 1 << random.u32(0..19);
        for ends in [[&one, &two], [&two, &one]] {
            let _ = connect(ends, after + random.usize(0..after));
            breaks += 1;
        }
    }
    assert!(breaks > 10, "{breaks}");
    for (reader, sent) in readers.into_iter().zip(&sent) {
        assert!(reader.join().unwrap() == *sent);
    }
    writers
        .into_iter()
        .for_each(|writer| writer.join().unwrap());
}

#[test]
fn a_new_connection_takes_the_place_of_one_that_hangs() {
    let (one, two) = (Line::default(), Line::default());
    // The other end of the first connection never says anything.
    let (hanging, silent) = UnixStream::pair().unwrap();
    let first = thread::spawn({
        let one = one.clone();
        move || one.carry(hanging.try_clone().unwrap(), hanging)
    });
    let reader = read(two.clone());
    write(one.clone(), bytes(1, 1000)).join().unwrap();
    write(two.clone(), Vec::new()).join().unwrap();
    let begin = Instant::now();
    while !reader.is_finished() {
        assert!(begin.elapsed() < LIMIT);
        let _ = connect([&one, &two], 1_000_000);
    }
    assert!(reader.join().unwrap() == bytes(1, 1000));
    drop(silent);
    assert!(first.join().unwrap().is_err());
}

#[test]
fn who_writes_waits_when_nothing_is_taken() {
    let (one, two) = (Line::default(), Line::default());
    let is_written = Arc::new(AtomicBool::default());
    let writer = thread::spawn({
        let (mut one, is_written) = (one.clone(), Arc::clone(&is_written));
        move || {
            // More than both ends keep.
            block_on(one.write_all(&vec![7; 12_000_000])).unwrap();
            is_written.store(true, Ordering::SeqCst);
            block_on(one.close()).unwrap();
        }
    });
    let connection = thread::spawn({
        let (one, two) = (one.clone(), two.clone());
        move || connect([&one, &two], usize::MAX)
    });
    // Nobody reads for a moment.
    thread::sleep(Duration::from_millis(200));
    assert!(!is_written.load(Ordering::SeqCst));
    assert_eq!(read(two.clone()).join().unwrap().len(), 12_000_000);
    writer.join().unwrap();
    write(two, Vec::new()).join().unwrap();
    // The connection ends with the stream.
    let ended = connection.join().unwrap();
    assert!(ended.iter().all(Result::is_ok), "{ended:?}");
}

#[test]
fn a_stream_does_not_go_on_with_another_one() {
    let (one, two) = (Line::default(), Line::default());
    let reader = read(two.clone());
    write(one.clone(), bytes(1, 1000)).join().unwrap();
    write(two.clone(), bytes(2, 10)).join().unwrap();
    let begin = Instant::now();
    while !reader.is_finished() {
        assert!(begin.elapsed() < LIMIT);
        let _ = connect([&one, &two], 40);
    }
    // The program at the other end was started again.
    let ended = connect([&one, &Line::default()], usize::MAX);
    let is_foreign = |end: &Result<_, _>| matches!(end, Err(Break::Foreign));
    assert!(ended.iter().all(is_foreign), "{ended:?}");
}

#[test]
fn a_stream_that_was_broken_off_says_why() {
    let line = Line::default();
    let (mut reader, mut writer) = (line.clone(), line.clone());
    let reading = thread::spawn(move || block_on(reader.read(&mut [0; 10])));
    line.break_off("the computer is gone");
    line.break_off("another reason");
    let error = reading.join().unwrap().unwrap_err();
    assert_eq!(error.to_string(), "the computer is gone");
    let error = block_on(writer.write_all(b"x")).unwrap_err();
    assert_eq!(error.to_string(), "the computer is gone");
    let (end, _other) = UnixStream::pair().unwrap();
    end.shutdown(Shutdown::Both).unwrap();
    assert!(line.is_finished() && line.carry(&end, &end).is_err());
}
