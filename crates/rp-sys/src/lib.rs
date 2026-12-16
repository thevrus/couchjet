//! Platform helpers the engine crates share: thread QoS, a poison-tolerant lock and the
//! all-or-nothing file write.

pub mod atomic_file;
pub mod qos;

use std::sync::{Mutex, MutexGuard};

/// Locks, keeping the data if a panicking thread poisoned the mutex.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
