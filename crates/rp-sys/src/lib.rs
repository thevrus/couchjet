//! Platform helpers the engine crates share: thread QoS and a poison-tolerant lock.

pub mod qos;

use std::sync::{Mutex, MutexGuard};

/// Locks, keeping the data if a panicking thread poisoned the mutex.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
