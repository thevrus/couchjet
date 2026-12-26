//! The Mach time-constraint policy, for a thread that sleeps until an exact moment and then has
//! little to do. A QoS class alone wakes such a thread late: a timed wait ended 1.7 ms late in
//! the middle case and up to 5 ms at the 99th percentile on a busy M5, against under 0.01 ms with
//! this policy (2026-12-24, 700 waits each). Not for threads that compute for long or whose
//! work has no fixed size: the policy puts them ahead of nearly everything else.

use std::ffi::c_void;
use std::time::Duration;

/// `<mach/thread_policy.h>`: `THREAD_TIME_CONSTRAINT_POLICY` and its data, in Mach ticks.
const THREAD_TIME_CONSTRAINT_POLICY: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct TimeConstraint {
    period: u32,
    computation: u32,
    constraint: u32,
    preemptible: i32,
}

/// The policy's size in `integer_t`s.
const COUNT: u32 = (size_of::<TimeConstraint>() / size_of::<i32>()) as u32;

#[repr(C)]
#[derive(Default)]
struct Timebase {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn pthread_self() -> *mut c_void;
    fn pthread_mach_thread_np(thread: *mut c_void) -> u32;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
    fn thread_policy_set(thread: u32, flavor: u32, info: *const TimeConstraint, count: u32) -> i32;
}

/// Asks that the calling thread, woken about every `period`, gets `computation` of processor
/// time within `constraint` of waking. False when the system refuses, which leaves the thread
/// at the priority it had.
pub(super) fn set_current(period: Duration, computation: Duration, constraint: Duration) -> bool {
    let mut base = Timebase::default();
    // SAFETY: fills the struct it is given.
    if unsafe { mach_timebase_info(&mut base) } != 0 || base.numer == 0 {
        return false;
    }
    let ticks = |d: Duration| (d.as_nanos() * u128::from(base.denom) / u128::from(base.numer)) as u32;
    let policy = TimeConstraint {
        period: ticks(period),
        computation: ticks(computation),
        constraint: ticks(constraint),
        preemptible: 1,
    };
    // SAFETY: the calling thread's own port (not a new reference), and a policy of the
    // flavour's documented layout and size.
    unsafe {
        let thread = pthread_mach_thread_np(pthread_self());
        thread_policy_set(thread, THREAD_TIME_CONSTRAINT_POLICY, &policy, COUNT) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn thread_policy_get(thread: u32, flavor: u32, info: *mut TimeConstraint, count: *mut u32, default: *mut i32) -> i32;
    }

    /// The calling thread's policy; `None` when it has only the default one.
    fn current() -> Option<TimeConstraint> {
        let (mut policy, mut count, mut default) = (TimeConstraint::default(), COUNT, 0);
        // SAFETY: out-parameters of the documented types and size.
        let rc = unsafe {
            let thread = pthread_mach_thread_np(pthread_self());
            thread_policy_get(thread, THREAD_TIME_CONSTRAINT_POLICY, &mut policy, &mut count, &mut default)
        };
        assert_eq!(rc, 0);
        (default == 0).then_some(policy)
    }

    #[test]
    fn the_system_takes_the_policy_after_a_qos_class() {
        std::thread::spawn(|| {
            crate::apple::interactive_qos();
            assert_eq!(current(), None);
            let ms = Duration::from_millis;
            assert!(set_current(ms(8), ms(2), ms(4)));
            let set = current().expect("a time constraint");
            // Back through the system's own clock conversion, to catch a wrong tick rate.
            let mut base = Timebase::default();
            // SAFETY: fills the struct it is given.
            assert_eq!(unsafe { mach_timebase_info(&mut base) }, 0);
            let us = |ticks: u32| {
                let ns = f64::from(ticks) * f64::from(base.numer) / f64::from(base.denom);
                (ns / 1e3).round() as u32
            };
            assert_eq!((us(set.period), us(set.computation), us(set.constraint)), (8_000, 2_000, 4_000));
        })
        .join()
        .unwrap();
    }
}
