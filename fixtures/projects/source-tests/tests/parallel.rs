use std::io::{self, Write};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

type Rendezvous = (Mutex<u8>, Condvar);
static BEFORE_PANICS: Rendezvous = (Mutex::new(0), Condvar::new());
static AFTER_PANICS: Rendezvous = (Mutex::new(0), Condvar::new());
static AFTER_PRINTS: Rendezvous = (Mutex::new(0), Condvar::new());

fn fail(message: &str) {
    let uncaptured = std::env::var_os("RETROWORK_UNCAPTURED").is_some();
    if uncaptured {
        print!("starting {message}; ");
        io::stdout().flush().unwrap();
    }
    let paired = meet(&BEFORE_PANICS);
    let failure = std::panic::catch_unwind(|| panic!("{message}")).unwrap_err();
    let paired = paired && meet(&AFTER_PANICS);
    if uncaptured {
        print!("fragment from {message}; ");
    } else {
        println!("captured output from {message}");
    }
    io::stdout().flush().unwrap();
    if paired {
        meet(&AFTER_PRINTS);
    }
    std::panic::resume_unwind(failure);
}

// An exact Cargo filter may run only one of the two workers.
fn meet((count, ready): &Rendezvous) -> bool {
    let mut count = count.lock().unwrap();
    *count += 1;
    ready.notify_all();
    let (count, _) = ready
        .wait_timeout_while(count, Duration::from_secs(2), |count| *count < 2)
        .unwrap();
    *count == 2
}

#[test]
fn one() {
    fail("first parallel panic");
}

#[test]
fn two() {
    fail("second parallel panic");
}

#[test]
fn three() {}
