//! Work that gives way to everything live.

/// Runs `work` below the priority of recording and analysis.
#[cfg(target_os = "macos")]
pub(crate) fn giving_way<T>(work: impl FnOnce() -> T) -> T {
    let _priority = Utility::enter();
    work()
}

/// Runs `work` below the priority of recording and analysis. On Linux a thread may give up priority but not take it
/// back, so the work has a thread of its own. When none can be made it runs where it is.
#[cfg(target_os = "linux")]
pub(crate) fn giving_way<T: Send>(work: impl Fn() -> T + Sync) -> T {
    std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().spawn_scoped(scope, || {
            // SAFETY: plain numbers; 0 means the calling thread, and nothing else changes. Refused, the work runs at
            // the priority it had, as it does when the server already runs lower.
            unsafe {
                if libc::getpriority(libc::PRIO_PROCESS, 0) < 10 {
                    libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                }
            }
            work()
        });
        match thread {
            Ok(thread) => thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Err(_) => work(),
        }
    })
}

/// Runs `work` as it is: nothing is known of priorities on this kind of machine.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn giving_way<T>(work: impl FnOnce() -> T) -> T {
    work()
}

/// The calling thread at the utility service class until dropped, then back at the class it had.
#[cfg(target_os = "macos")]
struct Utility(Option<(libc::qos_class_t, libc::c_int)>);

#[cfg(target_os = "macos")]
impl Utility {
    fn enter() -> Utility {
        let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
        let mut relative = 0;
        // SAFETY: both pointers are to locals that outlive the call, and `pthread_self` is the calling thread.
        let had = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
        } == 0;
        // SAFETY: changes only the calling thread's own service class.
        let set =
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) }
                == 0;
        Utility((had && set).then_some((class, relative)))
    }
}

#[cfg(target_os = "macos")]
impl Drop for Utility {
    fn drop(&mut self) {
        if let Some((class, relative)) = self.0 {
            // A thread that had no class set is put back at the default, the class the blocking pool's threads have.
            let class = match class {
                libc::qos_class_t::QOS_CLASS_UNSPECIFIED => libc::qos_class_t::QOS_CLASS_DEFAULT,
                other => other,
            };
            // SAFETY: changes only the calling thread's own service class.
            unsafe { libc::pthread_set_qos_class_self_np(class, relative) };
        }
    }
}
