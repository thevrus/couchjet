//! Thread QoS for the session threads. macOS and iOS only; a no-op elsewhere. QoS classes, not
//! the Mach time-constraint policy: none of these threads has a fixed compute budget per period.

#[derive(Debug, Clone, Copy)]
pub enum Qos {
    /// `rp-session` (rx), `rp-input` and `rp-decode`: the same class, so a lock wait is no inversion.
    UserInteractive,
    /// `rp-events`: rumble and trigger effects, off the frame path.
    UserInitiated,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod sys {
    unsafe extern "C" {
        pub fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    // <sys/qos.h> qos_class_t.
    pub const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    pub const QOS_CLASS_USER_INITIATED: u32 = 0x19;
}

/// Sets the calling thread's QoS class at relative priority 0. Failure (EPERM once a thread has
/// opted out with `pthread_setschedparam`) only leaves the inherited priority.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub fn set_current(q: Qos) {
    let class = match q {
        Qos::UserInteractive => sys::QOS_CLASS_USER_INTERACTIVE,
        Qos::UserInitiated => sys::QOS_CLASS_USER_INITIATED,
    };
    // SAFETY: plain libpthread call on the calling thread with a valid class and priority.
    unsafe { sys::pthread_set_qos_class_self_np(class, 0) };
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub fn set_current(_: Qos) {}

#[cfg(all(test, any(target_os = "macos", target_os = "ios")))]
mod tests {
    use super::*;
    use std::ffi::c_void;

    unsafe extern "C" {
        fn pthread_self() -> *mut c_void;
        fn pthread_get_qos_class_np(t: *mut c_void, class: *mut u32, rel: *mut i32) -> i32;
    }

    fn applied(q: Qos) -> (u32, i32) {
        std::thread::spawn(move || {
            set_current(q);
            let (mut class, mut rel) = (0u32, 1i32);
            // SAFETY: pthread_self is the live calling thread; both out-pointers are valid.
            let rc = unsafe { pthread_get_qos_class_np(pthread_self(), &mut class, &mut rel) };
            assert_eq!(rc, 0);
            (class, rel)
        })
        .join()
        .unwrap()
    }

    #[test]
    fn classes_apply_to_the_calling_thread() {
        assert_eq!(applied(Qos::UserInteractive), (sys::QOS_CLASS_USER_INTERACTIVE, 0));
        assert_eq!(applied(Qos::UserInitiated), (sys::QOS_CLASS_USER_INITIATED, 0));
    }
}
