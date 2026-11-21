//! A test run that lasts until it is stopped, for cancellation tests.

use std::{thread, time::Duration};

#[test]
fn finishes_quickly() {}

#[test]
fn waits_until_stopped() {
    thread::sleep(Duration::from_secs(600));
}
