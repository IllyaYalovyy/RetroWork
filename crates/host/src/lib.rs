//! Files and programs of the computer or container a window works on.
//!
//! A window only talks to a [`Route`]. At its end is a [`Place`](place::Place),
//! which has the [`files`] and runs the [works](work::Work) that use them.

use std::sync::{Mutex, MutexGuard, PoisonError};

pub mod ask;
pub mod codes;
mod connection;
pub mod errands;
pub mod files;
pub mod json;
pub mod line;
#[cfg(feature = "test-support")]
mod loopback;
pub mod once;
pub mod place;
pub mod programs;
pub mod raw_path;
pub mod reach;
mod route;
mod run;
mod running;
pub mod session;
pub mod streams;
#[cfg(target_os = "linux")]
mod supervisor;
pub mod task;
mod wire;
pub mod work;

pub use connection::{Connection, serve};
pub use raw_path::RawPath;
pub use route::Route;
pub use run::{AtEnd, Run, RunEnd, RunEvent, Stop, run, run_with};

/// Locks a value. What another thread did to it before it broke off is kept, as
/// each change of a locked value here is complete in itself.
fn lock<T: ?Sized>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}
